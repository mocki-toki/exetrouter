//! Daily organization costs. Missing days remain absent, never zero-filled.
use crate::Result;
use chrono::{Datelike, TimeZone, Utc};
use rusqlite::{params, Connection};
use serde::{de::IgnoredAny, Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeSet;

pub const DAY: i64 = 86400;
pub const NANOS: i64 = 1_000_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub from_utc: i64,
    pub to_utc: i64,
    pub observed_at: i64,
    pub usd_nanos: i64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub from_utc: i64,
    pub to_utc: i64,
    pub interval_seconds: i64,
    pub points: Vec<Point>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub from_utc: i64,
    pub to_utc: i64,
    pub observed_at: Option<i64>,
    pub basis: String,
    pub spent_usd_nanos: Option<i64>,
    pub budget_cents: Option<u64>,
    pub complete: bool,
}

// Keep only Costs amounts as their original JSON tokens. Converting to Value
// first can change even an exact nanodollar amount on a floating-point round trip.
// Flattened extras require named JSON objects: Serde otherwise accepts positional
// arrays for structs, which must not qualify as a successful read for key renewal.
#[derive(Deserialize)]
pub(super) struct Page {
    object: String,
    pub(super) has_more: bool,
    pub(super) next_page: Option<String>,
    data: Vec<Bucket>,
    #[serde(flatten)]
    _extra: IgnoredAny,
}
#[derive(Deserialize)]
struct Bucket {
    object: String,
    start_time: i64,
    end_time: i64,
    results: Vec<Line>,
    #[serde(flatten)]
    _extra: IgnoredAny,
}
#[derive(Deserialize)]
struct Line {
    object: String,
    amount: Amount,
    #[serde(flatten)]
    _extra: IgnoredAny,
}
#[derive(Deserialize)]
struct Amount {
    currency: String,
    value: Box<RawValue>,
    #[serde(flatten)]
    _extra: IgnoredAny,
}

const ATTOS_PER_NANO: i128 = 1_000_000_000;
const MAX_LINE_ATTOS: i128 = 1_000_000_000 * NANOS as i128 * ATTOS_PER_NANO;

/// Parse a nonnegative JSON decimal or scientific number at 10^-18 USD.
fn attodollars(raw: &RawValue) -> Result<i128> {
    let number = raw.get();
    // RawValue has already validated JSON syntax; exclude strings, negatives
    // and other non-numeric tokens before interpreting any digits.
    if !matches!(number.as_bytes().first(), Some(b'0'..=b'9')) {
        return Err("invalid Platform cost amount".into());
    }
    let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let exponent: i32 = exponent
        .parse()
        .map_err(|_| "invalid Platform cost precision")?;
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let significant = digits.trim_end_matches('0');
    if significant.is_empty() {
        return Ok(0);
    }
    // Count places relative to the original decimal point, ignoring trailing
    // zeroes. Widen before adding even an extreme, untrusted JSON exponent.
    let shift = 18 + i64::from(exponent) + whole.len() as i64 - significant.len() as i64;
    if !(0..=27).contains(&shift) {
        return Err("invalid Platform cost precision".into());
    }
    significant
        .parse::<i128>()
        .ok()
        .and_then(|v| v.checked_mul(10_i128.pow(shift as u32)))
        .filter(|v| *v <= MAX_LINE_ATTOS)
        .ok_or_else(|| "Platform cost out of range".into())
}

impl Bucket {
    fn usd_nanos(&self) -> Result<i64> {
        if self.results.len() > 1024 {
            return Err("invalid Platform costs bucket".into());
        }
        let mut total = 0_i128;
        for line in &self.results {
            if line.object != "organization.costs.result" || line.amount.currency != "usd" {
                return Err("unsupported Platform cost result".into());
            }
            total += attodollars(&line.amount.value)?;
        }
        // At most 1024 * 10^27 attodollars fit comfortably in i128. Round
        // once per bucket, half up, never reporting a positive charge as zero.
        let nanos = (total + ATTOS_PER_NANO / 2) / ATTOS_PER_NANO;
        if total > 0 && nanos == 0 {
            return Err("invalid Platform cost precision".into());
        }
        i64::try_from(nanos).map_err(|_| "Platform cost out of range".into())
    }
}

impl Page {
    /// The query filters [from,to), including a partial first UTC day. Normalize
    /// only the labels, never prorate the amount returned for that explicit query.
    pub(super) fn points(&self, from: i64, to: i64, now: i64) -> Result<Vec<Point>> {
        if self.object != "page" || self.data.len() > 180 {
            return Err("invalid Platform costs page".into());
        }
        let mut points = Vec::with_capacity(self.data.len());
        for row in &self.data {
            let start = row.start_time;
            let end = row.end_time;
            if row.object != "bucket"
                || start < from.div_euclid(DAY) * DAY
                || start >= to
                || (start % DAY != 0 && (start - from) % DAY != 0)
                || end <= start
                || end > start + DAY
            {
                return Err("invalid Platform cost interval".into());
            }
            points.push(Point {
                from_utc: start.max(from),
                // The provider may label the final bucket with the full UTC
                // day boundary. Never claim observation past the query cutoff.
                to_utc: end.min(to),
                observed_at: now,
                usd_nanos: row.usd_nanos()?,
            });
        }
        Ok(points)
    }
}

pub(super) fn save(
    conn: &Connection,
    account: i64,
    generation: i64,
    points: &[Point],
) -> Result<()> {
    let mut seen = BTreeSet::new();
    for p in points {
        if !seen.insert(p.from_utc) {
            return Err("duplicate Platform costs bucket".into());
        }
        conn.execute("INSERT INTO platform_cost_history(account_id,generation,day,end_at,observed_at,usd_nanos) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(account_id,day) DO UPDATE SET generation=excluded.generation,end_at=excluded.end_at,observed_at=excluded.observed_at,usd_nanos=excluded.usd_nanos WHERE excluded.generation>generation OR (excluded.generation=generation AND excluded.observed_at>=observed_at)",params![account,generation,p.from_utc,p.to_utc,p.observed_at,p.usd_nanos])?;
    }
    Ok(())
}

pub fn history(
    conn: &Connection,
    account: i64,
    from: i64,
    to: i64,
    now: i64,
) -> Result<Option<History>> {
    let generation = conn
        .query_row(
            "SELECT generation FROM account_platform_credentials WHERE account_id=?1",
            [account],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let Some(generation) = generation else {
        return Ok(None);
    };
    let from_day = from.div_euclid(DAY) * DAY;
    let mut stmt = conn.prepare("SELECT day,end_at,observed_at,usd_nanos FROM platform_cost_history WHERE account_id=?1 AND generation=?2 AND day>=?3 AND day<?4 AND observed_at<=?5 ORDER BY day LIMIT 367")?;
    let points = stmt
        .query_map(params![account, generation, from_day, to, now], |r| {
            Ok(Point {
                from_utc: r.get(0)?,
                to_utc: r.get(1)?,
                observed_at: r.get(2)?,
                usd_nanos: r.get(3)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // Never attribute the full daily amount to a shorter selected interval.
    let points = points
        .into_iter()
        .filter(|p| p.from_utc >= from && p.to_utc <= to)
        .collect();
    Ok(Some(History {
        from_utc: from,
        to_utc: to,
        interval_seconds: DAY,
        points,
    }))
}
use rusqlite::OptionalExtension;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Budget {
    pub cycle_start: i64,
    pub reset_at: i64,
    pub initial_usd_nanos: Option<i64>,
    pub remaining_usd_nanos: Option<i64>,
    pub spent_usd_nanos: Option<i64>,
    pub through_utc: Option<i64>,
    pub stale: bool,
}

pub fn snapshot(conn: &Connection, account: i64, now: i64) -> Result<Snapshot> {
    Ok(summary(conn, account, now)?.0)
}

pub(crate) fn summary(conn: &Connection, account: i64, now: i64) -> Result<(Snapshot, Budget)> {
    let subscription = crate::subscription::snapshot(conn, account)?;
    let day = subscription.as_ref().and_then(|s| s.billing_day);
    let (from, reset_at) = reporting_window(now, day)?;
    let to: Option<i64> = conn.query_row("SELECT costs_to_utc FROM platform_refresh r JOIN account_platform_credentials c USING(account_id) WHERE r.account_id=?1 AND r.generation=c.generation AND r.observed_at<=?2", params![account,now],|r|r.get(0)).optional()?.flatten();
    let to = to.filter(|to| *to <= now && *to > from).unwrap_or(now);
    let history =
        history(conn, account, from, to, now)?.ok_or("Platform configuration unavailable")?;
    let mut expected = from;
    let mut spent = 0_i64;
    for p in &history.points {
        if p.from_utc != expected {
            break;
        }
        expected = p.to_utc;
        spent = spent
            .checked_add(p.usd_nanos)
            .ok_or("Platform cost out of range")?;
    }
    let complete = expected == to && !history.points.is_empty();
    let budget_cents = subscription.and_then(|s| s.effective_api_budget_cents);
    let initial_usd_nanos = budget_cents.map(|c| c as i64 * 10_000_000);
    let through_utc = (expected > from).then_some(expected);
    let spent_usd_nanos = through_utc.map(|_| spent);
    let budget = Budget {
        cycle_start: from,
        reset_at,
        initial_usd_nanos,
        remaining_usd_nanos: initial_usd_nanos
            .zip(spent_usd_nanos)
            .map(|(limit, used)| (limit - used).max(0)),
        spent_usd_nanos,
        through_utc,
        // Costs are published in daily UTC buckets. A successful refresh whose
        // coverage ends at the last published boundary is current router data;
        // the provider's publication lag is represented by `through_utc`.
        // Request failures are applied by platform::snapshot via refresh_error.
        stale: false,
    };
    Ok((
        Snapshot {
            from_utc: from,
            to_utc: to,
            observed_at: history.points.iter().map(|p| p.observed_at).max(),
            basis: if day.is_some() {
                "billing_day_utc"
            } else {
                "calendar_month_utc"
            }
            .into(),
            spent_usd_nanos: complete.then_some(spent),
            budget_cents,
            complete,
        },
        budget,
    ))
}

/// A reporting convention, not an inferred credit-grant or renewal timestamp.
pub(crate) fn reporting_window(now: i64, day: Option<u8>) -> Result<(i64, i64)> {
    let date = Utc
        .timestamp_opt(now, 0)
        .single()
        .ok_or("invalid Platform observation time")?;
    let start = |year, month| -> Result<i64> {
        let (next_year, next_month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        let next = Utc
            .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
            .single()
            .ok_or("invalid Platform reporting window")?;
        let last = (next - chrono::Duration::days(1)).day();
        Ok(Utc
            .with_ymd_and_hms(year, month, u32::from(day.unwrap_or(1)).min(last), 0, 0, 0)
            .single()
            .ok_or("invalid Platform reporting window")?
            .timestamp())
    };
    let current = start(date.year(), date.month())?;
    if current <= now {
        let next = date
            .checked_add_months(chrono::Months::new(1))
            .ok_or("invalid Platform reporting window")?;
        Ok((current, start(next.year(), next.month())?))
    } else {
        let (year, month) = if date.month() == 1 {
            (date.year() - 1, 12)
        } else {
            (date.year(), date.month() - 1)
        };
        Ok((start(year, month)?, current))
    }
}

fn dollars(nanos: Option<i64>) -> String {
    nanos
        .map(|n| crate::money::usd(n as f64 / 1e9))
        .unwrap_or_else(|| "Unknown".into())
}

pub(super) fn render(platform: &serde_json::Value) -> String {
    let budget = &platform["budget"];
    if !budget.is_object() {
        return "Platform API  ·  Unknown".into();
    }
    let date = |v: &serde_json::Value| {
        v.as_i64()
            .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
            .map(|at| {
                at.with_timezone(&chrono::Local)
                    .format("%b %-d, %Y %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| "Unknown".into())
    };
    format!("Platform API  ·  {} / {} estimated left{}\nOrganization costs: {} · through {}\n{} · resets {}",
        dollars(budget["remaining_usd_nanos"].as_i64()),dollars(budget["initial_usd_nanos"].as_i64()),
        if budget["stale"]==true {" · delayed"}else{""},dollars(budget["spent_usd_nanos"].as_i64()),date(&budget["through_utc"]),
        if platform["costs"]["basis"]=="billing_day_utc" {"Billing cycle"}else{"Calendar month (UTC)"},date(&budget["reset_at"]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bucket_nanos(values: &[&str]) -> Result<i64> {
        // Use the wire tokens rather than json!(), which would round through f64.
        let results = values
            .iter()
            .map(|value| format!(r#"{{"object":"organization.costs.result","amount":{{"currency":"usd","value":{value}}}}}"#))
            .collect::<Vec<_>>()
            .join(",");
        let bucket: Bucket = serde_json::from_str(&format!(
            r#"{{"object":"bucket","start_time":0,"end_time":86400,"results":[{results}]}}"#
        ))?;
        bucket.usd_nanos()
    }

    #[test]
    fn costs_keep_wire_precision_and_round_only_the_bucket_total() {
        assert_eq!(bucket_nanos(&[]).unwrap(), 0);
        assert_eq!(bucket_nanos(&["0", "0.000", "0e-12"]).unwrap(), 0);
        assert_eq!(
            bucket_nanos(&["0.9223470770000000000"]).unwrap(),
            922_347_077
        );
        assert_eq!(bucket_nanos(&["0.06", "1.25E-6"]).unwrap(), 60_001_250);
        assert_eq!(
            bucket_nanos(&["0.2500000004", "4e-10"]).unwrap(),
            250_000_001
        );
        assert_eq!(bucket_nanos(&["0.0000000005", "5e-10"]).unwrap(), 1);
        assert_eq!(bucket_nanos(&["0.9999999995"]).unwrap(), NANOS);
        assert_eq!(
            bucket_nanos(&["123456789.123456789499999999"]).unwrap(),
            123_456_789_123_456_789
        );
        assert_eq!(
            bucket_nanos(&["123456789.123456789499999999", "10e-19"]).unwrap(),
            123_456_789_123_456_790
        );
        assert_eq!(bucket_nanos(&["1e+9"]).unwrap(), 1_000_000_000 * NANOS);
    }

    #[test]
    fn invalid_or_out_of_range_costs_do_not_become_zero_or_overflow() {
        for invalid in [
            "null",
            "true",
            r#""0.25""#,
            "{}",
            "[]",
            "-1",
            "1e-10",
            "1e-19",
            "1.0000000000000000001",
            "1e2147483647",
            "1e-2147483648",
            "1e99999999999",
            "1000000000.0000000001",
        ] {
            assert!(bucket_nanos(&[invalid]).is_err(), "{invalid}");
        }
        assert!(bucket_nanos(&["1e9"; 10]).is_err());
        assert!(bucket_nanos(&["0"; 1025]).is_err());
    }

    #[test]
    fn filtered_costs_require_usd_amounts_and_known_results() {
        let base = 1_800_000_000 / DAY * DAY;
        let mut page = json!({"object":"page","has_more":false,"data":[{"object":"bucket","start_time":base,"end_time":base+DAY,"results":[{"object":"organization.costs.result","amount":{"currency":"usd","value":0.00000125}}]}]});
        let parse = |value: &serde_json::Value| -> Result<Vec<Point>> {
            let page: Page = serde_json::from_str(&value.to_string())?;
            page.points(base, base + 3600, base + 3600)
        };
        let partial = parse(&page).unwrap();
        assert_eq!(partial[0].to_utc, base + 3600);
        assert_eq!(
            partial[0].usd_nanos, 1250,
            "a filtered partial-day amount is not interpolated"
        );
        for result in [
            json!({"object":"organization.costs.result","amount":{"currency":"eur","value":1}}),
            json!({"object":"organization.costs.result","amount":{"currency":"usd"}}),
            json!({"object":"other","amount":{"currency":"usd","value":1}}),
            json!({"object":"organization.costs.result","amount":["usd",1]}),
            json!(["organization.costs.result",{"currency":"usd","value":1}]),
        ] {
            page["data"][0]["results"][0] = result;
            assert!(parse(&page).is_err());
        }
        page["data"][0] = json!(["bucket", base, base + DAY, []]);
        assert!(parse(&page).is_err());
        assert!(parse(&json!(["page", false, null, []])).is_err());
    }

    #[test]
    fn reporting_days_clamp_short_months_without_claiming_a_grant() {
        let now = Utc
            .with_ymd_and_hms(2028, 2, 29, 12, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(reporting_window(now, Some(31)).unwrap().0, now - 12 * 3600);
        assert_eq!(
            reporting_window(now, None).unwrap().0,
            Utc.with_ymd_and_hms(2028, 2, 1, 0, 0, 0)
                .unwrap()
                .timestamp()
        );
    }
}
