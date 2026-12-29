use crate::Result;
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::{io, path::PathBuf, thread, time::Duration};
use tokio::sync::{mpsc, oneshot};

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/001_initial.sql"),
    include_str!("migrations/002_upstream.sql"),
    include_str!("migrations/003_quota.sql"),
    include_str!("migrations/004_context_affinity.sql"),
    include_str!("migrations/005_health.sql"),
    include_str!("migrations/006_model_metadata.sql"),
    include_str!("migrations/007_account_preferences.sql"),
    include_str!("migrations/008_quota_activation.sql"),
    include_str!("migrations/009_account_routing.sql"),
    include_str!("migrations/010_private_metadata.sql"),
    include_str!("migrations/011_cooldown_recovery.sql"),
    include_str!("migrations/012_automatic_routing.sql"),
    include_str!("migrations/013_native_tools.sql"),
    include_str!("migrations/014_quota_history.sql"),
    include_str!("migrations/015_fast_mode.sql"),
    include_str!("migrations/016_ten_minute_quota_history.sql"),
    include_str!("migrations/017_subscription_metadata.sql"),
    include_str!("migrations/018_platform_observations.sql"),
    include_str!("migrations/019_platform_routes.sql"),
    include_str!("migrations/020_platform_manual_balance.sql"),
    include_str!("migrations/021_routing_resources.sql"),
    include_str!("migrations/022_platform_poll.sql"),
    include_str!("migrations/023_chatgpt_credits.sql"),
    include_str!("migrations/024_model_guard.sql"),
    include_str!("migrations/025_traffic.sql"),
];
pub const SCHEMA_VERSION: usize = MIGRATIONS.len();
#[cfg(test)]
pub(crate) const DROP_GUARD_COLUMNS: &str = "ALTER TABLE access_tokens DROP COLUMN model_guard;
    DROP INDEX usage_guard_check;
    DROP INDEX usage_guard_session;
    ALTER TABLE usage_events DROP COLUMN model_guard_check_id;
    ALTER TABLE usage_events DROP COLUMN session_digest;
    ALTER TABLE usage_events DROP COLUMN safety_buffering_enabled;
    ALTER TABLE usage_events DROP COLUMN safety_buffering_faster_model;";
const QUEUE_CAPACITY: usize = 32;

// A development database can have the same user_version with a different
// migration. Refuse it before startup recovery or accepting a snapshot.
fn check_credit_schema(conn: &Connection) -> Result<()> {
    conn.prepare(
        "SELECT account_id,generation,request_order,observed_at,has_credits,unlimited,balance,spend_blocked
         FROM oauth_chatgpt_credits LIMIT 0",
    )
    .map_err(|_| "incompatible credit schema; verify the migration history before upgrading")?;
    Ok(())
}

pub(crate) fn check_schema(conn: &Connection) -> Result<()> {
    check_credit_schema(conn)?;
    conn.prepare(
        "SELECT t.model_guard,u.session_digest,u.model_guard_check_id,u.safety_buffering_enabled,
        u.safety_buffering_faster_model,c.applied,o.incident_id,s.check_id,d.reason
        FROM access_tokens t, usage_events u, model_guard_checks c, model_guard_observations o,
             model_guard_sessions s, terminated_sessions d LIMIT 0",
    )
    .map_err(|_| {
        "incompatible model guard schema; verify the migration history before upgrading"
    })?;
    conn.prepare("SELECT usage_id, application, session_group, mode, reason, retry, reused, compression, client_in, client_encoded, client_out, upstream_out, upstream_in, http_encoded, ws_tcp_out, ws_tcp_in FROM inference_traffic LIMIT 0")?;
    Ok(())
}

/// Version zero includes databases created by the original prototype.
pub fn init(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let version: usize = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > MIGRATIONS.len() {
        return Err("database schema is newer than this binary".into());
    }
    if version == 23 {
        check_credit_schema(&tx)?;
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index + 1)?;
    }
    check_schema(&tx)?;
    tx.execute("UPDATE quota_activation_attempts SET status='unknown' WHERE status='pending' AND attempted_at<=?1", [chrono::Utc::now().timestamp()-60])?;
    tx.execute("UPDATE automatic_reset_attempts SET status='unknown' WHERE status='submitted' AND attempted_at<=?1", [chrono::Utc::now().timestamp()-120])?;
    crate::quota_history::prune(&tx, chrono::Utc::now().timestamp())?;
    crate::platform::prune(&tx, chrono::Utc::now().timestamp())?;
    tx.commit()?;
    crate::discovery::initialize(conn)
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// One connection owned exclusively by a dedicated thread. Transactions are
/// submitted as a single job; awaiting a result never blocks a Tokio worker.
#[derive(Clone)]
pub struct Database {
    sender: mpsc::Sender<Job>,
}

impl Database {
    pub(crate) fn enqueue_traffic(&self, job: impl FnOnce(&mut Connection) + Send + 'static) {
        if self.sender.try_send(Box::new(job)).is_err() {
            tracing::warn!(event = "traffic_queue_unavailable");
        }
    }
    pub async fn open(path: PathBuf) -> Result<Self> {
        Self::start(move || Ok(Connection::open(path)?)).await
    }

    /// Open current state without creating it, migrating it or running startup recovery.
    pub async fn open_existing(path: PathBuf) -> Result<Self> {
        Self::start_prepared(move || {
            let conn =
                Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            conn.busy_timeout(Duration::from_secs(5))?;
            conn.execute_batch("PRAGMA foreign_keys=ON;")?;
            let version: usize = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version != SCHEMA_VERSION {
                return Err(
                    "This command requires an initialized database with the current schema".into(),
                );
            }
            check_schema(&conn)?;
            crate::discovery::initialize(&conn)?;
            Ok(conn)
        })
        .await
    }

    async fn start(open: impl FnOnce() -> Result<Connection> + Send + 'static) -> Result<Self> {
        Self::start_prepared(move || {
            let conn = open()?;
            init(&conn)?;
            Ok(conn)
        })
        .await
    }

    async fn start_prepared(
        open: impl FnOnce() -> Result<Connection> + Send + 'static,
    ) -> Result<Self> {
        let (sender, mut receiver) = mpsc::channel::<Job>(QUEUE_CAPACITY);
        let (ready, initialized) = oneshot::channel();
        thread::Builder::new()
            .name("exrd-db".into())
            .spawn(move || match open() {
                Ok(mut conn) => {
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    while let Some(job) = receiver.blocking_recv() {
                        job(&mut conn);
                    }
                }
                Err(err) => {
                    let _ = ready.send(Err(err));
                }
            })?;
        initialized
            .await
            .map_err(|_| "database worker stopped during startup")??;
        Ok(Self { sender })
    }

    pub async fn call<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.sender
            .try_send(Box::new(move |conn| {
                // Accepted mutations finish even if the caller disconnects.
                let _ = reply.send(operation(conn));
            }))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    io::Error::new(io::ErrorKind::WouldBlock, "database queue is full")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    io::Error::new(io::ErrorKind::BrokenPipe, "database worker is unavailable")
                }
            })?;
        result.await.map_err(|_| "database worker stopped")?
    }

    /// Wait for all previously accepted operations before stopping the service.
    pub async fn drain(&self) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.sender
            .send(Box::new(move |_| {
                let _ = reply.send(());
            }))
            .await
            .map_err(|_| "database worker unavailable")?;
        result.await.map_err(|_| "database worker stopped")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{authenticate, create_token, create_user};

    #[test]
    fn same_version_without_credit_migration_is_not_compatible() {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        conn.execute_batch("DROP TABLE oauth_chatgpt_credits;")
            .unwrap();
        assert!(init(&conn)
            .unwrap_err()
            .to_string()
            .contains("incompatible credit schema"));
    }

    #[test]
    fn preview_guard_schema_requires_credits_and_accepts_both_migrations() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..22] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(MIGRATIONS[23]).unwrap();
        conn.pragma_update(None, "user_version", 23).unwrap();
        assert!(init(&conn)
            .unwrap_err()
            .to_string()
            .contains("incompatible credit schema"));
        conn.execute_batch(MIGRATIONS[22]).unwrap();
        conn.pragma_update(None, "user_version", 24).unwrap();
        init(&conn).unwrap();
        conn.execute_batch("DROP TABLE model_guard_sessions")
            .unwrap();
        assert!(init(&conn)
            .unwrap_err()
            .to_string()
            .contains("incompatible model guard schema"));
    }

    #[test]
    fn chatgpt_credits_migration_does_not_infer_a_balance_or_change_account_state() {
        let conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..22] {
            conn.execute_batch(migration).unwrap();
        }
        conn.execute_batch("PRAGMA user_version=22;
            INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,cooldown_until,cooldown_source) VALUES('fixture','active',X'00',9999,100,2000,'upstream_reset');
            INSERT INTO account_routing_metadata VALUES(1,0,1,1000,1,'{\"available_count\":1}');").unwrap();
        for _ in 0..2 {
            init(&conn).unwrap();
            let q = crate::quota::summary(&conn, 1, 1000).unwrap();
            assert!(q.chatgpt_credits.is_none());
            assert_eq!(q.cooldown_until, Some(2000));
            assert!(!conn
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .exists([])
                .unwrap());
            conn.execute_batch(DROP_GUARD_COLUMNS).unwrap();
            conn.execute_batch("DROP TABLE oauth_chatgpt_credits; PRAGMA user_version=22;")
                .unwrap();
        }
    }

    #[test]
    fn cycle_budget_migration_removes_manual_state_and_preserves_usage_prices() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        for migration in &MIGRATIONS[..21] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 21).unwrap();
        let user = create_user(&conn, "fixture").unwrap();
        let token = create_token(&conn, &[1; 32], user, "fixture", 1)
            .unwrap()
            .token
            .id;
        conn.execute_batch("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('fixture','active',X'00',9999999999,0);
            INSERT INTO account_platform_credentials(account_id,encrypted_admin_key,generation,configured_at) VALUES(1,X'00',1,0);
            INSERT INTO platform_refresh(account_id,generation,owner,started_at) VALUES(1,1,'fixture',100);
            INSERT INTO account_subscriptions(account_id,billing_day,plan_usd,api_budget_cents) VALUES(1,25,200,12500);
            INSERT INTO platform_balance_anchors(account_id,epoch,generation,entered_at,initial_usd_nanos,usage_after_id) VALUES(1,'fixture',1,0,100,0);").unwrap();
        conn.execute("INSERT INTO usage_events(at_utc,user_id,token_id,account_id,api_surface,model,status,upstream_transport) VALUES(1,?1,?2,1,'responses','fixture','completed','platform_http_json')",rusqlite::params![user,token]).unwrap();
        conn.execute("INSERT INTO platform_request_costs VALUES(1,750)", [])
            .unwrap();
        init(&conn).unwrap();
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_schema WHERE name IN ('platform_balance_anchors','usage_platform_balance')", [], |r| r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(conn.query_row("SELECT started_at,api_budget_cents,usd_nanos FROM platform_maintenance JOIN account_subscriptions USING(account_id) CROSS JOIN platform_request_costs", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap(),(100,12500,750));
    }

    #[test]
    fn model_guard_migration_preserves_tokens_and_retained_terminations() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..23] {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch("PRAGMA user_version=23;
            INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('fixture','active',X'00',9999,100);
            INSERT INTO oauth_chatgpt_credits VALUES(1,1,1,100,1,0,125.5,0);").unwrap();
        let user = create_user(&conn, "alice").unwrap();
        let issued = create_token(&conn, &[1; 32], user, "fixture", 90).unwrap();
        init(&conn).unwrap();
        assert_eq!(
            crate::token_info(&conn, user, &issued.token.id)
                .unwrap()
                .unwrap()
                .model_guard,
            None
        );
        conn.execute_batch(crate::store::DROP_GUARD_COLUMNS)
            .unwrap();
        conn.execute_batch(
            "INSERT INTO terminated_sessions(digest,reason,terminated_at) VALUES(zeroblob(32),'fixture_reason',123);
            PRAGMA user_version=23;",
        )
        .unwrap();
        init(&conn).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT balance FROM oauth_chatgpt_credits WHERE account_id=1",
                [],
                |row| row.get::<_, f64>(0)
            )
            .unwrap(),
            125.5
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, usize>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert!(authenticate(&conn, &[1; 32], &issued.secret)
            .unwrap()
            .is_some());
        assert_eq!(
            conn.query_row(
                "SELECT reason,terminated_at FROM terminated_sessions WHERE digest=zeroblob(32)",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            )
            .unwrap(),
            ("fixture_reason".to_owned(), 123)
        );
    }

    #[test]
    fn routing_resources_migration_preserves_legacy_policy_and_explicit_selection_on_reupgrade() {
        use crate::platform::{apply_legacy_fallback, Policy, Resources};
        for legacy_fallback in [false, true] {
            let conn = Connection::open_in_memory().unwrap();
            for migration in &MIGRATIONS[..20] {
                conn.execute_batch(migration).unwrap();
            }
            conn.pragma_update(None, "user_version", 20).unwrap();
            conn.execute(
                "UPDATE platform_policy SET codex_fallback_allowed=?1",
                [legacy_fallback],
            )
            .unwrap();
            init(&conn).unwrap();
            let inherited = Policy::read(&conn).unwrap();
            assert!(inherited.codex() && inherited.platform());
            assert_eq!(inherited.shared_platform(), legacy_fallback);
            Resources::Platform.set(&conn).unwrap();
            conn.execute_batch(crate::store::DROP_GUARD_COLUMNS)
                .unwrap();
            conn.pragma_update(None, "user_version", 20).unwrap();
            init(&conn).unwrap();
            apply_legacy_fallback(&conn, !legacy_fallback).unwrap();
            let explicit = Policy::read(&conn).unwrap();
            assert!(!explicit.codex() && explicit.shared_platform());
            assert_eq!(
                conn.query_row(
                    "SELECT codex_fallback_allowed FROM platform_policy",
                    [],
                    |row| row.get::<_, bool>(0)
                )
                .unwrap(),
                legacy_fallback
            );
        }
    }

    #[test]
    fn schema_15_preserves_existing_token_secret_and_defaults_to_enabled_without_fast() {
        let conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..14] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 14).unwrap();
        let user = create_user(&conn, "alice").unwrap();
        let token = create_token(&conn, &[1; 32], user, "laptop", 90).unwrap();
        init(&conn).unwrap();
        let metadata = crate::token_info(&conn, user, &token.token.id)
            .unwrap()
            .unwrap();
        assert!(!metadata.disabled);
        assert_eq!(metadata.fast_mode, None);
        assert_eq!(
            authenticate(&conn, &[1; 32], &token.secret)
                .unwrap()
                .unwrap()
                .0,
            user
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, usize>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }

    #[test]
    fn platform_release_upgrades_real_schema_15_without_fabricating_platform_state() {
        let conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..15] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 15).unwrap();
        let user = create_user(&conn, "synthetic").unwrap();
        let token = create_token(&conn, &[1; 32], user, "fixture", 1).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,generation) VALUES('synthetic','active',X'1234',9999999999,0,7)", []).unwrap();
        conn.execute(
            "INSERT INTO account_policy(account_id,enabled,priority,locked) VALUES(1,0,10,1)",
            [],
        )
        .unwrap();
        let hour = chrono::Utc::now().timestamp() / 3600 * 3600;
        conn.execute(
            "INSERT INTO oauth_quota_history VALUES(1,'primary',?1,?1+3599,42,480,?1+28800,1)",
            [hour],
        )
        .unwrap();
        conn.execute("INSERT INTO automatic_reset_attempts(cycle_digest,credit_digest,account_id,attempted_at,quota_snapshot,status) VALUES(zeroblob(32),zeroblob(32),1,0,'[]','unknown')", []).unwrap();

        for _ in 0..2 {
            init(&conn).unwrap();
            assert_eq!(
                conn.query_row("PRAGMA user_version", [], |r| r.get::<_, usize>(0))
                    .unwrap(),
                SCHEMA_VERSION
            );
            assert!(authenticate(&conn, &[1; 32], &token.secret)
                .unwrap()
                .is_some());
            assert_eq!(
                conn.query_row(
                    "SELECT hex(encrypted_credentials),generation FROM oauth_accounts",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                )
                .unwrap(),
                ("1234".into(), 7)
            );
            assert_eq!(
                conn.query_row("SELECT enabled,locked FROM account_policy", [], |r| Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, bool>(1)?
                )))
                .unwrap(),
                (false, true)
            );
            assert_eq!(
                conn.query_row(
                    "SELECT hour,observed_at,used_percent FROM oauth_quota_history",
                    [],
                    |r| Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, f64>(2)?
                    ))
                )
                .unwrap(),
                (hour + 3000, hour + 3599, 42.0)
            );
            assert_eq!(
                conn.query_row("SELECT status FROM automatic_reset_attempts", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
                "unknown"
            );
            for table in [
                "account_subscriptions",
                "account_platform_credentials",
                "platform_working_keys",
                "platform_routes",
                "platform_maintenance",
                "platform_request_costs",
            ] {
                assert_eq!(
                    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                        .get::<_, i64>(0))
                        .unwrap(),
                    0,
                    "migration must not create configured accounts, credentials or balances"
                );
            }
            assert_eq!(
                conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "ok"
            );
            assert!(!conn
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .exists([])
                .unwrap());
        }
    }

    #[test]
    fn native_tools_migration_and_reupgrade_preserve_policy_credentials_and_bindings() {
        let conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..12] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 12).unwrap();
        let user = create_user(&conn, "synthetic").unwrap();
        let token = create_token(&conn, &[1; 32], user, "fixture", 1).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,generation,cooldown_until) VALUES('synthetic','active',X'1234',9999,0,7,2000)",[]).unwrap();
        conn.execute(
            "INSERT INTO account_policy(account_id,enabled,priority,locked) VALUES(1,0,10,1)",
            [],
        )
        .unwrap();
        init(&conn).unwrap();
        conn.execute(
            "INSERT INTO native_search_sessions VALUES(?1,zeroblob(32),1)",
            [user],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO native_feature_pauses VALUES(1,'images',7,2000,1,'quota')",
            [],
        )
        .unwrap();
        // The reviewed offline rollback retains additive tables, then migration
        // 013 can run again without losing backend ownership or cooldown.
        conn.execute_batch(crate::store::DROP_GUARD_COLUMNS)
            .unwrap();
        conn.execute_batch("ALTER TABLE access_tokens DROP COLUMN fast_mode; ALTER TABLE access_tokens DROP COLUMN disabled;").unwrap();
        conn.pragma_update(None, "user_version", 12).unwrap();
        init(&conn).unwrap();
        assert!(authenticate(&conn, &[1; 32], &token.secret)
            .unwrap()
            .is_some());
        assert_eq!(
            conn.query_row(
                "SELECT hex(encrypted_credentials),generation,cooldown_until FROM oauth_accounts",
                [],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?
                ))
            )
            .unwrap(),
            ("1234".into(), 7, 2000)
        );
        assert_eq!(
            conn.query_row("SELECT enabled,locked FROM account_policy", [], |r| Ok((
                r.get::<_, bool>(0)?,
                r.get::<_, bool>(1)?
            )))
            .unwrap(),
            (false, true)
        );
        for table in ["native_feature_pauses", "native_search_sessions"] {
            assert_eq!(
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                    .unwrap(),
                1
            );
        }
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
        assert!(!conn
            .prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap());
    }

    #[test]
    fn cooldown_recovery_migration_preserves_state_and_allows_reviewed_rollback() {
        let mut conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..10] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 10).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,generation,cooldown_until,cooldown_source) VALUES('fixture','active',X'1234',9999,0,7,2000,'upstream_reset')", []).unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        let state = conn.query_row("SELECT hex(encrypted_credentials),generation,cooldown_until,cooldown_source,cooldown_order FROM oauth_accounts", [], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?))).unwrap();
        assert_eq!(state, ("1234".into(), 7, 2000, "upstream_reset".into(), 0));
        let tx = conn.transaction().unwrap();
        tx.execute_batch(crate::store::DROP_GUARD_COLUMNS).unwrap();
        tx.execute_batch(
            "DROP TABLE account_routing_metadata; DROP TABLE automatic_reset_attempts; ALTER TABLE oauth_accounts DROP COLUMN cooldown_order; ALTER TABLE access_tokens DROP COLUMN fast_mode; ALTER TABLE access_tokens DROP COLUMN disabled; PRAGMA user_version=10;",
        )
        .unwrap();
        tx.commit().unwrap();
        init(&conn).unwrap();
        assert_eq!(
            crate::quota::blocked_until(&conn, 1, 1000).unwrap(),
            Some(2000)
        );
    }

    #[test]
    fn automatic_routing_migration_and_reviewed_reupgrade_preserve_attempts_and_policy() {
        let conn = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..11] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 11).unwrap();
        conn.execute(
            "INSERT INTO users(id,name,created_at) VALUES(1,'synthetic',0)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('synthetic','active',X'1234',9999,0)",[]).unwrap();
        conn.execute("INSERT INTO account_preferences(user_id,account_id,enabled,priority,switch_at) VALUES(1,1,0,255,20)",[]).unwrap();
        init(&conn).unwrap();
        conn.execute("INSERT INTO automatic_reset_attempts(cycle_digest,credit_digest,account_id,attempted_at,quota_snapshot,status) VALUES(zeroblob(32),zeroblob(32),1,0,'[]','unknown')",[]).unwrap();
        // Reviewed rollback keeps the additive tables; re-upgrade must not erase the guard.
        conn.execute_batch(crate::store::DROP_GUARD_COLUMNS)
            .unwrap();
        conn.execute_batch("ALTER TABLE access_tokens DROP COLUMN fast_mode; ALTER TABLE access_tokens DROP COLUMN disabled;").unwrap();
        conn.pragma_update(None, "user_version", 11).unwrap();
        init(&conn).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM automatic_reset_attempts WHERE status='unknown'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row(
                "SELECT enabled,priority,switch_at FROM account_preferences",
                [],
                |r| Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?
                ))
            )
            .unwrap(),
            (false, 255, 20)
        );
        assert_eq!(
            conn.query_row(
                "SELECT hex(encrypted_credentials) FROM oauth_accounts",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "1234"
        );
        assert_eq!(
            conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "ok"
        );
    }
    #[test]
    fn routing_migration_preserves_saved_numbers_credentials_and_preferences() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        for migration in &MIGRATIONS[..8] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 8).unwrap();
        conn.execute(
            "INSERT INTO users(id,name,created_at) VALUES(1,'fixture',0)",
            [],
        )
        .unwrap();
        for id in 1..=3 {
            conn.execute("INSERT INTO oauth_accounts(id,account_id,state,encrypted_credentials,expires_at,generation,created_at) VALUES(?1,?2,'active',X'1234',2000000000,7,0)",rusqlite::params![id,format!("synthetic-{id}")]).unwrap();
        }
        conn.execute("INSERT INTO account_policy VALUES(1,1,0,0),(2,1,10,1)", [])
            .unwrap();
        conn.execute("INSERT INTO account_preferences VALUES(1,1,0,-100)", [])
            .unwrap();
        init(&conn).unwrap();
        let preference = crate::account_preferences::effective(&conn, 1).unwrap();
        assert!(
            preference.enabled,
            "retired personal availability is ignored"
        );
        assert_eq!(
            conn.query_row(
                "SELECT priority FROM account_policy WHERE account_id=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT priority FROM account_policy WHERE account_id=2",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            10
        );
        assert!(
            crate::account_preferences::effective(&conn, 2)
                .unwrap()
                .locked
        );
        assert!(
            crate::account_preferences::effective(&conn, 3)
                .unwrap()
                .enabled
        );
        assert_eq!(
            conn.query_row(
                "SELECT hex(encrypted_credentials) FROM oauth_accounts WHERE id=1",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "1234"
        );
        assert_eq!(
            conn.query_row(
                "SELECT generation FROM oauth_accounts WHERE id=1",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            7
        );
        init(&conn).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, usize>(0))
                .unwrap(),
            SCHEMA_VERSION
        );
    }
    #[test]
    fn migration_adopts_legacy_database_without_losing_tokens() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        let user = create_user(&conn, "alice").unwrap();
        let token = create_token(&conn, &[1; 32], user, "laptop", 90).unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        assert_eq!(
            authenticate(&conn, &[1; 32], &token.secret)
                .unwrap()
                .unwrap()
                .0,
            user
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            MIGRATIONS.len() as i64
        );
        assert_eq!(
            conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn quota_migration_preserves_existing_oauth_catalog_and_tokens() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(MIGRATIONS[1]).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('fixture','active',X'1234',9999,1000)",[]).unwrap();
        conn.execute(
            "INSERT INTO oauth_models(account_id,model,display_name) VALUES(1,'gpt-test','Test')",
            [],
        )
        .unwrap();
        let user = create_user(&conn, "alice").unwrap();
        let token = create_token(&conn, &[1; 32], user, "test", 1).unwrap();
        init(&conn).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT hex(encrypted_credentials) FROM oauth_accounts",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            "1234"
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM oauth_models", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(authenticate(&conn, &[1; 32], &token.secret)
            .unwrap()
            .is_some());
        assert_eq!(
            crate::quota::summary(&conn, 1, 1000).unwrap().status,
            "unknown"
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            MIGRATIONS.len() as i64
        );
    }

    #[test]
    fn context_migration_preserves_quota_and_usage_and_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..3] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3).unwrap();
        conn.execute_batch("INSERT INTO users VALUES(1,'alice',0); INSERT INTO access_tokens(id,user_id,name,digest,created_at,expires_at) VALUES('fixture',1,'fixture',X'1234',0,99999); INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,cooldown_until) VALUES('fixture','active',X'5678',9999,0,1234); INSERT INTO oauth_quota_windows VALUES(1,'primary',75,300,2000,1000,1); INSERT INTO usage_events(at_utc,user_id,token_id,api_surface,model,status,input_tokens) VALUES(1000,1,'fixture','responses','gpt-test','completed',10);").unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            MIGRATIONS.len() as i64
        );
        assert_eq!(
            conn.query_row("SELECT cooldown_until FROM oauth_accounts", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            1234
        );
        assert_eq!(
            conn.query_row("SELECT used_percent FROM oauth_quota_windows", [], |row| {
                row.get::<_, f64>(0)
            })
            .unwrap(),
            75.0
        );
        assert_eq!(
            conn.query_row("SELECT input_tokens FROM usage_events", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            10
        );
        assert_eq!(
            conn.query_row(
                "SELECT hex(encrypted_credentials) FROM oauth_accounts",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            "5678"
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM context_bindings", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn migration_rolls_back_and_rejects_future_schema() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE VIEW access_tokens AS SELECT 1;")
            .unwrap();
        assert!(init(&conn).is_err());
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 0);
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        conn.pragma_update(None, "user_version", 99).unwrap();
        assert!(init(&conn).unwrap_err().to_string().contains("newer"));
    }

    #[test]
    fn health_migration_preserves_context_quota_credentials_and_usage() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..4] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute_batch("INSERT INTO users VALUES(1,'alice',0); INSERT INTO access_tokens(id,user_id,name,digest,created_at,expires_at) VALUES('fixture',1,'fixture',X'1234',0,99999); INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,cooldown_until) VALUES('fixture','active',X'5678',9999,0,1234); INSERT INTO oauth_quota_windows VALUES(1,'primary',75,300,2000,1000,1); INSERT INTO usage_events(at_utc,user_id,token_id,api_surface,model,status,input_tokens) VALUES(1000,1,'fixture','responses','gpt-test','completed',10); INSERT INTO context_bindings VALUES(1,zeroblob(32),1,90000);").unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        let preserved=conn.query_row("SELECT (SELECT hex(encrypted_credentials) FROM oauth_accounts),(SELECT cooldown_until FROM oauth_accounts),(SELECT used_percent FROM oauth_quota_windows),(SELECT input_tokens FROM usage_events),(SELECT expires_at FROM context_bindings)",[],|row|Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,f64>(2)?,row.get::<_,i64>(3)?,row.get::<_,i64>(4)?))).unwrap();
        assert_eq!(preserved, ("5678".into(), 1234, 75.0, 10, 90000));
        assert_eq!(crate::health::next(&conn).unwrap(), 1);
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, usize>(0))
                .unwrap(),
            MIGRATIONS.len()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn slow_database_job_does_not_block_runtime() {
        let db = Database::start(|| Ok(Connection::open_in_memory()?))
            .await
            .unwrap();
        let (started, wait_started) = oneshot::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let job = tokio::spawn(async move {
            db.call(move |_| {
                started.send(()).unwrap();
                wait_release.recv_timeout(Duration::from_secs(2))?;
                Ok(thread::current().name().unwrap().to_owned())
            })
            .await
            .unwrap()
        });
        wait_started.await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        release.send(()).unwrap();
        assert_eq!(job.await.unwrap(), "exrd-db");
    }

    #[test]
    fn metadata_migration_invalidates_id_only_catalog_without_losing_account_state() {
        let conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..5] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 5).unwrap();
        conn.execute_batch("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at,catalog_updated_at,generation,cooldown_until) VALUES('fixture','active',X'1234',9999,1000,1000,3,7000); INSERT INTO oauth_models VALUES(1,'gpt-test','Test'); INSERT INTO oauth_health VALUES(1,'responses',3,1,9000,'transport',1);").unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        let saved=conn.query_row("SELECT encrypted_credentials,generation,cooldown_until,catalog_updated_at FROM oauth_accounts",[],|row|Ok((row.get::<_,Vec<u8>>(0)?,row.get::<_,i64>(1)?,row.get::<_,i64>(2)?,row.get::<_,Option<i64>>(3)?))).unwrap();
        assert_eq!(saved, (vec![0x12, 0x34], 3, 7000, None));
        assert_eq!(
            conn.query_row("SELECT model,metadata FROM oauth_models", [], |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?
            )))
            .unwrap(),
            ("gpt-test".into(), None)
        );
        assert_eq!(
            conn.query_row("SELECT retry_at FROM oauth_health", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            9000
        );
    }

    #[tokio::test]
    async fn saturated_queue_rejects_jobs_without_executing_them() {
        let db = Database::start(|| Ok(Connection::open_in_memory()?))
            .await
            .unwrap();
        let (started, wait_started) = oneshot::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let busy = db.clone();
        let job = tokio::spawn(async move {
            busy.call(move |_| {
                started.send(()).unwrap();
                wait_release.recv_timeout(Duration::from_secs(2))?;
                Ok(())
            })
            .await
            .unwrap();
        });
        wait_started.await.unwrap();
        for _ in 0..QUEUE_CAPACITY {
            db.sender.try_send(Box::new(|_| {})).unwrap();
        }
        let result: Result<()> = db.call(|_| panic!("rejected job executed")).await;
        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<io::Error>()
                .unwrap()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        release.send(()).unwrap();
        job.await.unwrap();
        db.drain().await.unwrap();
        db.call(|_| Ok(())).await.unwrap();
    }
}
