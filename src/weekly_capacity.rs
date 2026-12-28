use crate::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PLUS_PRICE: u32 = 20;
const DEFAULT_PLUS_API_VALUE: f64 = 100.0;
// Work/Codex allowances announced Sep 29 and revised Oct 29, 2026.
const DEFAULT_MULTIPLIERS: [(u32, f64); 4] =
    [(PLUS_PRICE, 1.0), (100, 10.0), (200, 20.0), (500, 50.0)];

/// Plan allowances keyed by configured monthly subscription price in USD.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub plans: BTreeMap<u32, Plan>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub multiplier: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_equivalent_usd_per_week: Option<f64>,
}

struct Allowance {
    multiplier: f64,
    api_equivalent_usd_per_week: f64,
}

impl Policy {
    pub(crate) fn is_default(&self) -> bool {
        self.plans.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let valid = |value: f64| value.is_finite() && value > 0.0 && value <= 1_000_000.0;
        if self.plans.iter().any(|(&price, plan)| {
            price == 0
                || !valid(plan.multiplier)
                || (price == PLUS_PRICE && plan.multiplier != 1.0)
                || plan
                    .api_equivalent_usd_per_week
                    .is_some_and(|value| !valid(value))
        }) {
            return Err("invalid weekly capacity plan (Plus must have multiplier 1)".into());
        }
        Ok(())
    }

    fn allowance(&self, price: u32) -> Option<Allowance> {
        let plan = self.plans.get(&price);
        let multiplier = plan.map(|plan| plan.multiplier).or_else(|| {
            DEFAULT_MULTIPLIERS
                .iter()
                .find_map(|&(id, value)| (id == price).then_some(value))
        })?;
        let plus_value = self
            .plans
            .get(&PLUS_PRICE)
            .and_then(|plan| plan.api_equivalent_usd_per_week)
            .unwrap_or(DEFAULT_PLUS_API_VALUE);
        Some(Allowance {
            multiplier,
            api_equivalent_usd_per_week: plan
                .and_then(|plan| plan.api_equivalent_usd_per_week)
                .unwrap_or(multiplier * plus_value),
        })
    }

    pub(crate) fn install(&self, conn: &mut Connection) -> Result<()> {
        self.validate()?;
        let tx = conn.transaction()?;
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS exr_weekly_capacity (price INTEGER PRIMARY KEY, multiplier REAL NOT NULL, api_value REAL NOT NULL); DELETE FROM temp.exr_weekly_capacity;")?;
        let prices: std::collections::BTreeSet<_> = DEFAULT_MULTIPLIERS
            .iter()
            .map(|&(price, _)| price)
            .chain(self.plans.keys().copied())
            .collect();
        for price in prices {
            let allowance = self.allowance(price).expect("configured plan resolves");
            tx.execute(
                "INSERT INTO temp.exr_weekly_capacity VALUES (?1,?2,?3)",
                params![
                    price,
                    allowance.multiplier,
                    allowance.api_equivalent_usd_per_week
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn price(conn: &Connection, account: i64) -> Result<Option<u32>> {
    Ok(conn
        .query_row(
            "SELECT plan_usd FROM account_subscriptions WHERE account_id=?1",
            [account],
            |r| r.get::<_, Option<u32>>(0),
        )
        .optional()?
        .flatten())
}

fn allowance(conn: &Connection, price: u32) -> Result<Option<Allowance>> {
    // Raw connections used by offline diagnostics have no runtime overrides.
    let configured: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master WHERE name='exr_weekly_capacity')",
        [],
        |r| r.get(0),
    )?;
    if configured {
        return Ok(conn
            .query_row(
                "SELECT multiplier,api_value FROM temp.exr_weekly_capacity WHERE price=?1",
                [price],
                |r| {
                    Ok(Allowance {
                        multiplier: r.get(0)?,
                        api_equivalent_usd_per_week: r.get(1)?,
                    })
                },
            )
            .optional()?);
    }
    Ok(Policy::default().allowance(price))
}

pub(crate) fn multiplier(conn: &Connection, account: i64) -> Result<Option<f64>> {
    match price(conn, account)? {
        Some(price) => Ok(allowance(conn, price)?.map(|plan| plan.multiplier)),
        None => Ok(None),
    }
}

pub(crate) fn probe_capacity_usd(conn: &Connection, account: i64) -> Result<f64> {
    if let Some(price) = price(conn, account)? {
        if let Some(plan) = allowance(conn, price)? {
            return Ok(plan.api_equivalent_usd_per_week);
        }
    }
    // Keep the conservative Plus probe budget for accounts of unknown capacity.
    Ok(
        allowance(conn, PLUS_PRICE)?.map_or(DEFAULT_PLUS_API_VALUE, |plan| {
            plan.api_equivalent_usd_per_week
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_derive_api_value_and_can_override_it_without_changing_quota_weight() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        crate::store::init(&conn)?;
        conn.execute("INSERT INTO oauth_accounts(id,account_id,state,encrypted_credentials,expires_at,created_at) VALUES(1,'synthetic','active',X'00',0,0)", [])?;
        conn.execute(
            "INSERT INTO account_subscriptions(account_id,billing_day,plan_usd) VALUES(1,1,200)",
            [],
        )?;
        for (price, expected) in [(20, 1.0), (100, 10.0), (200, 20.0), (500, 50.0)] {
            conn.execute(
                "UPDATE account_subscriptions SET plan_usd=?1 WHERE account_id=1",
                [price],
            )?;
            assert_eq!(multiplier(&conn, 1)?, Some(expected));
            assert_eq!(probe_capacity_usd(&conn, 1)?, 100.0 * expected);
        }
        let mut policy: Policy = serde_json::from_str(
            r#"{"plans":{"20":{"multiplier":1,"api_equivalent_usd_per_week":80},"200":{"multiplier":20,"api_equivalent_usd_per_week":1500}}}"#,
        )?;
        policy.install(&mut conn)?;
        assert_eq!(probe_capacity_usd(&conn, 1)?, 4000.0);
        conn.execute(
            "UPDATE account_subscriptions SET plan_usd=200 WHERE account_id=1",
            [],
        )?;
        assert_eq!(multiplier(&conn, 1)?, Some(20.0));
        assert_eq!(probe_capacity_usd(&conn, 1)?, 1500.0);
        assert_eq!(multiplier(&conn, 2)?, None);
        assert_eq!(probe_capacity_usd(&conn, 2)?, 80.0);
        policy
            .plans
            .get_mut(&200)
            .unwrap()
            .api_equivalent_usd_per_week = Some(0.0);
        assert!(policy.install(&mut conn).is_err());
        assert_eq!(probe_capacity_usd(&conn, 1)?, 1500.0);
        Ok(())
    }
}
