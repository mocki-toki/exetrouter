use crate::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Weekly capacity in Plus-equivalent units, independent of billing prices.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub plan_multipliers: BTreeMap<u32, f64>,
    pub account_multipliers: BTreeMap<i64, f64>,
}

// Work/Codex allowances announced Sep 29 and revised Oct 29, 2026.
const DEFAULT_MULTIPLIERS: [(u32, f64); 4] = [(20, 1.0), (100, 10.0), (200, 20.0), (500, 50.0)];

impl Policy {
    pub(crate) fn is_default(&self) -> bool {
        self.plan_multipliers.is_empty() && self.account_multipliers.is_empty()
    }
    pub(crate) fn validate(&self) -> Result<()> {
        if self.plan_multipliers.contains_key(&0)
            || self.account_multipliers.keys().any(|id| *id <= 0)
            || self
                .plan_multipliers
                .values()
                .chain(self.account_multipliers.values())
                .any(|value| {
                    !value.is_finite() || !(0.0..=1_000_000.0).contains(value) || *value == 0.0
                })
        {
            return Err("invalid weekly capacity multiplier".into());
        }
        Ok(())
    }

    pub(crate) fn install(&self, conn: &mut Connection) -> Result<()> {
        self.validate()?;
        let tx = conn.transaction()?;
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS exr_weekly_capacity (kind TEXT, id INTEGER, multiplier REAL NOT NULL, PRIMARY KEY(kind,id)); DELETE FROM temp.exr_weekly_capacity;")?;
        let plans: BTreeMap<_, _> = DEFAULT_MULTIPLIERS
            .into_iter()
            .chain(
                self.plan_multipliers
                    .iter()
                    .map(|(&id, &weight)| (id, weight)),
            )
            .collect();
        for (price, weight) in plans {
            tx.execute(
                "INSERT INTO temp.exr_weekly_capacity VALUES ('plan',?1,?2)",
                params![price, weight],
            )?;
        }
        for (id, weight) in &self.account_multipliers {
            tx.execute(
                "INSERT INTO temp.exr_weekly_capacity VALUES ('account',?1,?2)",
                params![id, weight],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn multiplier(conn: &Connection, account: i64) -> Result<Option<f64>> {
    let plan = conn
        .query_row(
            "SELECT plan_usd FROM account_subscriptions WHERE account_id=?1",
            [account],
            |r| r.get::<_, Option<u32>>(0),
        )
        .optional()?
        .flatten();
    // Raw connections used by offline diagnostics have no runtime overrides.
    let configured: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master WHERE name='exr_weekly_capacity')",
        [],
        |r| r.get(0),
    )?;
    if configured {
        return Ok(conn.query_row("SELECT multiplier FROM temp.exr_weekly_capacity WHERE (kind='account' AND id=?1) OR (kind='plan' AND id=?2) ORDER BY kind LIMIT 1", params![account, plan], |r| r.get(0)).optional()?);
    }
    Ok(DEFAULT_MULTIPLIERS
        .iter()
        .find_map(|&(price, weight)| (Some(price) == plan).then_some(weight)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_override_precedes_plan_and_unknown_stays_unknown() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        crate::store::init(&conn)?;
        conn.execute("INSERT INTO oauth_accounts(id,account_id,state,encrypted_credentials,expires_at,created_at) VALUES(1,'synthetic','active',X'00',0,0)", [])?;
        conn.execute("INSERT INTO account_subscriptions(account_id,billing_day,plan_usd) VALUES(1,1,200)", [])?;
        assert_eq!(multiplier(&conn, 1)?, Some(20.0));
        for (price, expected) in [(20, 1.0), (100, 10.0), (500, 50.0)] {
            conn.execute("UPDATE account_subscriptions SET plan_usd=?1 WHERE account_id=1", [price])?;
            assert_eq!(multiplier(&conn, 1)?, Some(expected));
        }
        conn.execute("UPDATE account_subscriptions SET plan_usd=200 WHERE account_id=1", [])?;
        assert_eq!(multiplier(&conn, 2)?, None);

        let mut policy = Policy {
            plan_multipliers: [(200, 15.0)].into(),
            account_multipliers: [(1, 25.0), (2, 8.0)].into(),
        };
        policy.install(&mut conn)?;
        assert_eq!(multiplier(&conn, 1)?, Some(25.0));
        assert_eq!(multiplier(&conn, 2)?, Some(8.0));
        policy.account_multipliers.clear();
        policy.install(&mut conn)?;
        assert_eq!(multiplier(&conn, 1)?, Some(15.0));
        assert_eq!(multiplier(&conn, 2)?, None);
        policy.plan_multipliers.insert(200, 0.0);
        assert!(policy.install(&mut conn).is_err());
        assert_eq!(multiplier(&conn, 1)?, Some(15.0));
        Ok(())
    }
}
