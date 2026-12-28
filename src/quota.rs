//! Passive Codex quota observations, independent of local token usage.
use crate::Result;
use reqwest::header::HeaderMap;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const BACKOFF_SECONDS: i64 = 60;
const MAX_TIMESTAMP: i64 = 253_402_300_799;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Window {
    pub kind: String,
    pub used_percent: f64,
    pub remaining_percent: f64,
    pub window_minutes: Option<i64>,
    pub reset_at: Option<i64>,
    pub observed_at: i64,
    pub status: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Summary {
    pub status: String,
    pub windows: Vec<Window>,
    pub cooldown_until: Option<i64>,
    pub cooldown_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatgpt_credits: Option<ChatGptCredits>,
}

/// Shared ChatGPT/Codex usage credits. The provider does not identify their
/// origin (promotional or purchased) or report the initial balance.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatGptCredits {
    pub has_credits: bool,
    pub unlimited: bool,
    pub balance: Option<f64>,
    pub spend_blocked: bool,
    pub observed_at: i64,
}

impl Summary {
    pub(crate) fn included_exhausted(&self, now: i64) -> bool {
        self.windows.iter().any(|w| {
            w.status == "current" && w.used_percent >= 100. && w.reset_at.is_some_and(|at| at > now)
        })
    }

    pub(crate) fn has_usable_credits(&self, now: i64) -> bool {
        self.cooldown_until.is_none()
            && self.chatgpt_credits.as_ref().is_some_and(|c| {
                crate::routing::fresh(c.observed_at, now)
                    && !c.spend_blocked
                    && (c.unlimited || (c.has_credits && c.balance.is_none_or(|b| b > 0.)))
            })
    }

    pub(crate) fn exhausted(&self, now: i64) -> bool {
        self.cooldown_until.is_some()
            || (self.included_exhausted(now) && !self.has_usable_credits(now))
    }
}

#[derive(Default)]
struct CreditUpdate {
    flags: Option<(bool, bool)>,
    balance: Option<f64>,
    // Only the dedicated usage endpoint reports spend controls.
    spend_blocked: Option<bool>,
}

impl CreditUpdate {
    fn parse(has: Option<bool>, unlimited: Option<bool>, balance: &Value) -> Self {
        let parsed = match balance {
            Value::Null => None,
            Value::String(s) if s.len() <= 64 => s.trim().parse::<f64>().ok(),
            _ => balance.as_f64(),
        }
        .filter(|n| n.is_finite());
        if !balance.is_null() && parsed.is_none() {
            return Self::default();
        }
        Self {
            flags: has.zip(unlimited),
            balance: parsed,
            spend_blocked: None,
        }
    }

    fn from_json(value: &Value) -> Self {
        Self::parse(
            value["has_credits"].as_bool(),
            value["unlimited"].as_bool(),
            &value["balance"],
        )
    }
}

pub(crate) struct Sample {
    kind: &'static str,
    used: f64,
    minutes: Option<i64>,
    reset: Option<i64>,
}

#[derive(Default)]
pub(crate) struct Observation {
    windows: Vec<Sample>,
    credits: Option<CreditUpdate>,
    absent_windows: Vec<&'static str>,
    cooldown: Option<(i64, &'static str)>,
    live_allowed: bool,
}

fn timestamp(value: Option<i64>) -> Option<i64> {
    value.filter(|value| (0..=MAX_TIMESTAMP).contains(value))
}

fn sample(
    kind: &'static str,
    used: Option<f64>,
    minutes: Option<i64>,
    reset: Option<i64>,
) -> Option<Sample> {
    Some(Sample {
        kind,
        used: used.filter(|value| value.is_finite() && *value >= 0.0)?,
        minutes: minutes.filter(|value| *value > 0),
        reset: timestamp(reset),
    })
}

pub(crate) fn retry_at(value: &str, now: i64) -> Option<i64> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<i64>() {
        if seconds < 0 {
            return None;
        }
        return timestamp(now.checked_add(seconds));
    }
    timestamp(
        chrono::DateTime::parse_from_rfc2822(value)
            .ok()
            .map(|date| date.timestamp()),
    )
}

impl Observation {
    pub(crate) fn with_live_credits(mut self, usage: &Value) -> Self {
        let mut credits = CreditUpdate::from_json(&usage["credits"]);
        credits.spend_blocked = Some(usage["spend_control"]["reached"] == true);
        self.credits = Some(credits);
        self
    }

    // Only a dedicated live usage GET may authorize recovery, never an
    // inference success, header or unsolicited rate-limit event.
    pub(crate) fn with_live_allowed(mut self, allowed: bool) -> Self {
        self.live_allowed = allowed;
        self
    }

    /// Only an explicit null in a dedicated live usage payload proves absence;
    /// missing inference headers/events never erase a historical window.
    pub(crate) fn with_live_absent_windows(mut self, kinds: Vec<&'static str>) -> Self {
        self.absent_windows = kinds;
        self
    }

    /// Forward only validated numeric general-meter metadata. Never proxy
    /// arbitrary header names/values or fabricate absent windows/credits.
    pub(crate) fn response_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for window in &self.windows {
            let used = window.used.to_string();
            if used.len() > 64 {
                continue;
            }
            for (field, value) in [
                ("used-percent", Some(used)),
                (
                    "window-minutes",
                    window.minutes.map(|value| value.to_string()),
                ),
                ("reset-at", window.reset.map(|value| value.to_string())),
            ] {
                if let Some(value) = value {
                    let name = reqwest::header::HeaderName::from_bytes(
                        format!("x-codex-{}-{field}", window.kind).as_bytes(),
                    )
                    .expect("fixed quota header");
                    headers.insert(name, value.parse().expect("validated numeric quota value"));
                }
            }
        }
        headers
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.windows.is_empty()
            && self.absent_windows.is_empty()
            && self.cooldown.is_none()
            && self.credits.is_none()
    }
    pub(crate) fn cooldown_until(&self) -> Option<i64> {
        self.cooldown.map(|(until, _)| until)
    }
    fn rejection(&mut self, retry: Option<i64>, reset: Option<i64>, now: i64) {
        let window_reset = self
            .windows
            .iter()
            .filter(|window| window.used >= 100.0)
            .filter_map(|window| window.reset)
            .filter(|at| *at > now)
            .max();
        let upstream_reset = timestamp(reset)
            .filter(|at| *at > now)
            .into_iter()
            .chain(window_reset)
            .max();
        self.cooldown = Some(match (retry.filter(|at| *at >= now), upstream_reset) {
            (Some(retry), Some(reset)) if reset > retry => (reset, "upstream_reset"),
            (Some(retry), _) => (retry, "retry_after"),
            (None, Some(reset)) => (reset, "upstream_reset"),
            _ => (now.saturating_add(BACKOFF_SECONDS), "local_backoff"),
        });
    }
}

pub(crate) fn headers(headers: &HeaderMap, status: u16, now: i64) -> Observation {
    let mut result = Observation::default();
    let flag = |name| {
        let value = headers.get(name)?.to_str().ok()?;
        if value == "1" || value.eq_ignore_ascii_case("true") {
            Some(true)
        } else if value == "0" || value.eq_ignore_ascii_case("false") {
            Some(false)
        } else {
            None
        }
    };
    if headers.contains_key("x-codex-credits-has-credits")
        || headers.contains_key("x-codex-credits-unlimited")
    {
        let balance = headers
            .get("x-codex-credits-balance")
            .map_or(Value::Null, |v| Value::from(v.to_str().unwrap_or_default()));
        result.credits = Some(CreditUpdate::parse(
            flag("x-codex-credits-has-credits"),
            flag("x-codex-credits-unlimited"),
            &balance,
        ));
    }
    for kind in ["primary", "secondary"] {
        let text = |suffix: &str| {
            headers
                .get(format!("x-codex-{kind}-{suffix}"))?
                .to_str()
                .ok()
        };
        if let Some(window) = sample(
            kind,
            text("used-percent").and_then(|v| v.parse().ok()),
            text("window-minutes").and_then(|v| v.parse().ok()),
            text("reset-at").and_then(|v| v.parse().ok()),
        ) {
            result.windows.push(window);
        }
    }
    if status == 429 {
        result.rejection(
            headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| retry_at(v, now)),
            None,
            now,
        );
    }
    result
}

pub(crate) fn http(
    headers: &HeaderMap,
    status: u16,
    body: Option<&Value>,
    now: i64,
) -> Observation {
    let mut result = self::headers(headers, status, now);
    if status == 429 {
        result.rejection(
            headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| retry_at(v, now)),
            body.and_then(|body| body.pointer("/error/resets_at"))
                .and_then(Value::as_i64),
            now,
        );
    }
    result
}

pub(crate) fn event(event: &Value, now: i64) -> Observation {
    let mut result = Observation::default();
    if event.get("type").and_then(Value::as_str) == Some("codex.rate_limits") {
        let limit = event
            .get("metered_limit_name")
            .and_then(Value::as_str)
            .or_else(|| event.get("limit_name").and_then(Value::as_str));
        // Model-specific meters need a model-to-bucket mapping before they can
        // be used as an account-wide quota. Only the shared Codex meter is read.
        if limit.is_none_or(|value| value.trim().eq_ignore_ascii_case("codex")) {
            result.credits = event.get("credits").map(CreditUpdate::from_json);
            for kind in ["primary", "secondary"] {
                if let Some(window) = event.get("rate_limits").and_then(|limits| limits.get(kind)) {
                    if let Some(window) = sample(
                        kind,
                        window.get("used_percent").and_then(Value::as_f64),
                        window.get("window_minutes").and_then(Value::as_i64),
                        window.get("reset_at").and_then(Value::as_i64),
                    ) {
                        result.windows.push(window);
                    }
                }
            }
        }
    }
    let error = event
        .get("error")
        .filter(|error| error.is_object())
        .or_else(|| {
            event
                .pointer("/response/error")
                .filter(|error| error.is_object())
        });
    let rate_error = error.is_some_and(|error| {
        ["type", "code"].iter().any(|key| {
            matches!(
                error.get(*key).and_then(Value::as_str),
                Some(
                    "usage_limit_reached"
                        | "insufficient_quota"
                        | "rate_limit_exceeded"
                        | "slow_down"
                        | "rate_limit_error"
                )
            )
        })
    });
    if event.get("status").and_then(Value::as_u64) == Some(429) || rate_error {
        let mut parsed = HeaderMap::new();
        if let Some(values) = event.get("headers").and_then(Value::as_object) {
            for (name, value) in values {
                let known = name.eq_ignore_ascii_case("retry-after")
                    || ["primary", "secondary"].iter().any(|kind| {
                        ["used-percent", "window-minutes", "reset-at"]
                            .iter()
                            .any(|field| {
                                name.eq_ignore_ascii_case(&format!("x-codex-{kind}-{field}"))
                            })
                    });
                if !known {
                    continue;
                }
                let text = match value {
                    Value::String(value) => value.clone(),
                    Value::Number(number) => number.to_string(),
                    _ => continue,
                };
                if text.len() > 128 {
                    continue;
                }
                if let (Ok(name), Ok(value)) = (
                    reqwest::header::HeaderName::from_bytes(name.as_bytes()),
                    reqwest::header::HeaderValue::from_str(&text),
                ) {
                    parsed.insert(name, value);
                }
            }
        }
        result = headers(&parsed, 200, now);
        result.rejection(
            parsed
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| retry_at(v, now)),
            error
                .and_then(|error| error.get("resets_at"))
                .and_then(Value::as_i64),
            now,
        );
    }
    result
}

pub(crate) fn save(
    conn: &mut Connection,
    account: i64,
    generation: i64,
    order: i64,
    observation: Observation,
    now: i64,
) -> Result<()> {
    if account < 0 {
        // Platform has no Codex percentage windows. Never contaminate the
        // parent subscription with API headers or clear a rejection on success.
        return if let Some(until) = observation.cooldown_until() {
            crate::platform::routes::quota(conn, account, generation, order, until)
        } else {
            Ok(())
        };
    }
    if observation.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    let valid: bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM oauth_accounts WHERE id=?1 AND generation=?2 AND state='active')",params![account,generation],|row|row.get(0))?;
    if !valid {
        return Ok(());
    }
    if let Some(credits) = observation.credits {
        let (has, unlimited) = credits.flags.unzip();
        tx.execute(
            "INSERT INTO oauth_chatgpt_credits
             (account_id,generation,request_order,observed_at,has_credits,unlimited,balance,spend_blocked)
             VALUES(?1,?2,?3,?4,?5,?6,?7,COALESCE(?8,0))
             ON CONFLICT(account_id) DO UPDATE SET
               generation=excluded.generation, request_order=excluded.request_order,
               observed_at=excluded.observed_at, has_credits=excluded.has_credits,
               unlimited=excluded.unlimited, balance=excluded.balance,
               spend_blocked=CASE WHEN generation=excluded.generation THEN COALESCE(?8,spend_blocked)
                                  ELSE excluded.spend_blocked END
             WHERE generation<>excluded.generation OR request_order<=excluded.request_order",
            params![account,generation,order,now,has,unlimited,credits.balance,credits.spend_blocked],
        )?;
    }
    if observation.live_allowed && observation.cooldown.is_none() && !observation.windows.is_empty()
    {
        // The order was allocated before the GET. Any subsequently saved
        // rejection for this account invalidates this conservative fence.
        // This also covers rejections without windows and identical deadlines.
        tx.execute("UPDATE oauth_accounts SET cooldown_until=NULL,cooldown_source=NULL WHERE id=?1 AND cooldown_source='upstream_reset' AND cooldown_order<?2 AND NOT EXISTS(SELECT 1 FROM oauth_quota_windows WHERE account_id=?1 AND request_order>?2)",params![account,order])?;
    }
    for kind in observation.absent_windows {
        tx.execute("INSERT INTO oauth_quota_absences(account_id,kind,request_order) VALUES(?1,?2,?3) ON CONFLICT(account_id,kind) DO UPDATE SET request_order=excluded.request_order WHERE excluded.request_order>oauth_quota_absences.request_order", params![account,kind,order])?;
        tx.execute(
            "DELETE FROM oauth_quota_windows WHERE account_id=?1 AND kind=?2 AND request_order<=?3",
            params![account, kind, order],
        )?;
    }
    for window in observation.windows {
        let accepted = tx.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE NOT EXISTS(SELECT 1 FROM oauth_quota_absences WHERE account_id=?1 AND kind=?2 AND request_order>=?7)
            ON CONFLICT(account_id,kind) DO UPDATE SET used_percent=excluded.used_percent,window_minutes=excluded.window_minutes,reset_at=excluded.reset_at,observed_at=excluded.observed_at,request_order=excluded.request_order
            WHERE excluded.request_order >= oauth_quota_windows.request_order",
            params![account,window.kind,window.used,window.minutes,window.reset,now,order])?;
        if accepted > 0 && now >= 0 {
            tx.execute("INSERT INTO oauth_quota_history(account_id,kind,hour,observed_at,used_percent,window_minutes,reset_at,request_order) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
                ON CONFLICT(account_id,kind,hour) DO UPDATE SET observed_at=excluded.observed_at,used_percent=excluded.used_percent,window_minutes=excluded.window_minutes,reset_at=excluded.reset_at,request_order=excluded.request_order
                WHERE excluded.request_order>=oauth_quota_history.request_order AND excluded.observed_at>=oauth_quota_history.observed_at",
                params![account,window.kind,now/crate::quota_history::INTERVAL*crate::quota_history::INTERVAL,now,window.used,window.minutes,window.reset,order])?;
            // Retain a hard per-window bound even if the host clock moves backward.
            tx.execute("DELETE FROM oauth_quota_history WHERE account_id=?1 AND kind=?2 AND hour<(SELECT MAX(hour) FROM oauth_quota_history WHERE account_id=?1 AND kind=?2)-(?3-1)*?4",params![account,window.kind,crate::quota_history::RETENTION_BUCKETS,crate::quota_history::INTERVAL])?;
        }
    }
    crate::quota_history::prune(&tx, now)?;
    if let Some((until, source)) = observation.cooldown {
        // Concurrent successful requests never clear a rejection. Multiple
        // rejections may extend cooldown but cannot shorten it.
        // Advance even for an unchanged deadline or an older in-flight request:
        // a live usage GET already in progress must not erase this rejection.
        let rejection_order = crate::health::next(&tx)?;
        tx.execute(
            "UPDATE oauth_accounts SET cooldown_order=?1 WHERE id=?2",
            params![rejection_order, account],
        )?;
        tx.execute("UPDATE oauth_accounts SET cooldown_until=?1,cooldown_source=?2 WHERE id=?3 AND (cooldown_until IS NULL OR cooldown_until<=?1)",params![until,source,account])?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn blocked_until(conn: &Connection, account: i64, now: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT cooldown_until FROM oauth_accounts WHERE id=?1",
            [account],
            |row| row.get::<_, Option<i64>>(0),
        )?
        .filter(|at| *at > now))
}

pub fn summary(conn: &Connection, account: i64, now: i64) -> Result<Summary> {
    let (until, source, chatgpt_credits): (Option<i64>, Option<String>, _) = conn.query_row(
        "SELECT a.cooldown_until,a.cooldown_source,c.has_credits,c.unlimited,c.balance,c.spend_blocked,c.observed_at
         FROM oauth_accounts a LEFT JOIN oauth_chatgpt_credits c
           ON c.account_id=a.id AND c.generation=a.generation AND c.request_order>a.cooldown_order
         WHERE a.id=?1",
        [account],
        |row| {
            let credits = match (row.get(2)?, row.get(3)?) {
                (Some(has_credits), Some(unlimited)) => Some(ChatGptCredits {
                    has_credits, unlimited, balance: row.get(4)?, spend_blocked: row.get(5)?, observed_at: row.get(6)?,
                }),
                _ => None,
            };
            Ok((row.get(0)?, row.get(1)?, credits))
        },
    )?;
    let until = until.filter(|at| *at > now);
    let mut stmt=conn.prepare("SELECT kind,used_percent,window_minutes,reset_at,observed_at FROM oauth_quota_windows WHERE account_id=?1 ORDER BY kind")?;
    let windows = stmt
        .query_map([account], |row| {
            let used = row.get::<_, f64>(1)?;
            let reset = row.get::<_, Option<i64>>(3)?;
            let observed = row.get::<_, i64>(4)?;
            Ok(Window {
                kind: row.get(0)?,
                used_percent: used,
                remaining_percent: (100.0 - used).max(0.0),
                window_minutes: row.get(2)?,
                reset_at: reset,
                observed_at: observed,
                status: if reset.is_some_and(|at| at <= now) {
                    "reset_elapsed"
                } else if observed > now || now.saturating_sub(observed) >= 60 {
                    "stale"
                } else {
                    "current"
                }
                .into(),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(Summary {
        status: if until.is_some() {
            "cooldown"
        } else if windows.is_empty() {
            "unknown"
        } else if windows.iter().any(|window| window.status != "current") {
            "stale"
        } else {
            "observed"
        }
        .into(),
        windows,
        chatgpt_credits,
        cooldown_until: until,
        cooldown_source: if until.is_some() { source } else { None },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_absence_erases_only_older_windows_and_alone_cannot_clear_cooldown() {
        let mut conn = database();
        put(&mut conn, 10, rate(50.0, 2000));
        let absent = || {
            Observation::default()
                .with_live_allowed(true)
                .with_live_absent_windows(vec!["primary"])
        };
        save(&mut conn, 1, 0, 9, absent(), 1001).unwrap();
        assert_eq!(summary(&conn, 1, 1001).unwrap().windows.len(), 1);
        conn.execute("UPDATE oauth_accounts SET cooldown_until=2000,cooldown_source='upstream_reset' WHERE id=1",[]).unwrap();
        save(&mut conn, 1, 0, 11, absent(), 1002).unwrap();
        let report = summary(&conn, 1, 1002).unwrap();
        assert!(report.windows.is_empty());
        assert_eq!(report.cooldown_until, Some(2000));
        // The absence fence survives a late event and a database reopen/init.
        crate::store::init(&conn).unwrap();
        put(&mut conn, 10, rate(100.0, 2000));
        assert!(summary(&conn, 1, 1003).unwrap().windows.is_empty());
        put(&mut conn, 12, rate(25.0, 2000));
        assert_eq!(
            summary(&conn, 1, 1003).unwrap().windows[0].used_percent,
            25.0
        );
    }
    use serde_json::json;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::init(&conn).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('private-account','active',X'00',9999,1000)", []).unwrap();
        conn
    }
    fn rate(used: f64, reset: i64) -> Value {
        json!({"type":"codex.rate_limits","rate_limits":{"primary":{"used_percent":used,"window_minutes":7200,"reset_at":reset}}})
    }
    fn put(conn: &mut Connection, order: i64, value: Value) {
        save(conn, 1, 0, order, event(&value, 1000), 1000).unwrap();
    }

    #[test]
    fn chatgpt_credits_are_independent_ordered_and_generation_scoped() {
        let mut conn = database();
        let mut value = rate(100., 2000);
        value["credits"] =
            json!({"has_credits":true,"unlimited":false,"balance":"12.50","private":"discard"});
        put(&mut conn, 2, value.clone());
        let first = summary(&conn, 1, 1000).unwrap();
        assert!(first.included_exhausted(1000));
        assert!(!first.exhausted(1000));
        assert!(!first.has_usable_credits(999));
        assert!(first.has_usable_credits(1059));
        assert!(!first.has_usable_credits(1060));
        assert_eq!(first.chatgpt_credits.unwrap().balance, Some(12.5));
        put(&mut conn, 3, rate(100., 2000)); // No credit update.
        let mut special = value.clone();
        special["metered_limit_name"] = json!("specific-model");
        special["credits"] = Value::Null;
        put(&mut conn, 4, special);
        assert!(summary(&conn, 1, 1000).unwrap().has_usable_credits(1000));

        let mut h = HeaderMap::new();
        h.insert("x-codex-credits-has-credits", "1".parse().unwrap());
        h.insert("x-codex-credits-unlimited", "false".parse().unwrap());
        h.insert("x-codex-credits-balance", "0".parse().unwrap());
        let update = headers(&h, 200, 1000);
        assert!(!update.is_empty() && update.response_headers().is_empty());
        save(&mut conn, 1, 0, 6, update, 1000).unwrap();
        put(&mut conn, 5, value.clone());
        let zero = summary(&conn, 1, 1000).unwrap();
        assert!(zero.exhausted(1000));
        assert_eq!(zero.chatgpt_credits.unwrap().balance, Some(0.));

        let blocked = Observation::default().with_live_credits(&json!({
            "credits": value["credits"], "spend_control": {"reached":true}
        }));
        save(&mut conn, 1, 0, 7, blocked, 1000).unwrap();
        put(&mut conn, 8, value.clone());
        assert!(summary(&conn, 1, 1000).unwrap().exhausted(1000));
        let live = Observation::default().with_live_credits(&value);
        save(&mut conn, 1, 0, 9, live, 1000).unwrap();
        assert!(!summary(&conn, 1, 1000).unwrap().exhausted(1000));
        conn.execute("UPDATE oauth_accounts SET generation=1", [])
            .unwrap();
        put(&mut conn, 10, value);
        assert!(summary(&conn, 1, 1000).unwrap().chatgpt_credits.is_none());
    }

    #[test]
    fn chatgpt_credits_never_infer_availability_from_an_amount_or_a_reset() {
        let mut conn = database();
        put(&mut conn, 1, rate(100., 2000));
        for (i, (credits, usable)) in [
            (json!({"has_credits":true,"unlimited":false}), true),
            (
                json!({"has_credits":true,"unlimited":false,"balance":"NaN"}),
                false,
            ),
            (
                json!({"has_credits":false,"unlimited":false,"balance":500}),
                false,
            ),
            (
                json!({"has_credits":true,"unlimited":false,"balance":-2}),
                false,
            ),
            (json!({"has_credits":false,"unlimited":true}), true),
            (Value::Null, false),
        ]
        .into_iter()
        .enumerate()
        {
            let update = Observation::default().with_live_credits(&json!({
                "credits":credits, "rate_limit_reset_credits":{"available_count":4}
            }));
            save(&mut conn, 1, 0, 2 + i as i64, update, 1000).unwrap();
            assert_eq!(
                summary(&conn, 1, 1000).unwrap().has_usable_credits(1000),
                usable
            );
        }
        put(
            &mut conn,
            2,
            json!({"type":"codex.rate_limits","credits":{"unlimited":true,"has_credits":true}}),
        );
        assert!(summary(&conn, 1, 1000).unwrap().chatgpt_credits.is_none());
    }

    #[test]
    fn windows_keep_reported_duration_and_unknown_fields_without_inventing_resets() {
        let mut conn = database();
        put(&mut conn, 1, rate(100.5, 2000));
        let report = summary(&conn, 1, 1001).unwrap();
        assert_eq!(report.windows[0].window_minutes, Some(7200));
        assert_eq!(report.windows[0].used_percent, 100.5);
        assert_eq!(report.windows[0].remaining_percent, 0.0);
        assert_eq!(report.status, "observed");
        assert!(blocked_until(&conn, 1, 1001).unwrap().is_none());
        put(
            &mut conn,
            2,
            json!({"type":"codex.rate_limits","rate_limits":{"primary":{"used_percent":0,"window_minutes":-1,"reset_at":-1}}}),
        );
        let window = summary(&conn, 1, 1001).unwrap().windows.remove(0);
        assert_eq!(window.used_percent, 0.0);
        assert_eq!(window.window_minutes, None);
        assert_eq!(window.reset_at, None);
        for value in [
            json!({}),
            json!({"used_percent":-1}),
            json!({"used_percent":"99"}),
        ] {
            assert!(event(
                &json!({"type":"codex.rate_limits","rate_limits":{"secondary":value}}),
                1000
            )
            .is_empty());
        }
        let mut other = rate(90.0, 3000);
        other["metered_limit_name"] = json!("gpt-test");
        assert!(event(&other, 1000).is_empty());
        other["metered_limit_name"] = Value::Null;
        other["limit_name"] = json!("gpt-test");
        assert!(event(&other, 1000).is_empty());
        assert!(sample("primary", Some(f64::NAN), None, None).is_none());
        assert!(sample("primary", Some(f64::INFINITY), None, None).is_none());
    }

    #[test]
    fn retry_after_dates_zero_and_body_reset_choose_actual_safe_retry_time() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "17".parse().unwrap());
        assert_eq!(
            self::headers(&headers, 429, 1000).cooldown,
            Some((1017, "retry_after"))
        );
        let body = json!({"error":{"type":"usage_limit_reached","resets_at":1010}});
        assert_eq!(
            http(&HeaderMap::new(), 429, Some(&body), 1000).cooldown,
            Some((1010, "upstream_reset"))
        );
        assert_eq!(
            http(&headers, 429, Some(&body), 1000).cooldown,
            Some((1017, "retry_after"))
        );
        let body = json!({"error":{"resets_at":1100}});
        assert_eq!(
            http(&headers, 429, Some(&body), 1000).cooldown,
            Some((1100, "upstream_reset"))
        );
        headers.insert("retry-after", "0".parse().unwrap());
        assert_eq!(
            self::headers(&headers, 429, 1000).cooldown,
            Some((1000, "retry_after"))
        );
        assert_eq!(
            retry_at("Wed, 30 Sep 2026 10:00:00 GMT", 1000),
            Some(1790762400)
        );
        for value in ["-1", "9223372036854775807", "not-a-date"] {
            headers.insert("retry-after", value.parse().unwrap());
            assert_eq!(
                self::headers(&headers, 429, 1000).cooldown,
                Some((1060, "local_backoff"))
            );
        }
        assert_eq!(self::headers(&headers, 503, 1000).cooldown, None);
    }

    #[test]
    fn wrapped_errors_read_only_known_headers_and_block_without_response_created() {
        let mut conn = database();
        put(
            &mut conn,
            1,
            json!({"type":"error","status":429,"headers":{"X-Codex-Primary-Used-Percent":"100","x-codex-primary-window-minutes":300,"x-codex-primary-reset-at":1200,"authorization":"private-secret"},"error":{"type":"usage_limit_reached","resets_at":1100}}),
        );
        let report = summary(&conn, 1, 1000).unwrap();
        assert_eq!(report.cooldown_until, Some(1200));
        assert_eq!(report.cooldown_source.as_deref(), Some("upstream_reset"));
        assert_eq!(report.windows[0].window_minutes, Some(300));
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("private-secret"));
        assert_eq!(event(&json!({"type":"response.failed","response":{"error":{"code":"rate_limit_exceeded"}}}),1000).cooldown,Some((1060,"local_backoff")));
        assert_eq!(event(&json!({"type":"response.failed","error":null,"response":{"error":{"code":"rate_limit_exceeded"}}}),1000).cooldown,Some((1060,"local_backoff")));
        assert!(event(
            &json!({"type":"error","error":{"code":"invalid_request_error"}}),
            1000
        )
        .is_empty());
    }

    #[test]
    fn older_requests_cannot_overwrite_windows_and_success_never_clears_cooldown() {
        let mut conn = database();
        put(&mut conn, 10, rate(75.0, 2000));
        put(&mut conn, 9, rate(20.0, 2000));
        assert_eq!(
            summary(&conn, 1, 1000).unwrap().windows[0].used_percent,
            75.0
        );
        put(&mut conn, 10, rate(76.0, 2000));
        assert_eq!(
            summary(&conn, 1, 1000).unwrap().windows[0].used_percent,
            76.0
        );
        put(
            &mut conn,
            11,
            json!({"type":"error","error":{"type":"usage_limit_reached","resets_at":2000}}),
        );
        put(&mut conn, 12, rate(10.0, 3000));
        put(
            &mut conn,
            13,
            json!({"type":"error","error":{"type":"usage_limit_reached","resets_at":1500}}),
        );
        assert_eq!(blocked_until(&conn, 1, 1999).unwrap(), Some(2000));
        assert_eq!(blocked_until(&conn, 1, 2000).unwrap(), None);
        assert_eq!(summary(&conn, 1, 2000).unwrap().cooldown_source, None);
        let elapsed = summary(&conn, 1, 3000).unwrap();
        assert_eq!(elapsed.status, "stale");
        assert_eq!(elapsed.windows[0].status, "reset_elapsed");
        assert_eq!(elapsed.windows[0].used_percent, 10.0);
    }

    #[test]
    fn generation_and_account_fences_discard_stale_credentials_observations() {
        let mut conn = database();
        conn.execute("UPDATE oauth_accounts SET generation=1", [])
            .unwrap();
        put(&mut conn, 1, rate(80.0, 2000));
        assert!(summary(&conn, 1, 1000).unwrap().windows.is_empty());
        save(&mut conn, 1, 1, 1, event(&rate(80.0, 2000), 1000), 1000).unwrap();
        conn.execute("UPDATE oauth_accounts SET state='disabled'", [])
            .unwrap();
        save(&mut conn, 1, 1, 2, event(&rate(90.0, 2000), 1000), 1000).unwrap();
        assert_eq!(
            summary(&conn, 1, 1000).unwrap().windows[0].used_percent,
            80.0
        );
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('other','active',X'00',9999,1000)",[]).unwrap();
        assert_eq!(summary(&conn, 2, 1000).unwrap().status, "unknown");
    }

    #[test]
    fn live_recovery_fences_even_windowless_unchanged_and_older_request_rejections() {
        for reset in [1500, 2000, 3000] {
            let mut conn = database();
            let rejection = |reset| json!({"type":"error","error":{"code":"usage_limit_reached","resets_at":reset}});
            let old_request = crate::health::next(&conn).unwrap();
            put(&mut conn, old_request, rejection(2000));
            let refresh = crate::health::next(&conn).unwrap();
            // An older in-flight request rejects after the usage GET starts.
            put(&mut conn, old_request, rejection(reset));
            assert!(summary(&conn, 1, 1000).unwrap().windows.is_empty());
            save(
                &mut conn,
                1,
                0,
                refresh,
                event(&rate(0.0, 4000), 1000).with_live_allowed(true),
                1000,
            )
            .unwrap();
            assert_eq!(
                blocked_until(&conn, 1, 1000).unwrap(),
                Some(reset.max(2000))
            );
            // The next fresh check can recover, without losing the fence.
            let refresh = crate::health::next(&conn).unwrap();
            save(
                &mut conn,
                1,
                0,
                refresh,
                event(&rate(0.0, 4000), 1000).with_live_allowed(true),
                1000,
            )
            .unwrap();
            assert_eq!(blocked_until(&conn, 1, 1000).unwrap(), None);
        }
    }

    #[test]
    fn live_recovery_preserves_newer_windows_generation_state_and_other_pause_sources() {
        for scenario in [
            "newer_window",
            "generation",
            "disabled",
            "reauth_required",
            "retry_after",
            "local_backoff",
            "unknown_source",
            "empty",
        ] {
            let mut conn = database();
            conn.execute(
                "UPDATE oauth_accounts SET cooldown_until=2000,cooldown_source='upstream_reset'",
                [],
            )
            .unwrap();
            let refresh = crate::health::next(&conn).unwrap();
            match scenario {
                "newer_window" => {
                    let order = crate::health::next(&conn).unwrap();
                    put(&mut conn, order, rate(100.0, 2000));
                }
                "generation" => {
                    conn.execute("UPDATE oauth_accounts SET generation=1", [])
                        .unwrap();
                }
                "disabled" | "reauth_required" => {
                    conn.execute("UPDATE oauth_accounts SET state=?1", [scenario])
                        .unwrap();
                }
                "retry_after" | "local_backoff" | "unknown_source" => {
                    conn.execute("UPDATE oauth_accounts SET cooldown_source=?1", [scenario])
                        .unwrap();
                }
                _ => {}
            }
            let observation = if scenario == "empty" {
                Observation::default()
            } else {
                event(&rate(0.0, 4000), 1000)
            };
            save(
                &mut conn,
                1,
                0,
                refresh,
                observation.with_live_allowed(true),
                1000,
            )
            .unwrap();
            assert_eq!(
                blocked_until(&conn, 1, 1000).unwrap(),
                Some(2000),
                "{scenario}"
            );
        }
    }

    #[test]
    fn live_recovery_is_account_scoped_and_atomic_with_window_storage() {
        let mut conn = database();
        conn.execute(
            "UPDATE oauth_accounts SET cooldown_until=2000,cooldown_source='upstream_reset'",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('other','active',X'00',9999,1000)", []).unwrap();
        let refresh = crate::health::next(&conn).unwrap();
        let other = crate::health::next(&conn).unwrap();
        crate::health::failure(
            &conn,
            (1, 0),
            crate::health::Scope::Responses,
            other,
            "transport",
            Some(2500),
            1000,
        )
        .unwrap();
        save(
            &mut conn,
            2,
            0,
            other,
            headers(&HeaderMap::new(), 429, 1000),
            1000,
        )
        .unwrap();
        conn.execute_batch("CREATE TRIGGER reject_window BEFORE INSERT ON oauth_quota_windows BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
        let recovered = || event(&rate(0.0, 4000), 1000).with_live_allowed(true);
        assert!(save(&mut conn, 1, 0, refresh, recovered(), 1000).is_err());
        assert_eq!(blocked_until(&conn, 1, 1000).unwrap(), Some(2000));
        conn.execute_batch("DROP TRIGGER reject_window").unwrap();
        save(&mut conn, 1, 0, refresh, recovered(), 1000).unwrap();
        assert_eq!(blocked_until(&conn, 1, 1000).unwrap(), None);
        assert_eq!(blocked_until(&conn, 2, 1000).unwrap(), Some(1060));
        assert_eq!(crate::health::paused(&conn, 1, 1000).unwrap(), Some(2500));
        assert_eq!(
            summary(&conn, 1, 1000).unwrap().windows[0].used_percent,
            0.0
        );
    }

    #[test]
    fn quota_write_failure_rolls_back_partial_window_and_cooldown_update() {
        let mut conn = database();
        conn.execute_batch("CREATE TRIGGER reject_cooldown BEFORE UPDATE OF cooldown_until ON oauth_accounts BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
        let value = json!({"type":"error","status":429,"headers":{"x-codex-primary-used-percent":"100","x-codex-primary-reset-at":"2000"}});
        assert!(save(&mut conn, 1, 0, 1, event(&value, 1000), 1000).is_err());
        assert!(summary(&conn, 1, 1000).unwrap().windows.is_empty());
        assert!(blocked_until(&conn, 1, 1000).unwrap().is_none());
    }
}
