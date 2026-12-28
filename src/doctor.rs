//! Read-only configuration diagnostics from local metadata. Account email labels
//! are added by the service from encrypted credentials, without upstream requests.
use crate::{server::LimitSnapshot, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct ServerReport {
    #[serde(default)]
    pub capabilities: serde_json::Value,
    pub schema_version: u8,
    pub version: String,
    pub checked_at: i64,
    pub configuration_status: String,
    pub oauth: OAuthReport,
    pub catalog: CatalogReport,
    pub limits: LimitsReport,
    #[serde(default)]
    pub quota: Option<crate::quota::Summary>,
    #[serde(default)]
    pub pool: Option<PoolReport>,
    #[serde(default)]
    pub quota_accounts: Vec<AccountQuota>,
    pub upstream_connectivity: String,
    pub inference: String,
}

#[derive(Serialize, Deserialize)]
pub struct ImagePause {
    pub retry_at: i64,
    pub kind: String,
}

#[derive(Serialize, Deserialize)]
pub struct AccountQuota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_guard: Option<GuardReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_pause: Option<ImagePause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<crate::platform::Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<crate::subscription::Subscription>,
    #[serde(default)]
    pub weekly_capacity_multiplier: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_key: Option<String>,
    #[serde(default)]
    pub id: i64,
    pub label: String,
    #[serde(default)]
    pub reset_credits: Option<crate::reset::Credits>,
    #[serde(default)]
    pub refresh_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_activation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preference: Option<crate::account_preferences::Preference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<AccountRouting>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clients: Option<AccountClients>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic_reset: Option<AutomaticReset>,
    #[serde(default)]
    pub threshold_reached: bool,
    pub quota: crate::quota::Summary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_history: Option<crate::quota_history::History>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_forecast: Option<Vec<crate::quota_forecast::Forecast>>,
}

// Aggregate observations only. Never send check IDs, session digests or token identities.
#[derive(Serialize, Deserialize)]
pub struct GuardReport {
    pub models: Vec<GuardModel>,
    pub spent_percent: f64,
    pub budget_percent: f64,
}

#[derive(Serialize, Deserialize)]
pub struct GuardModel {
    pub model: String,
    pub platform: bool,
    pub status: String,
    pub predicted_model: Option<String>,
    pub confidence: Option<f64>,
    pub observed_at: i64,
    pub expires_at: i64,
    pub investigated: usize,
    pub verified: usize,
    pub terminated: usize,
    pub inconclusive: usize,
}

// These fields are appended by account_preferences::annotate after the core
// report is built. Keep their typed, metadata-only projection when the remote
// CLI decodes/re-encodes Doctor; otherwise it silently loses TUI information.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountRouting {
    pub reason: String,
    pub best: bool,
    pub scope: Option<String>,
    pub observed_at: Option<i64>,
    pub valid_until: Option<i64>,
    pub deadline: Option<i64>,
    pub target_share_percent: Option<f64>,
    pub urgent: Option<bool>,
    pub short_window: Option<bool>,
    pub expiring_resets: Option<usize>,
    pub next_credit_expiry: Option<i64>,
    pub switch_at: Option<u8>,
    pub pacing_weight: Option<f64>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountClients {
    pub count: Option<u64>,
    pub scope: Option<String>,
    pub observed_at: Option<i64>,
    pub truncated: bool,
    pub rows: Vec<AccountClient>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountClient {
    pub id: Option<String>,
    pub name: Option<String>,
    pub owned: Option<bool>,
    pub in_flight: Option<u64>,
    pub last_request_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub struct AutomaticReset {
    pub status: String,
}

#[derive(Serialize, Deserialize)]
pub struct OAuthReport {
    pub status: String,
    pub active_accounts: usize,
    pub disabled_accounts: usize,
    pub reauth_required_accounts: usize,
    pub access_expires_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub struct CatalogReport {
    pub status: String,
    pub models: usize,
    pub updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<DiscoveryReport>,
}

/// Source freshness is distinct from account visibility, quota and route health.
#[derive(Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub codex_client_version: String,
    pub codex_latest: Option<String>,
    pub codex_checked_at: Option<i64>,
    pub codex_retry_at: Option<i64>,
    pub platform_contracts: usize,
    pub platform_status: String,
    pub platform_updated_at: Option<i64>,
    pub platform_partial_at: Option<i64>,
    pub prices: usize,
    pub prices_status: String,
    pub prices_updated_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
pub struct LimitsReport {
    pub generations: LimitSnapshot,
    pub websockets: LimitSnapshot,
}

#[derive(Serialize, Deserialize, Default)]
pub struct PoolReport {
    pub configured_accounts: usize,
    pub cooldown_accounts: usize,
    pub catalog_unavailable_accounts: usize,
    pub fresh_quota_accounts: usize,
    pub stale_quota_accounts: usize,
    pub unknown_quota_accounts: usize,
    pub earliest_cooldown_until: Option<i64>,
    #[serde(default)]
    pub backoff_accounts: usize,
    #[serde(default)]
    pub earliest_backoff_until: Option<i64>,
}

pub(crate) fn snapshot(
    conn: &Connection,
    capacity: &crate::weekly_capacity::Table,
    configured: bool,
    limits: LimitsReport,
    now: i64,
) -> Result<ServerReport> {
    let policy = crate::platform::Policy::read(conn)?;
    let (active, disabled, reauth, expires, updated): (
        usize,
        usize,
        usize,
        Option<i64>,
        Option<i64>,
    ) = conn.query_row(
        "SELECT COALESCE(SUM(state='active'),0), COALESCE(SUM(state='disabled'),0),
                COALESCE(SUM(state='reauth_required'),0),
                MIN(CASE WHEN state='active' THEN expires_at END),
                MIN(CASE WHEN state='active' THEN catalog_updated_at END)
         FROM oauth_accounts",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let mut updated = updated.filter(|_| policy.codex());
    let mut model_ids=conn.prepare("SELECT DISTINCT model FROM oauth_models m JOIN oauth_accounts a ON a.id=m.account_id WHERE a.state='active' AND ?1")?.query_map([policy.codex()],|r|r.get::<_,String>(0))?.collect::<std::result::Result<std::collections::BTreeSet<_>,_>>()?;
    let mut platform_ready = false;
    let mut platform_catalog = false;
    for owner in crate::platform::routes::owners(conn)? {
        let observed = crate::platform::routes::observed(conn, owner, now)?;
        if !observed.is_empty() {
            let at = conn.query_row(
                "SELECT observed_at FROM platform_routes WHERE id=?1",
                [crate::platform::routes::route_id(owner)?],
                |r| r.get::<_, i64>(0),
            )?;
            updated = Some(updated.map_or(at, |previous| previous.min(at)));
        }
        for model in observed {
            platform_catalog = true;
            model_ids.insert(model.id);
        }
        platform_ready |= configured && crate::platform::routes::available(conn, owner, now)?;
    }
    let models = model_ids.len();
    let mut pool = PoolReport::default();
    let mut quota_accounts = Vec::new();
    let mut current_catalogs = 0;
    let mut valid_access = 0;
    let mut stmt=conn.prepare("SELECT a.id,a.expires_at,a.catalog_updated_at,(SELECT COUNT(*) FROM oauth_models m WHERE m.account_id=a.id) FROM oauth_accounts a WHERE a.state='active' ORDER BY a.id")?;
    let accounts = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, usize>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (id, expires, updated, models) in accounts {
        let quota = crate::quota::summary(conn, id, now)?;
        let health = crate::health::paused(conn, id, now)?;
        if let Some(until) = health {
            pool.backoff_accounts += 1;
            pool.earliest_backoff_until = Some(
                pool.earliest_backoff_until
                    .map_or(until, |old| old.min(until)),
            );
        }
        let access = expires > now.saturating_add(60);
        let catalog = crate::catalog::fresh(updated, now) && models > 0;
        if access {
            valid_access += 1;
        }
        if catalog {
            current_catalogs += 1;
        } else {
            pool.catalog_unavailable_accounts += 1;
        }
        if let Some(until) = quota.cooldown_until {
            pool.cooldown_accounts += 1;
            pool.earliest_cooldown_until = Some(
                pool.earliest_cooldown_until
                    .map_or(until, |old| old.min(until)),
            );
        } else if health.is_none() && access && catalog && configured {
            pool.configured_accounts += 1;
        }
        if quota.windows.is_empty() {
            pool.unknown_quota_accounts += 1;
        } else if quota
            .windows
            .iter()
            .all(|window| window.status == "current")
        {
            pool.fresh_quota_accounts += 1;
        } else {
            pool.stale_quota_accounts += 1;
        }
        quota_accounts.push(AccountQuota {
            model_guard:None,
            image_pause: crate::upstream::native::paused(conn, id, crate::upstream::native::Feature::Images, now)?
                .map(|(retry_at, quota)| ImagePause {retry_at, kind: if quota {"quota"} else {"backoff"}.into()}),
            subscription: crate::subscription::snapshot(conn, id)?,
            weekly_capacity_multiplier: capacity.multiplier(conn, id)?,
            platform: crate::platform::snapshot(conn, id)?,
            observation_key: None,
            id,
            label: "Email unavailable".into(),
            preference: None,
            routing: None,
            clients: None,
            automatic_reset: None,
            threshold_reached: false,
            reset_credits: None,
            refresh_error: None,
            weekly_activation: conn.query_row("SELECT CASE WHEN status='pending' AND attempted_at<=?3 THEN 'unknown' ELSE status END FROM quota_activation_attempts WHERE account_id=?1 AND attempted_at>?2 ORDER BY attempted_at DESC,id DESC LIMIT 1", rusqlite::params![id,now-604800,now-60], |row| row.get(0)).optional()?,
            quota,
            quota_history: Some(crate::quota_history::snapshot(conn, id, now)?),
            quota_forecast: None,
        });
    }
    let oauth_status = if !configured {
        "encryption_unavailable"
    } else if active == 0 {
        if reauth > 0 {
            "reauth_required"
        } else {
            "no_active_account"
        }
    } else if valid_access == 0 {
        "refresh_due"
    } else {
        "configured"
    };
    let catalog_status = if !configured || (active == 0 && !platform_catalog) {
        "unavailable"
    } else if (policy.codex() && current_catalogs > 0) || platform_catalog {
        "current"
    } else if updated.is_none() {
        "not_loaded"
    } else if updated.is_some_and(|at| at > now || now.saturating_sub(at) >= 60) {
        "stale"
    } else if models == 0 {
        "empty"
    } else {
        "current"
    };
    let quota = if active == 1 {
        let id = conn.query_row(
            "SELECT id FROM oauth_accounts WHERE state='active'",
            [],
            |row| row.get(0),
        )?;
        Some(crate::quota::summary(conn, id, now)?)
    } else {
        None
    };
    let ready = (policy.codex() && pool.configured_accounts > 0) || platform_ready;
    Ok(ServerReport {
        capabilities: serde_json::json!({"weekly_capacity": 1}),
        schema_version: 1,
        version: env!("CARGO_PKG_VERSION").into(),
        checked_at: now,
        configuration_status: if ready {
            "configured"
        } else {
            "needs_attention"
        }
        .into(),
        oauth: OAuthReport {
            status: oauth_status.into(),
            active_accounts: active,
            disabled_accounts: disabled,
            reauth_required_accounts: reauth,
            access_expires_at: expires,
        },
        catalog: CatalogReport {
            status: catalog_status.into(),
            models,
            updated_at: updated,
            discovery: Some(crate::discovery::Registry::read(conn)?.report(now)),
        },
        limits,
        quota,
        pool: Some(pool),
        quota_accounts,
        upstream_connectivity: "not_checked".into(),
        inference: "not_checked".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(conn: &Connection, now: i64) -> ServerReport {
        snapshot(
            conn,
            &Default::default(),
            true,
            LimitsReport {
                generations: LimitSnapshot {
                    global_limit: 64,
                    per_user_limit: 8,
                    active_for_user: 0,
                },
                websockets: LimitSnapshot {
                    global_limit: 64,
                    per_user_limit: 8,
                    active_for_user: 0,
                },
            },
            now,
        )
        .unwrap()
    }

    #[test]
    fn remote_doctor_round_trip_preserves_annotated_tui_metadata_without_unknown_payloads() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init(&conn).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,catalog_updated_at,created_at) VALUES('synthetic-account','active',X'00',2000,1000,1000)",[]).unwrap();
        let mut value = serde_json::to_value(report(&conn, 1050)).unwrap();
        let mut legacy = value.clone();
        legacy["capabilities"]
            .as_object_mut()
            .unwrap()
            .remove("weekly_capacity");
        legacy["quota_accounts"][0]
            .as_object_mut()
            .unwrap()
            .remove("weekly_capacity_multiplier");
        let legacy =
            serde_json::to_value(serde_json::from_value::<ServerReport>(legacy).unwrap()).unwrap();
        assert!(legacy["capabilities"].get("weekly_capacity").is_none());
        assert!(legacy["quota_accounts"][0]["weekly_capacity_multiplier"].is_null());
        assert_eq!(value["catalog"]["discovery"]["prices_status"], "bundled");
        value["catalog"]["discovery"]["unexpected"] = serde_json::json!("private-body-marker");
        let account = &mut value["quota_accounts"][0];
        account["subscription"] = serde_json::json!({"billing_day":8,"plan_usd":100,"api_budget_cents":null,"effective_api_budget_cents":10000,"secret":"private-body-marker"});
        account["routing"] = serde_json::json!({"reason":"short_window_first","best":true,"observed_at":1050,"valid_until":1110,"target_share_percent":75,"secret":"private-body-marker"});
        account["automatic_reset"] =
            serde_json::json!({"status":"waiting","payload":"private-body-marker"});
        account["clients"] = serde_json::json!({"count":3,"scope":"server","observed_at":1050,"truncated":true,"rows":[{"id":"client_alias","name":"Other user's client","owned":false,"in_flight":2,"last_request_at":1040,"secret":"private-body-marker"}]});
        account["quota_forecast"] = serde_json::json!([{"kind":"primary","window_minutes":480,"reset_at":20000,"observed_at":1050,"used_percent":50,"current":{"percent_per_hour":20,"limit_at":10050},"usual":{"percent_per_hour":5,"limit_at":null},"warning":{"rate_ratio":4,"limit_before_reset":true},"recent_seconds":1800,"historical_intervals":40,"historical_cycles":3,"secret":"private-body-marker"}]);
        let encoded =
            serde_json::to_value(serde_json::from_value::<ServerReport>(value).unwrap()).unwrap();
        assert_eq!(encoded["capabilities"]["weekly_capacity"], 1);
        assert!(encoded["quota_accounts"][0]["weekly_capacity_multiplier"].is_null());
        let account = &encoded["quota_accounts"][0];
        assert_eq!(account["routing"]["best"], true);
        assert_eq!(
            account["routing"]["target_share_percent"].as_f64(),
            Some(75.0)
        );
        assert_eq!(account["clients"]["count"], 3);
        assert_eq!(account["clients"]["rows"][0]["in_flight"], 2);
        assert_eq!(account["automatic_reset"]["status"], "waiting");
        assert_eq!(account["quota_forecast"][0]["warning"]["rate_ratio"], 4.0);
        assert_eq!(account["subscription"]["billing_day"], 8);
        assert_eq!(
            account["subscription"]["effective_api_budget_cents"],
            10_000
        );
        assert!(!encoded.to_string().contains("private-body-marker"));
        let unknown: AccountClients = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(
            unknown.count.is_none(),
            "Missing client counts must not become zero"
        );
    }

    #[test]
    fn backoff_metadata_requires_no_credentials_and_respects_generation_and_expiry() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init(&conn).unwrap();
        conn.execute_batch("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,catalog_updated_at,created_at) VALUES('private-account','active',X'00',2000,1000,1000); INSERT INTO oauth_models(account_id,model,display_name) VALUES(1,'gpt-test','Test'); INSERT INTO oauth_health VALUES(1,'responses',0,1,1100,'transport',1);").unwrap();
        let paused = report(&conn, 1050);
        assert_eq!(paused.configuration_status, "needs_attention");
        assert_eq!(paused.pool.as_ref().unwrap().backoff_accounts, 1);
        assert_eq!(
            paused.pool.as_ref().unwrap().earliest_backoff_until,
            Some(1100)
        );
        assert!(!serde_json::to_string(&paused)
            .unwrap()
            .contains("private-account"));
        assert_eq!(report(&conn, 1100).pool.unwrap().backoff_accounts, 0);
        conn.execute("UPDATE oauth_accounts SET generation=1", [])
            .unwrap();
        assert_eq!(report(&conn, 1050).configuration_status, "configured");
    }
    #[test]
    fn metadata_reports_expiry_staleness_and_partial_pool_without_reading_credentials() {
        let conn = Connection::open_in_memory().unwrap();
        crate::init(&conn).unwrap();
        assert_eq!(report(&conn, 1000).oauth.status, "no_active_account");
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,catalog_updated_at,created_at) VALUES('private-account','active',X'00',2000,1000,1000)",[]).unwrap();
        conn.execute(
            "INSERT INTO oauth_models(account_id,model,display_name) VALUES(1,'gpt-test','Test')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO native_feature_pauses(account_id,feature,generation,retry_at,last_order,kind) VALUES(1,'images',0,1060,1,'quota')", []).unwrap();
        let current = report(&conn, 1059);
        let pause = current.quota_accounts[0].image_pause.as_ref().unwrap();
        assert_eq!(pause.kind, "quota");
        assert_eq!(pause.retry_at, 1060);
        assert!(current.quota_accounts[0].quota.cooldown_until.is_none());
        assert!(report(&conn, 1060).quota_accounts[0].image_pause.is_none());
        assert_eq!(current.configuration_status, "configured");
        assert_eq!(current.upstream_connectivity, "not_checked");
        assert_eq!(current.inference, "not_checked");
        assert!(!serde_json::to_string(&current)
            .unwrap()
            .contains("private-account"));
        assert_eq!(report(&conn, 1060).catalog.status, "current");
        assert_eq!(report(&conn, 1899).catalog.status, "current");
        assert_eq!(report(&conn, 1900).catalog.status, "stale");
        assert_eq!(report(&conn, 999).catalog.status, "stale");
        assert_eq!(report(&conn, 1940).oauth.status, "refresh_due");
        conn.execute("UPDATE oauth_accounts SET state='reauth_required'", [])
            .unwrap();
        assert_eq!(report(&conn, 1059).oauth.status, "reauth_required");
        conn.execute("UPDATE oauth_accounts SET state='disabled'", [])
            .unwrap();
        assert_eq!(report(&conn, 1059).catalog.models, 0);
        conn.execute("UPDATE oauth_accounts SET state='active'", [])
            .unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('other-private-account','active',X'00',2000,1000)",[]).unwrap();
        let partial = report(&conn, 1059);
        assert_eq!(partial.oauth.status, "configured");
        assert_eq!(partial.configuration_status, "configured");
        assert_eq!(partial.pool.unwrap().catalog_unavailable_accounts, 1);
        assert!(partial.quota.is_none());
        conn.execute(
            "UPDATE oauth_accounts SET cooldown_until=2000 WHERE id=1",
            [],
        )
        .unwrap();
        let unavailable = report(&conn, 1059);
        assert_eq!(unavailable.configuration_status, "needs_attention");
        assert_eq!(unavailable.pool.unwrap().cooldown_accounts, 1);
    }
}
