//! Durable route observations. Only a fresh probe may terminate a session.
use crate::{server_config::ModelRule, Result};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, sync::OnceLock};
pub(crate) const MODEL_FALLBACK_DETECTED: &str = "model_fallback_detected";
use rusqlite::Connection;

mod observations;
pub(crate) use observations::*;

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

pub(crate) struct Score {
    pub verdict: Verdict,
    pub prediction: Option<String>,
    pub confidence: Option<f64>,
}

impl From<Verdict> for Score {
    fn from(verdict: Verdict) -> Self {
        Self {
            verdict,
            prediction: None,
            confidence: None,
        }
    }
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

static BANK: OnceLock<Option<lmfpd::Detector>> = OnceLock::new();
pub(crate) async fn available() -> bool {
    if let Some(bank) = BANK.get() {
        return bank.is_some();
    }
    matches!(tokio::task::spawn_blocking(detector).await, Ok(Some(_)))
}
pub(crate) fn detector() -> Option<&'static lmfpd::Detector> {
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
) -> Option<Score> {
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
    let confidence = analysis.probability.filter(|p| (0.0..=1.0).contains(p))?;
    Some(Score {
        verdict: classify(model, rule, &analysis.prediction, confidence),
        prediction: Some(analysis.prediction),
        confidence: Some(confidence),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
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
