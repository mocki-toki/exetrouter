//! Account checks are optimistic only while a live worker owns the round.
//! An incident survives failed recovery and never constitutes a session denial.
use super::{terminate, terminated, Route, Score, Verdict, MODEL_FALLBACK_DETECTED};
use crate::{server_config::ModelGuard, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

type Digest = [u8; 32];
pub(crate) const LEASE: i64 = 240;

// Store what the detector returned, independently of whether that result was
// still eligible to change state (and of any retained quarantine on failure).
fn complete(conn: &Connection, id: i64, score: &Score, applied: bool, now: i64) -> Result<bool> {
    let verdict = match score.verdict {
        Verdict::Verified => "verified",
        Verdict::Downgrade => "downgrade",
        Verdict::Unknown => "unknown",
    };
    Ok(conn.execute("UPDATE model_guard_checks SET finished_at=?2,predicted_model=?3,confidence=?4,verdict=?5,applied=?6
        WHERE id=?1 AND finished_at IS NULL",params![id,now,score.prediction,score.confidence,verdict,applied])?==1)
}

#[derive(Debug, PartialEq)]
pub(crate) enum Admission {
    Allow(i64),
    Blocked,
    Monitor(i64),
    Recover(i64),
    Investigate(i64),
}

fn current(conn: &Connection, id: i64, generation: i64) -> Result<bool> {
    if id < 0 {
        crate::platform::routes::valid(conn, id, generation)
    } else {
        crate::health::valid(conn, id, generation)
    }
}

// Price completed probes from the existing usage ledger. Reserve a triple for
// every outstanding round, even across a restart. Missing counters never cost zero.
fn affordable(conn: &Connection, parent: i64, policy: &ModelGuard, now: i64) -> Result<bool> {
    let (plan, start): (f64, i64) = conn.query_row(
        "SELECT
        coalesce((SELECT plan_usd FROM account_subscriptions WHERE account_id=?1),20),
        coalesce((SELECT max(reset_at)-604800 FROM oauth_quota_windows WHERE account_id=?1
          AND window_minutes=10080 AND reset_at>?2 AND reset_at<=?2+604800),?2-604800)",
        params![parent, now],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let capacity = policy.weekly_capacity_usd.unwrap_or(plan * 5.0);
    let budget = capacity * policy.weekly_budget_percent / 100.0;
    let reserved:i64=conn.query_row("SELECT (SELECT count(*) FROM model_guard_observations WHERE account_id=?1 AND checking_until>?2)
        +(SELECT count(*) FROM model_guard_sessions s JOIN model_guard_observations o USING(profile,resource_id)
        WHERE o.account_id=?1 AND s.verdict='pending' AND s.expires_at>?2)",params![parent,now],|r|r.get(0))?;
    // Each synthetic prompt is short. Never apply the long-context rate to the
    // sum of an entire week's prompts. Prefer finalized Platform ledger prices.
    let spent: f64 = conn.query_row(
        "SELECT total(coalesce(c.usd_nanos,
        coalesce(e.input_tokens,200)*p.short_input + coalesce(e.output_tokens,1000)*p.short_output,
        40000000))/1000000000.0 FROM usage_events e
        LEFT JOIN temp.exr_model_rates p ON p.model=e.model
        LEFT JOIN platform_request_costs c ON c.usage_id=e.id
        WHERE e.api_surface='model_guard' AND e.account_id=?1 AND e.at_utc>=?2",
        params![parent, start],
        |r| r.get(0),
    )?;
    Ok(spent + (reserved + 1) as f64 * 0.12 <= budget)
}

#[derive(Default)]
pub(crate) struct Exclusions {
    pub avoid: Vec<i64>,
    pub due: Vec<i64>,
}

pub(crate) fn exclusions(
    conn: &Connection,
    profile: Digest,
    digest: Digest,
    now: i64,
) -> Result<Exclusions> {
    let mut stmt=conn.prepare("SELECT o.resource_id,o.generation,o.expires_at,o.checking_until,s.digest IS NOT NULL
        FROM model_guard_observations o LEFT JOIN model_guard_sessions s ON s.profile=o.profile AND s.resource_id=o.resource_id
        AND s.observation_order=o.incident AND s.digest=?2
        WHERE o.profile=?1 AND o.incident IS NOT NULL")?;
    let mut rows = stmt.query(params![profile, digest])?;
    let mut result = Exclusions::default();
    while let Some(r) = rows.next()? {
        let id = r.get(0)?;
        if !current(conn, id, r.get(1)?)? {
            continue;
        }
        if !r.get::<_, bool>(4)? {
            result.avoid.push(id);
        }
        if r.get::<_, i64>(2)? <= now && r.get::<_, i64>(3)? <= now {
            result.due.push(id);
        }
    }
    Ok(result)
}

pub(crate) fn admit(
    conn: &mut Connection,
    route: &Route,
    profile: Digest,
    digest: Option<Digest>,
    policy: &ModelGuard,
    now: i64,
) -> Result<Admission> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (id, generation) = (route.resource, route.generation);
    if !current(&tx, id, generation)? {
        return Ok(Admission::Blocked);
    }
    if let Some(d) = digest {
        if terminated(&tx, d)? {
            return Ok(Admission::Blocked);
        }
    }
    let old=tx.query_row("SELECT request_order,incident,verdict,expires_at,checking_until FROM model_guard_observations
        WHERE profile=?1 AND resource_id=?2 AND generation=?3",params![profile,id,generation],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?))).optional()?;
    let incident = old.as_ref().and_then(|v| v.1);
    if let Some((order, _, verdict, expiry, checking)) = old {
        if let (Some(incident), Some(d)) = (incident, digest) {
            let session=tx.query_row("SELECT verdict,expires_at FROM model_guard_sessions WHERE profile=?1 AND resource_id=?2 AND digest=?3 AND observation_order=?4",params![profile,id,d,incident],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?;
            if let Some((status, until)) = session {
                if until <= now {
                    return Ok(Admission::Investigate(incident));
                }
                if status == "verified" {
                    return Ok(Admission::Allow(order));
                }
                return Ok(Admission::Blocked);
            }
        }
        if checking > now || expiry > now {
            return Ok(
                if verdict == "verified" && incident.is_none() && checking == 0 {
                    Admission::Allow(order)
                } else {
                    Admission::Blocked
                },
            );
        }
    }
    if digest.is_none() && incident.is_none() {
        return Ok(Admission::Blocked);
    }
    let parent = if id < 0 {
        crate::platform::routes::parent(&tx, id)?
    } else {
        id
    };
    if !affordable(&tx, parent, policy, now)? {
        return Ok(Admission::Blocked);
    }
    tx.execute("DELETE FROM model_guard_observations WHERE incident IS NULL AND expires_at<?1 AND checking_until<=?2",params![now-600,now])?;
    if incident.is_none() {
        tx.execute(
            "DELETE FROM model_guard_observations WHERE profile=?1 AND resource_id=?2",
            params![profile, id],
        )?;
        if tx.query_row("SELECT count(*) FROM model_guard_observations", [], |r| {
            r.get::<_, usize>(0)
        })? >= 4096
        {
            return Ok(Admission::Blocked);
        }
    }
    let order = crate::health::next(&tx)?;
    tx.execute("INSERT INTO model_guard_checks(id,account_id,resource_id,generation,model,profile,parent_check_id,trigger,started_at)
        VALUES(?1,?2,?3,?4,?5,?6,?7,CASE WHEN ?7 IS NOT NULL THEN 'recovery'
        WHEN EXISTS(SELECT 1 FROM model_guard_checks WHERE resource_id=?3 AND generation=?4 AND profile=?6)
        THEN 'periodic' ELSE 'initial' END,?8)",params![order,parent,id,generation,route.model,profile,incident,now])?;
    tx.execute("INSERT INTO model_guard_observations(account_id,resource_id,generation,model,profile,verdict,observed_at,expires_at,checking_until,request_order)
        VALUES(?1,?2,?3,?4,?5,'unknown',?6,?6,?7,?8)
        ON CONFLICT(profile,resource_id) DO UPDATE SET checking_until=excluded.checking_until,request_order=excluded.request_order",
        params![parent,id,generation,route.model,profile,now,now+LEASE,order])?;
    tx.commit()?;
    Ok(if incident.is_some() {
        Admission::Recover(order)
    } else {
        Admission::Monitor(order)
    })
}

pub(crate) fn finish(
    conn: &mut Connection,
    route: &Route,
    order: i64,
    score: impl Into<Score>,
    members: &[Digest],
    policy: &ModelGuard,
    now: i64,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let score = score.into();
    let verdict = score.verdict;
    let old=tx.query_row("SELECT profile,incident FROM model_guard_observations WHERE request_order=?1 AND resource_id=?2 AND generation=?3 AND checking_until>?4",
        params![order,route.resource,route.generation,now],|r|Ok((r.get::<_,Digest>(0)?,r.get::<_,Option<i64>>(1)?))).optional()?;
    let valid = old.is_some() && current(&tx, route.resource, route.generation)?;
    if !complete(&tx, order, &score, valid, now)? || !valid {
        tx.commit()?;
        return Ok(false);
    }
    let (profile, previous) = old.expect("validated observation");
    let (name, ttl, incident) = match verdict {
        Verdict::Verified => ("verified", policy.verification_interval_seconds, None),
        Verdict::Downgrade => (
            "downgrade",
            policy.quarantine_seconds,
            previous.or(Some(order)),
        ),
        Verdict::Unknown if previous.is_some() => {
            ("downgrade", policy.quarantine_seconds, previous)
        }
        Verdict::Unknown => ("unknown", 30, None),
    };
    tx.execute("UPDATE model_guard_observations SET verdict=?1,observed_at=?2,expires_at=?2+?3,incident=?4,checking_until=0 WHERE request_order=?5",params![name,now,ttl,incident,order])?;
    if incident.is_none() {
        tx.execute(
            "DELETE FROM model_guard_sessions WHERE profile=?1 AND resource_id=?2",
            params![profile, route.resource],
        )?;
    } else if previous.is_none() {
        for d in members {
            tx.execute("INSERT INTO model_guard_sessions(digest,profile,resource_id,observation_order,verdict,observed_at,expires_at) VALUES(?1,?2,?3,?4,'pending',?5,?5)",params![d,profile,route.resource,order,now])?;
        }
    }
    tx.commit()?;
    Ok(incident == Some(order))
}

pub(crate) fn claim(
    conn: &mut Connection,
    incident: i64,
    d: Digest,
    policy: &ModelGuard,
    now: i64,
) -> Result<Option<i64>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let info=tx.query_row("SELECT account_id,resource_id,generation FROM model_guard_observations WHERE incident=?1",[incident],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((parent, id, generation)) = info else {
        return Ok(None);
    };
    if !current(&tx, id, generation)?
        || terminated(&tx, d)?
        || !affordable(&tx, parent, policy, now)?
    {
        return Ok(None);
    }
    let ticket = crate::health::next(&tx)?;
    if tx.execute("UPDATE model_guard_sessions SET request_order=?1,verdict='pending',expires_at=?2 WHERE observation_order=?3 AND digest=?4 AND expires_at<=?5",params![ticket,now+LEASE,incident,d,now])?!=1{return Ok(None);}
    if tx.execute("INSERT INTO model_guard_checks(id,account_id,resource_id,generation,model,profile,session_digest,parent_check_id,trigger,started_at)
        SELECT ?1,account_id,resource_id,generation,model,profile,?2,id,'investigation',?3
        FROM model_guard_checks WHERE id=?4 AND applied=1 AND verdict='downgrade'",params![ticket,d,now,incident])?!=1 {return Ok(None);}
    tx.commit()?;
    Ok(Some(ticket))
}

pub(crate) fn resolve(
    conn: &mut Connection,
    ticket: i64,
    d: Digest,
    score: impl Into<Score>,
    policy: &ModelGuard,
    now: i64,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let info=tx.query_row("SELECT o.resource_id,o.generation FROM model_guard_sessions s JOIN model_guard_observations o USING(profile,resource_id)
        WHERE s.digest=?1 AND s.request_order=?2 AND s.observation_order=o.incident AND s.expires_at>?3",params![d,ticket,now],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let score = score.into();
    let verdict = score.verdict;
    let valid = match info {
        Some((id, generation)) => current(&tx, id, generation)? && !terminated(&tx, d)?,
        None => false,
    };
    if !complete(&tx, ticket, &score, valid, now)? || !valid {
        tx.commit()?;
        return Ok(false);
    }
    if verdict == Verdict::Downgrade {
        terminate(&tx, d, MODEL_FALLBACK_DETECTED)?;
        tx.execute("DELETE FROM model_guard_sessions WHERE digest=?1", [d])?;
    } else {
        let (status, ttl) = if verdict == Verdict::Verified {
            ("verified", policy.verification_interval_seconds)
        } else {
            ("unknown", 30)
        };
        tx.execute("UPDATE model_guard_sessions SET verdict=?1,observed_at=?2,expires_at=?2+?3,request_order=NULL WHERE request_order=?4",params![status,now,ttl,ticket])?;
    }
    tx.commit()?;
    Ok(verdict == Verdict::Downgrade)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Admission::*;
    const PROFILE: Digest = [1; 32];
    const CHAT: Digest = [2; 32];
    fn fixture() -> (Connection, Route, ModelGuard) {
        let db = Connection::open_in_memory().unwrap();
        crate::init(&db).unwrap();
        db.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('fixture','active',X'00',99999,0)",[]).unwrap();
        (
            db,
            Route {
                model: "target".into(),
                resource: 1,
                generation: 0,
                tier: None,
                effort: None,
                lite: false,
            },
            ModelGuard::default(),
        )
    }
    #[test]
    fn only_a_current_session_result_can_terminate() {
        let (mut db, r, p) = fixture();
        let Monitor(order) = admit(&mut db, &r, PROFILE, Some(CHAT), &p, 100).unwrap() else {
            panic!()
        };
        assert!(finish(&mut db, &r, order, Verdict::Downgrade, &[CHAT], &p, 101).unwrap());
        assert!(!terminated(&db, CHAT).unwrap());
        assert_eq!(exclusions(&db, PROFILE, [3; 32], 102).unwrap().avoid, [1]);
        assert!(exclusions(&db, [4; 32], CHAT, 102)
            .unwrap()
            .avoid
            .is_empty());
        let first = claim(&mut db, order, CHAT, &p, 102).unwrap().unwrap();
        assert_eq!(
            admit(&mut db, &r, PROFILE, Some(CHAT), &p, 103).unwrap(),
            Blocked
        );
        assert!(claim(&mut db, order, CHAT, &p, 103).unwrap().is_none());
        assert!(!resolve(&mut db, first, CHAT, Verdict::Unknown, &p, 104).unwrap());
        assert_eq!(
            admit(&mut db, &r, PROFILE, Some(CHAT), &p, 133).unwrap(),
            Blocked
        );
        assert_eq!(
            admit(&mut db, &r, PROFILE, Some(CHAT), &p, 134).unwrap(),
            Investigate(order)
        );
        let next = claim(&mut db, order, CHAT, &p, 134).unwrap().unwrap();
        assert!(!resolve(&mut db, first, CHAT, Verdict::Downgrade, &p, 135).unwrap());
        db.execute("UPDATE oauth_accounts SET generation=1", [])
            .unwrap();
        assert!(!resolve(&mut db, next, CHAT, Verdict::Downgrade, &p, 136).unwrap());
        assert!(db
            .query_row(
                "SELECT verdict='unknown' AND applied=1 FROM model_guard_checks WHERE id=?1",
                [first],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(db
            .query_row(
                "SELECT verdict='downgrade' AND applied=0 FROM model_guard_checks WHERE id=?1",
                [next],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
        assert!(!terminated(&db, CHAT).unwrap());
        assert!(exclusions(&db, PROFILE, [3; 32], 136)
            .unwrap()
            .avoid
            .is_empty());
    }
    #[test]
    fn quarantine_requires_positive_recovery_and_fences_old_investigations() {
        let (mut db, r, p) = fixture();
        let Monitor(order) = admit(&mut db, &r, PROFILE, Some(CHAT), &p, 100).unwrap() else {
            panic!()
        };
        finish(&mut db, &r, order, Verdict::Downgrade, &[CHAT], &p, 101).unwrap();
        assert_eq!(
            admit(&mut db, &r, PROFILE, None, &p, 1000).unwrap(),
            Blocked
        );
        let Recover(retry) = admit(&mut db, &r, PROFILE, None, &p, 1001).unwrap() else {
            panic!()
        };
        finish(&mut db, &r, retry, Verdict::Unknown, &[], &p, 1002).unwrap();
        let excluded = exclusions(&db, PROFILE, [3; 32], 1902).unwrap();
        assert_eq!(excluded.avoid, [1]);
        assert_eq!(excluded.due, [1]);
        let ticket = claim(&mut db, order, CHAT, &p, 1902).unwrap().unwrap();
        let Recover(retry) = admit(&mut db, &r, PROFILE, None, &p, 1902).unwrap() else {
            panic!()
        };
        finish(&mut db, &r, retry, Verdict::Verified, &[], &p, 1903).unwrap();
        assert!(!resolve(&mut db, ticket, CHAT, Verdict::Downgrade, &p, 1904).unwrap());
        assert_eq!(
            admit(&mut db, &r, PROFILE, Some(CHAT), &p, 1904).unwrap(),
            Allow(retry)
        );
    }
    #[test]
    fn only_time_not_usage_count_expires_verified_checks() {
        let (mut db, r, p) = fixture();
        let Monitor(order) = admit(&mut db, &r, PROFILE, Some(CHAT), &p, 100).unwrap() else {
            panic!()
        };
        finish(&mut db, &r, order, Verdict::Verified, &[], &p, 101).unwrap();
        for _ in 0..50 {
            assert_eq!(
                admit(&mut db, &r, PROFILE, Some(CHAT), &p, 3700).unwrap(),
                Allow(order)
            );
        }
        let Monitor(next) = admit(&mut db, &r, PROFILE, Some(CHAT), &p, 3701).unwrap() else {
            panic!()
        };
        finish(&mut db, &r, next, Verdict::Verified, &[], &p, 3702).unwrap();
        assert_eq!(
            admit(&mut db, &r, PROFILE, Some(CHAT), &p, 3703).unwrap(),
            Allow(next)
        );
    }
    #[test]
    fn budget_reserves_concurrent_rounds_and_releases_abandoned_leases() {
        let (mut db, r, mut p) = fixture();
        p.weekly_capacity_usd = Some(6.5);
        let Monitor(old) = admit(&mut db, &r, PROFILE, Some(CHAT), &p, 100).unwrap() else {
            panic!()
        };
        assert_eq!(
            admit(&mut db, &r, [3; 32], Some(CHAT), &p, 101).unwrap(),
            Blocked
        );
        assert!(matches!(
            admit(&mut db, &r, [3; 32], Some(CHAT), &p, 100 + LEASE).unwrap(),
            Monitor(_)
        ));
        assert!(!finish(
            &mut db,
            &r,
            old,
            Verdict::Downgrade,
            &[CHAT],
            &p,
            101 + LEASE
        )
        .unwrap());
    }
}
