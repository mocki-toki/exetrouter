//! Durable route observations. Only a fresh probe may terminate a session.
use crate::{server_config::ModelRule, Result};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, sync::OnceLock};
pub(crate) const MODEL_FALLBACK_DETECTED: &str = "model_fallback_detected";
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    Verified(i64),
    Blocked,
    Probe(i64),
}

fn current(conn: &Connection, resource: i64, generation: i64) -> Result<bool> {
    if resource < 0 {
        crate::platform::routes::valid(conn, resource, generation)
    } else {
        crate::health::valid(conn, resource, generation)
    }
}

pub(crate) fn exclusions(conn: &Connection, profile: [u8; 32], now: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT resource_id,generation FROM model_guard_observations
        WHERE profile=?1 AND verdict='downgrade' AND observed_at<=?2 AND expires_at>?2",
    )?;
    let mut ids = Vec::new();
    for pair in stmt.query_map(params![profile, now], |r| Ok((r.get(0)?, r.get(1)?)))? {
        let (id, generation) = pair?;
        if current(conn, id, generation)? {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(crate) fn admit(
    conn: &mut Connection,
    route: &Route,
    profile: [u8; 32],
    now: i64,
) -> Result<Admission> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (id, generation) = (route.resource, route.generation);
    if !current(&tx, id, generation)? {
        return Ok(Admission::Blocked);
    }
    let hit = tx
        .query_row(
            "SELECT verdict,request_order FROM model_guard_observations
        WHERE profile=?1 AND resource_id=?2 AND generation=?3 AND observed_at<=?4
        AND expires_at>?4 AND uses<25",
            params![profile, id, generation, now],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    if let Some((verdict, order)) = hit {
        if verdict != "verified" {
            return Ok(Admission::Blocked);
        }
        tx.execute(
            "UPDATE model_guard_observations SET uses=uses+1 WHERE request_order=?1",
            [order],
        )?;
        tx.commit()?;
        return Ok(Admission::Verified(order));
    }
    // Reserve the round before submitting anything. A disconnected leader leaves
    // a short backoff; its late completion cannot replace a subsequent round.
    // Keep expired reservations long enough for a slow round on another route.
    tx.execute(
        "DELETE FROM model_guard_observations WHERE expires_at<=?1-600 OR observed_at>?1",
        [now],
    )?;
    if tx.query_row("SELECT count(*) FROM model_guard_observations",[],|r|r.get::<_,usize>(0))? >= 4096
        && !tx.query_row("SELECT EXISTS(SELECT 1 FROM model_guard_observations WHERE profile=?1 AND resource_id=?2)",params![profile,id],|r|r.get::<_,bool>(0))? {
        return Ok(Admission::Blocked);
    }
    let parent = if id < 0 {
        crate::platform::routes::parent(&tx, id)?
    } else {
        id
    };
    let order = crate::health::next(&tx)?;
    tx.execute("INSERT INTO model_guard_observations
        (account_id,resource_id,generation,model,profile,verdict,observed_at,expires_at,uses,buffering_seen,request_order)
        VALUES(?1,?2,?3,?4,?5,'unknown',?6,?6+30,0,0,?7)
        ON CONFLICT(profile,resource_id) DO UPDATE SET account_id=excluded.account_id,
        generation=excluded.generation,verdict='unknown',observed_at=excluded.observed_at,
        expires_at=excluded.expires_at,uses=0,buffering_seen=0,request_order=excluded.request_order",
        params![parent,id,generation,route.model,profile,now,order])?;
    tx.commit()?;
    Ok(Admission::Probe(order))
}

pub(crate) fn finish(
    conn: &mut Connection,
    route: &Route,
    order: i64,
    verdict: Verdict,
    session_id: [u8; 32],
    now: i64,
) -> Result<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !current(&tx, route.resource, route.generation)? {
        return Ok(false);
    }
    let (name, ttl) = match verdict {
        Verdict::Verified => ("verified", 300),
        Verdict::Downgrade => ("downgrade", 300),
        Verdict::Unknown => ("unknown", 30),
    };
    let changed = tx.execute(
        "UPDATE model_guard_observations SET verdict=?1,observed_at=?2,expires_at=?2+?3,uses=?4
        WHERE request_order=?5 AND resource_id=?6 AND generation=?7 AND observed_at<=?2",
        params![
            name,
            now,
            ttl,
            verdict == Verdict::Verified,
            order,
            route.resource,
            route.generation
        ],
    )?;
    if changed == 1 && verdict == Verdict::Downgrade {
        terminate(&tx, session_id, MODEL_FALLBACK_DETECTED)?;
    }
    tx.commit()?;
    Ok(changed == 1)
}

pub(crate) fn observe_http(conn: &Connection, order: i64, buffered: bool) -> Result<()> {
    // A delayed response may only invalidate the exact sample that admitted it.
    let sql = if buffered {
        "UPDATE model_guard_observations SET buffering_seen=1 WHERE request_order=?1 AND verdict='verified'"
    } else {
        "DELETE FROM model_guard_observations WHERE request_order=?1 AND verdict='verified' AND buffering_seen=1"
    };
    conn.execute(sql, [order])?;
    Ok(())
}

#[derive(Hash, PartialEq, Eq, Clone)]
pub(crate) struct Route {
    pub model: String,
    pub resource: i64,
    pub generation: i64,
    pub tier: Option<String>,
    pub effort: Option<String>,
    pub lite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Verified,
    Downgrade,
    Unknown,
}

pub(crate) fn enabled(conn: &Connection, user: i64, token: &str, default: bool) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT coalesce(model_guard,?3) FROM access_tokens WHERE user_id=?1 AND id=?2
             AND disabled=0 AND revoked_at IS NULL AND expires_at>unixepoch()",
        rusqlite::params![user, token, default],
        |row| row.get(0),
    )?)
}
pub(crate) fn terminated(conn: &Connection, id: [u8; 32]) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM terminated_sessions WHERE digest=?1)",
        [id],
        |r| r.get(0),
    )?)
}
fn terminate(conn: &Connection, id: [u8; 32], reason: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO terminated_sessions(digest,reason,terminated_at) VALUES(?1,?2,unixepoch())
                         ON CONFLICT(digest) DO NOTHING",
        rusqlite::params![id, reason],
    )?;
    Ok(())
}

pub(crate) fn detector() -> Option<&'static lmfpd::Detector> {
    static BANK: OnceLock<Option<lmfpd::Detector>> = OnceLock::new();
    BANK.get_or_init(|| {
        let dir = PathBuf::from(
            std::env::var_os("EXR_DUBIAS_DIR")
                .unwrap_or_else(|| "/usr/local/share/exetrouter/dubias".into()),
        )
        .canonicalize()
        .ok()?;
        for (file, expected) in [
            (
                "shared_detector.bin",
                "3910a6041914fdcee18b55bbd7e210a1d59164087365d81e934023549a8b0a82",
            ),
            (
                "unified_bank.json",
                "1968cc40427d4f6b437c7630975fe60e58eb010bd53ae15e325bf34eaaae7899",
            ),
        ] {
            if hex::encode(Sha256::digest(fs::read(dir.join(file)).ok()?)) != expected {
                return None;
            }
        }
        lmfpd::Detector::load(&lmfpd::LoadOptions {
            sources: vec![dir.to_str()?.into()],
            ..Default::default()
        })
        .ok()
    })
    .as_ref()
}

fn classify(model: &str, rule: &ModelRule, prediction: &str, p: f64) -> Verdict {
    match prediction {
        id if id == model && p >= 0.95 => Verdict::Verified,
        id if rule.downgrades.iter().any(|d| d == id) && p >= 0.99 => Verdict::Downgrade,
        _ => Verdict::Unknown,
    }
}

pub(crate) async fn score(
    detector: &'static lmfpd::Detector,
    outputs: Vec<lmfpd::Output>,
    model: &str,
    rule: &ModelRule,
) -> Option<Verdict> {
    let analysis = tokio::task::spawn_blocking(move || detector.analyze(&outputs, false))
        .await
        .ok()?
        .ok()?;
    if analysis.decision != lmfpd::Decision::Scored
        || analysis.used_outputs != 3
        || analysis.probability_status != lmfpd::ProbabilityStatus::ReferenceCalibrated
    {
        return None;
    }
    if !analysis.results.iter().any(|r| r.model == model) {
        return None;
    }
    Some(classify(
        model,
        rule,
        &analysis.prediction,
        analysis.probability?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> (Connection, Route) {
        let conn = Connection::open_in_memory().unwrap();
        crate::init(&conn).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('fixture','active',X'00',9999,0)",[]).unwrap();
        (
            conn,
            Route {
                model: "target".into(),
                resource: 1,
                generation: 0,
                tier: None,
                effort: None,
                lite: false,
            },
        )
    }
    fn probe(db: &mut Connection, r: &Route, now: i64) -> i64 {
        let Admission::Probe(order) = admit(db, r, [1; 32], now).unwrap() else {
            panic!("expected a fresh check")
        };
        order
    }
    #[test]
    fn verified_use_budget_expiry_and_delayed_http_hints() {
        let (mut db, r) = fixture();
        let order = probe(&mut db, &r, 100);
        assert!(finish(&mut db, &r, order, Verdict::Verified, [2; 32], 100).unwrap());
        for _ in 1..25 {
            assert_eq!(
                admit(&mut db, &r, [1; 32], 101).unwrap(),
                Admission::Verified(order)
            );
        }
        let next = probe(&mut db, &r, 102);
        assert!(finish(&mut db, &r, next, Verdict::Verified, [2; 32], 103).unwrap());
        observe_http(&db, next, true).unwrap();
        observe_http(&db, order, false).unwrap();
        assert_eq!(
            admit(&mut db, &r, [1; 32], 104).unwrap(),
            Admission::Verified(next)
        );
        observe_http(&db, next, false).unwrap();
        let last = probe(&mut db, &r, 105);
        assert!(finish(&mut db, &r, last, Verdict::Verified, [2; 32], 106).unwrap());
        probe(&mut db, &r, 406);
    }
    #[test]
    fn only_a_current_downgrade_can_exclude_and_terminate() {
        let (mut db, mut r) = fixture();
        let id = [2; 32];
        let old = probe(&mut db, &r, 100);
        assert_eq!(
            admit(&mut db, &r, [1; 32], 129).unwrap(),
            Admission::Blocked
        );
        let new = probe(&mut db, &r, 130);
        assert!(!finish(&mut db, &r, old, Verdict::Downgrade, id, 131).unwrap());
        db.execute("UPDATE oauth_accounts SET generation=1", [])
            .unwrap();
        assert!(!finish(&mut db, &r, new, Verdict::Downgrade, id, 132).unwrap());
        assert!(!terminated(&db, id).unwrap());
        r.generation = 1;
        let order = probe(&mut db, &r, 133);
        assert!(finish(&mut db, &r, order, Verdict::Downgrade, id, 134).unwrap());
        assert_eq!(exclusions(&db, [1; 32], 135).unwrap(), [1]);
        assert!(exclusions(&db, [3; 32], 135).unwrap().is_empty());
        assert!(exclusions(&db, [1; 32], 434).unwrap().is_empty());
        assert!(terminated(&db, id).unwrap());
        assert_eq!(
            db.query_row("SELECT reason FROM terminated_sessions", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "model_fallback_detected"
        );
        db.execute("UPDATE oauth_accounts SET generation=2", [])
            .unwrap();
        assert!(exclusions(&db, [1; 32], 136).unwrap().is_empty());
    }
    #[test]
    fn policy_only_accepts_configured_high_confidence_matches() {
        let config: crate::server_config::Config = serde_json::from_value(
            json!({"model_guard":{"models":{"target":{"downgrades":["reduced"]}}}}),
        )
        .unwrap();
        let (model, rule) = config.model_guard.models.first_key_value().unwrap();
        assert_eq!(classify(model, rule, "target", 0.95), Verdict::Verified);
        assert_eq!(classify(model, rule, "target", 0.94), Verdict::Unknown);
        assert_eq!(classify(model, rule, "reduced", 0.989), Verdict::Unknown);
        assert_eq!(classify(model, rule, "reduced", 0.99), Verdict::Downgrade);
        assert_eq!(classify(model, rule, "other", 1.0), Verdict::Unknown);
    }
}
