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
fn spending(
    conn: &Connection,
    capacity: &crate::weekly_capacity::Table,
    parent: i64,
    policy: &ModelGuard,
    now: i64,
) -> Result<(f64, f64)> {
    let start: i64 = conn.query_row(
        "SELECT
        coalesce((SELECT max(reset_at)-604800 FROM oauth_quota_windows WHERE account_id=?1
          AND window_minutes=10080 AND reset_at>?2 AND reset_at<=?2+604800),?2-604800)",
        params![parent, now],
        |r| r.get(0),
    )?;
    let capacity_usd = match policy.weekly_capacity_usd {
        Some(legacy_usd) => legacy_usd,
        None => capacity.probe_capacity_usd(conn, parent)?,
    };
    // Each synthetic prompt is short. Never apply the long-context rate to the
    // sum of an entire week's prompts. Prefer finalized Platform ledger prices.
    let spent_usd: f64 = conn.query_row(
        "SELECT total(coalesce(c.usd_nanos,
        coalesce(e.input_tokens,200)*p.short_input + coalesce(e.output_tokens,1000)*p.short_output,
        40000000))/1000000000.0 FROM usage_events e
        LEFT JOIN temp.exr_model_rates p ON p.model=e.model
        LEFT JOIN platform_request_costs c ON c.usage_id=e.id
        WHERE e.api_surface='model_guard' AND e.account_id=?1 AND e.at_utc>=?2",
        params![parent, start],
        |r| r.get(0),
    )?;
    Ok((spent_usd, capacity_usd))
}
fn affordable(
    conn: &Connection,
    capacity: &crate::weekly_capacity::Table,
    parent: i64,
    policy: &ModelGuard,
    now: i64,
) -> Result<bool> {
    let (spent, capacity) = spending(conn, capacity, parent, policy, now)?;
    let budget = capacity * policy.weekly_budget_percent / 100.0;
    let reserved:i64=conn.query_row("SELECT (SELECT count(*) FROM model_guard_observations WHERE account_id=?1 AND checking_until>?2)
        +(SELECT count(*) FROM model_guard_sessions s JOIN model_guard_observations o USING(incident_id)
        WHERE o.account_id=?1 AND s.verdict='pending' AND s.expires_at>?2)",params![parent,now],|r|r.get(0))?;
    let reservation = (reserved + 1) as f64 * 0.12;
    Ok(spent + reservation <= budget)
}

#[cfg(test)]
#[test]
fn probe_capacity_uses_shared_multiplier_unless_fixed_budget_is_configured() -> Result<()> {
    let conn = Connection::open_in_memory()?;
    crate::store::init(&conn)?;
    conn.execute("INSERT INTO oauth_accounts(id,account_id,state,encrypted_credentials,expires_at,created_at) VALUES(1,'synthetic','active',X'00',0,0)", [])?;
    conn.execute(
        "INSERT INTO account_subscriptions(account_id,billing_day,plan_usd) VALUES(1,1,200)",
        [],
    )?;
    let capacity = crate::weekly_capacity::Policy {
        plans: [(
            200,
            crate::weekly_capacity::Plan {
                multiplier: 20.0,
                api_equivalent_usd_per_week: Some(1500.0),
            },
        )]
        .into(),
    };
    let capacity = capacity.resolve()?;
    let mut policy = ModelGuard::default();
    assert_eq!(spending(&conn, &capacity, 1, &policy, 1)?.1, 1500.0);
    assert_eq!(spending(&conn, &capacity, 2, &policy, 1)?.1, 100.0);
    policy.weekly_capacity_usd = Some(125.0);
    assert_eq!(spending(&conn, &capacity, 1, &policy, 1)?.1, 125.0);
    Ok(())
}

// Only current observations are displayed. An incident outlives its cooldown:
// while recovering, keep the original detector evidence and investigation counts.
pub(crate) fn annotate(
    conn: &Connection,
    capacity: &crate::weekly_capacity::Table,
    policy: &ModelGuard,
    accounts: &mut [crate::doctor::AccountQuota],
    now: i64,
) -> Result<()> {
    use crate::doctor::{GuardModel, GuardReport};
    if policy.models.is_empty() {
        return Ok(());
    }
    let mut stmt=conn.prepare("SELECT o.account_id,o.resource_id,o.generation,o.model,o.incident_id,o.checking_until,o.expires_at,
        c.predicted_model,c.confidence,c.started_at,c.finished_at,c.verdict
        FROM model_guard_observations o JOIN model_guard_checks c ON c.id=coalesce(o.incident_id,o.check_id)
        WHERE o.incident_id IS NOT NULL OR o.checking_until>?1 OR o.expires_at>?1 ORDER BY o.model,o.resource_id")?;
    let mut counts=conn.prepare("WITH latest AS (
        SELECT session_digest,max(id) id FROM model_guard_checks WHERE parent_check_id=?1 AND trigger='investigation' AND applied=1 GROUP BY session_digest)
        SELECT count(*),count(*) FILTER(WHERE verdict='verified'),count(*) FILTER(WHERE verdict='downgrade'),count(*) FILTER(WHERE verdict='unknown')
        FROM latest JOIN model_guard_checks USING(id)")?;
    let mut rows = stmt.query([now])?;
    while let Some(row) = rows.next()? {
        let parent: i64 = row.get(0)?;
        let resource: i64 = row.get(1)?;
        let model: String = row.get(3)?;
        if !policy.models.contains_key(&model) || !current(conn, resource, row.get(2)?)? {
            continue;
        }
        let Some(account) = accounts.iter_mut().find(|a| a.id == parent) else {
            continue;
        };
        let incident: Option<i64> = row.get(4)?;
        let checking = row.get::<_, i64>(5)? > now
            && (incident.is_some() || row.get::<_, Option<i64>>(10)?.is_none());
        let status = match (incident.is_some(), checking) {
            (true, true) => "recovering",
            (true, false) => "downgraded",
            (false, true) => "checking",
            _ if row.get::<_, Option<String>>(11)?.as_deref() == Some("verified") => "verified",
            _ => "inconclusive",
        };
        let (investigated, verified, terminated, inconclusive) = if let Some(id) = incident {
            counts.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        } else {
            (0, 0, 0, 0)
        };
        if account.model_guard.is_none() {
            let (spent, capacity) = spending(conn, capacity, parent, policy, now)?;
            account.model_guard = Some(GuardReport {
                models: vec![],
                spent_percent: 100.0 * spent / capacity,
                budget_percent: policy.weekly_budget_percent,
            });
        }
        let guard = account
            .model_guard
            .as_mut()
            .expect("initialized guard summary");
        guard.models.push(GuardModel {
            model,
            platform: resource < 0,
            status: status.into(),
            predicted_model: row.get(7)?,
            confidence: row.get(8)?,
            observed_at: row.get::<_, Option<i64>>(10)?.unwrap_or(row.get(9)?),
            expires_at: if checking { row.get(5)? } else { row.get(6)? },
            investigated,
            verified,
            terminated,
            inconclusive,
        });
    }
    for account in accounts {
        if let Some(report) = &mut account.model_guard {
            report.models.sort_by_key(|m| match m.status.as_str() {
                "downgraded" => 0,
                "recovering" => 1,
                "inconclusive" => 2,
                "checking" => 3,
                _ => 4,
            });
        }
    }
    Ok(())
}

#[derive(Default)]
pub(crate) struct Exclusions {
    pub avoid: Vec<i64>,
    pub due: Vec<i64>,
}

pub(crate) fn exclusions(
    conn: &Connection,
    model: &str,
    digest: Digest,
    now: i64,
) -> Result<Exclusions> {
    let mut stmt=conn.prepare("SELECT o.resource_id,o.generation,o.expires_at,o.checking_until,s.digest IS NOT NULL
        FROM model_guard_observations o LEFT JOIN model_guard_sessions s ON s.incident_id=o.incident_id AND s.digest=?2
        WHERE o.model=?1 AND o.incident_id IS NOT NULL")?;
    let mut rows = stmt.query(params![model, digest])?;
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

#[derive(Clone, Copy)]
pub(crate) enum Demand {
    Guarded(Digest),
    Recovery,
    Unguarded,
}

impl Demand {
    pub(crate) fn session(self) -> Option<Digest> {
        match self {
            Self::Guarded(d) => Some(d),
            _ => None,
        }
    }
}

pub(crate) fn admit(
    conn: &mut Connection,
    capacity: &crate::weekly_capacity::Table,
    route: &Route,
    demand: Demand,
    policy: &ModelGuard,
    now: i64,
) -> Result<Admission> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (id, generation) = (route.resource, route.generation);
    if !current(&tx, id, generation)? {
        return Ok(Admission::Blocked);
    }
    if matches!(demand, Demand::Unguarded) && !policy.monitor_unguarded {
        return Ok(Admission::Blocked);
    }
    let digest = demand.session();
    if let Some(d) = digest {
        if terminated(&tx, d)? {
            return Ok(Admission::Blocked);
        }
    }
    let old=tx.query_row("SELECT check_id,incident_id,verdict,expires_at,checking_until FROM model_guard_observations
        WHERE model=?1 AND resource_id=?2 AND generation=?3",params![route.model,id,generation],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?))).optional()?;
    let incident = old.as_ref().and_then(|v| v.1);
    if let Some((order, _, verdict, expiry, checking)) = old {
        if let (Some(incident), Some(d)) = (incident, digest) {
            let session=tx.query_row("SELECT verdict,expires_at FROM model_guard_sessions WHERE incident_id=?1 AND digest=?2",params![incident,d],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).optional()?;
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
    if matches!(demand, Demand::Recovery) && incident.is_none() {
        return Ok(Admission::Blocked);
    }
    let parent = if id < 0 {
        crate::platform::routes::parent(&tx, id)?
    } else {
        id
    };
    if !affordable(&tx, capacity, parent, policy, now)? {
        return Ok(Admission::Blocked);
    }
    tx.execute("DELETE FROM model_guard_observations WHERE incident_id IS NULL AND expires_at<?1 AND checking_until<=?2",params![now-600,now])?;
    if incident.is_none() {
        tx.execute(
            "DELETE FROM model_guard_observations WHERE model=?1 AND resource_id=?2",
            params![route.model, id],
        )?;
        if tx.query_row("SELECT count(*) FROM model_guard_observations", [], |r| {
            r.get::<_, usize>(0)
        })? >= 4096
        {
            return Ok(Admission::Blocked);
        }
    }
    let order = crate::health::next(&tx)?;
    tx.execute("INSERT INTO model_guard_checks(id,account_id,resource_id,generation,model,parent_check_id,trigger,started_at)
        VALUES(?1,?2,?3,?4,?5,?6,CASE WHEN ?6 IS NOT NULL THEN 'recovery'
        WHEN EXISTS(SELECT 1 FROM model_guard_checks WHERE resource_id=?3 AND generation=?4 AND model=?5)
        THEN 'periodic' ELSE 'initial' END,?7)",params![order,parent,id,generation,route.model,incident,now])?;
    tx.execute("INSERT INTO model_guard_observations(account_id,resource_id,generation,model,verdict,expires_at,checking_until,check_id)
        VALUES(?1,?2,?3,?4,'unknown',?5,?6,?7)
        ON CONFLICT(model,resource_id) DO UPDATE SET checking_until=excluded.checking_until,check_id=excluded.check_id",
        params![parent,id,generation,route.model,now,now+LEASE,order])?;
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
    let old=tx.query_row("SELECT incident_id FROM model_guard_observations WHERE check_id=?1 AND resource_id=?2 AND generation=?3 AND checking_until>?4 AND model=?5",
        params![order,route.resource,route.generation,now,route.model],|r|r.get::<_,Option<i64>>(0)).optional()?;
    let valid = old.is_some() && current(&tx, route.resource, route.generation)?;
    if !complete(&tx, order, &score, valid, now)? || !valid {
        tx.commit()?;
        return Ok(false);
    }
    let previous = old.flatten();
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
    // Remove incident membership before releasing its referenced key.
    if let (Some(id), None) = (previous, incident) {
        tx.execute(
            "DELETE FROM model_guard_sessions WHERE incident_id=?1",
            [id],
        )?;
    }
    tx.execute("UPDATE model_guard_observations SET verdict=?1,expires_at=?2,incident_id=?3,checking_until=0 WHERE check_id=?4",params![name,now+i64::from(ttl),incident,order])?;
    if incident == Some(order) {
        for d in members {
            tx.execute("INSERT INTO model_guard_sessions(incident_id,digest,verdict,expires_at) VALUES(?1,?2,'pending',?3)",params![order,d,now])?;
        }
    }
    tx.commit()?;
    Ok(incident == Some(order))
}

pub(crate) fn claim(
    conn: &mut Connection,
    capacity: &crate::weekly_capacity::Table,
    incident: i64,
    d: Digest,
    policy: &ModelGuard,
    now: i64,
) -> Result<Option<i64>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let info=tx.query_row("SELECT account_id,resource_id,generation FROM model_guard_observations WHERE incident_id=?1",[incident],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((parent, id, generation)) = info else {
        return Ok(None);
    };
    if !current(&tx, id, generation)?
        || terminated(&tx, d)?
        || !affordable(&tx, capacity, parent, policy, now)?
    {
        return Ok(None);
    }
    let ticket = crate::health::next(&tx)?;
    if tx.execute("INSERT INTO model_guard_checks(id,account_id,resource_id,generation,model,session_digest,parent_check_id,trigger,started_at)
        SELECT ?1,account_id,resource_id,generation,model,?2,id,'investigation',?3
        FROM model_guard_checks WHERE id=?4 AND applied=1 AND verdict='downgrade'",params![ticket,d,now,incident])?!=1 {return Ok(None);}
    if tx.execute("UPDATE model_guard_sessions SET check_id=?1,verdict='pending',expires_at=?2 WHERE incident_id=?3 AND digest=?4 AND expires_at<=?5",params![ticket,now+LEASE,incident,d,now])?!=1{return Ok(None);}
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
    let info=tx.query_row("SELECT o.resource_id,o.generation FROM model_guard_sessions s JOIN model_guard_observations o USING(incident_id)
        WHERE s.digest=?1 AND s.check_id=?2 AND s.expires_at>?3",params![d,ticket,now],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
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
        tx.execute("UPDATE model_guard_sessions SET verdict=?1,expires_at=?2,check_id=NULL WHERE check_id=?3",params![status,now+i64::from(ttl),ticket])?;
    }
    tx.commit()?;
    Ok(verdict == Verdict::Downgrade)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Admission::*;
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
            },
            ModelGuard::default(),
        )
    }
    #[test]
    fn model_guard_report_keeps_incident_evidence_until_positive_recovery() {
        let (mut db, r, mut p) = fixture();
        p.models.insert(
            r.model.clone(),
            crate::server_config::ModelRule {
                downgrades: vec!["other".into()],
            },
        );
        let snapshot = |db: &Connection, now| {
            let mut rows = crate::doctor::snapshot(
                db,
                &Default::default(),
                true,
                crate::server::local_limits(1),
                now,
            )
            .unwrap()
            .quota_accounts;
            annotate(db, &Default::default(), &p, &mut rows, now).unwrap();
            serde_json::to_value(rows.remove(0).model_guard).unwrap()
        };
        let Monitor(order) = admit(
            &mut db,
            &Default::default(),
            &r,
            Demand::Guarded(CHAT),
            &p,
            100,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(snapshot(&db, 100)["models"][0]["status"], "checking");
        finish(
            &mut db,
            &r,
            order,
            Score {
                verdict: Verdict::Downgrade,
                prediction: Some("other".into()),
                confidence: Some(0.999),
            },
            &[CHAT, [4; 32]],
            &p,
            101,
        )
        .unwrap();
        for (id, verdict) in [(CHAT, Verdict::Downgrade), ([4; 32], Verdict::Verified)] {
            let ticket = claim(&mut db, &Default::default(), order, id, &p, 102)
                .unwrap()
                .unwrap();
            resolve(&mut db, ticket, id, verdict, &p, 103).unwrap();
        }
        let m = &snapshot(&db, 1001)["models"][0];
        assert_eq!(m["status"], "downgraded");
        assert_eq!(m["terminated"], 1);
        assert_eq!(m["verified"], 1);
        assert_eq!(m["investigated"], 2);
        let Recover(retry) =
            admit(&mut db, &Default::default(), &r, Demand::Recovery, &p, 1001).unwrap()
        else {
            panic!()
        };
        assert_eq!(snapshot(&db, 1001)["models"][0]["status"], "recovering");
        finish(&mut db, &r, retry, Verdict::Unknown, &[], &p, 1002).unwrap();
        assert_eq!(snapshot(&db, 1003)["models"][0]["predicted_model"], "other");
        db.execute("UPDATE oauth_accounts SET generation=1", [])
            .unwrap();
        assert!(snapshot(&db, 1004).is_null());
    }
    #[test]
    fn only_a_current_session_result_can_terminate() {
        let (mut db, r, p) = fixture();
        let Monitor(order) = admit(
            &mut db,
            &Default::default(),
            &r,
            Demand::Guarded(CHAT),
            &p,
            100,
        )
        .unwrap() else {
            panic!()
        };
        assert!(finish(&mut db, &r, order, Verdict::Downgrade, &[CHAT], &p, 101).unwrap());
        assert!(!terminated(&db, CHAT).unwrap());
        assert_eq!(exclusions(&db, &r.model, [3; 32], 102).unwrap().avoid, [1]);
        assert!(exclusions(&db, "other", CHAT, 102)
            .unwrap()
            .avoid
            .is_empty());
        let first = claim(&mut db, &Default::default(), order, CHAT, &p, 102)
            .unwrap()
            .unwrap();
        assert_eq!(
            admit(
                &mut db,
                &Default::default(),
                &r,
                Demand::Guarded(CHAT),
                &p,
                103
            )
            .unwrap(),
            Blocked
        );
        assert!(claim(&mut db, &Default::default(), order, CHAT, &p, 103)
            .unwrap()
            .is_none());
        assert!(!resolve(&mut db, first, CHAT, Verdict::Unknown, &p, 104).unwrap());
        assert_eq!(
            admit(
                &mut db,
                &Default::default(),
                &r,
                Demand::Guarded(CHAT),
                &p,
                133
            )
            .unwrap(),
            Blocked
        );
        assert_eq!(
            admit(
                &mut db,
                &Default::default(),
                &r,
                Demand::Guarded(CHAT),
                &p,
                134
            )
            .unwrap(),
            Investigate(order)
        );
        let next = claim(&mut db, &Default::default(), order, CHAT, &p, 134)
            .unwrap()
            .unwrap();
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
        assert!(exclusions(&db, &r.model, [3; 32], 136)
            .unwrap()
            .avoid
            .is_empty());
    }
    #[test]
    fn quarantine_requires_positive_recovery_and_fences_old_investigations() {
        let (mut db, r, p) = fixture();
        let Monitor(order) = admit(
            &mut db,
            &Default::default(),
            &r,
            Demand::Guarded(CHAT),
            &p,
            100,
        )
        .unwrap() else {
            panic!()
        };
        finish(&mut db, &r, order, Verdict::Downgrade, &[CHAT], &p, 101).unwrap();
        assert_eq!(
            admit(&mut db, &Default::default(), &r, Demand::Recovery, &p, 1000).unwrap(),
            Blocked
        );
        let Recover(retry) =
            admit(&mut db, &Default::default(), &r, Demand::Recovery, &p, 1001).unwrap()
        else {
            panic!()
        };
        finish(&mut db, &r, retry, Verdict::Unknown, &[], &p, 1002).unwrap();
        let excluded = exclusions(&db, &r.model, [3; 32], 1902).unwrap();
        assert_eq!(excluded.avoid, [1]);
        assert_eq!(excluded.due, [1]);
        let ticket = claim(&mut db, &Default::default(), order, CHAT, &p, 1902)
            .unwrap()
            .unwrap();
        let Recover(retry) =
            admit(&mut db, &Default::default(), &r, Demand::Recovery, &p, 1902).unwrap()
        else {
            panic!()
        };
        finish(&mut db, &r, retry, Verdict::Verified, &[], &p, 1903).unwrap();
        assert!(!resolve(&mut db, ticket, CHAT, Verdict::Downgrade, &p, 1904).unwrap());
        assert_eq!(
            admit(
                &mut db,
                &Default::default(),
                &r,
                Demand::Guarded(CHAT),
                &p,
                1904
            )
            .unwrap(),
            Allow(retry)
        );
    }
    #[test]
    fn only_time_not_usage_count_expires_verified_checks() {
        let (mut db, r, p) = fixture();
        let Monitor(order) = admit(
            &mut db,
            &Default::default(),
            &r,
            Demand::Guarded(CHAT),
            &p,
            100,
        )
        .unwrap() else {
            panic!()
        };
        finish(&mut db, &r, order, Verdict::Verified, &[], &p, 101).unwrap();
        for _ in 0..50 {
            assert_eq!(
                admit(
                    &mut db,
                    &Default::default(),
                    &r,
                    Demand::Guarded(CHAT),
                    &p,
                    3700
                )
                .unwrap(),
                Allow(order)
            );
        }
        let Monitor(next) = admit(
            &mut db,
            &Default::default(),
            &r,
            Demand::Guarded(CHAT),
            &p,
            3701,
        )
        .unwrap() else {
            panic!()
        };
        finish(&mut db, &r, next, Verdict::Verified, &[], &p, 3702).unwrap();
        assert_eq!(
            admit(
                &mut db,
                &Default::default(),
                &r,
                Demand::Guarded(CHAT),
                &p,
                3703
            )
            .unwrap(),
            Allow(next)
        );
    }
    #[test]
    fn budget_reserves_concurrent_rounds_and_releases_abandoned_leases() {
        let (mut db, r, mut p) = fixture();
        p.weekly_capacity_usd = Some(6.5);
        let other = Route {
            model: "other".into(),
            ..r.clone()
        };
        let Monitor(old) = admit(
            &mut db,
            &Default::default(),
            &r,
            Demand::Guarded(CHAT),
            &p,
            100,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            admit(
                &mut db,
                &Default::default(),
                &other,
                Demand::Guarded(CHAT),
                &p,
                101
            )
            .unwrap(),
            Blocked
        );
        assert!(matches!(
            admit(
                &mut db,
                &Default::default(),
                &other,
                Demand::Guarded(CHAT),
                &p,
                100 + LEASE
            )
            .unwrap(),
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
