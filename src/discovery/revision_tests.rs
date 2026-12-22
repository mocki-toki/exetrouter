//! Loopback only: a public release is merely a candidate until an existing
//! account returns a usable catalog for that revision.
use super::*;
use crate::{
    oauth,
    store::Database,
    upstream::{Config, Upstream},
};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use chrono::Utc;
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Backend {
    requests: Vec<String>,
    invalid: bool,
    status: Option<StatusCode>,
}

async fn models(
    State(state): State<Arc<Mutex<Backend>>>,
    headers: HeaderMap,
    Query(args): Query<BTreeMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["chatgpt-account-id"], "fixture");
    assert_eq!(headers["authorization"], "Bearer synthetic-access");
    assert_eq!(args.len(), 1);
    let version = &args["client_version"];
    let mut backend = state.lock().unwrap();
    backend.requests.push(version.clone());
    if let Some(status) = backend.status {
        return (status, Json(json!({"error":"untrusted-error-canary"})));
    }
    let base = version == CODEX_CLIENT_VERSION;
    if backend.invalid && !base {
        return (
            StatusCode::OK,
            Json(json!({"models":[{"slug":"incomplete","visibility":"list"}]})),
        );
    }
    let id = if base { "original" } else { "new-codex-canary" };
    let row = Registry::bundled().models["gpt-6.3-astra"]
        .metadata(id)
        .unwrap();
    (
        StatusCode::OK,
        Json(json!({"models":[row,{"visibility":"hide","slug":"not-visible"}]})),
    )
}

struct Fixture {
    dir: tempfile::TempDir,
    db: Database,
    upstream: Upstream,
    backend: Arc<Mutex<Backend>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("test.sqlite"))
            .await
            .unwrap();
        db.call(|conn| {
            oauth::save(
                conn,
                &oauth::Vault::new([7; 32]),
                "fixture",
                &oauth::Credentials {
                    access_token: "synthetic-access".into(),
                    refresh_token: "synthetic-refresh".into(),
                },
                Utc::now().timestamp() + 3600,
            )?;
            let mut registry = Registry::bundled();
            registry.codex.latest = Some("0.200.0".into());
            registry.codex.checked_at = Some(Utc::now().timestamp());
            registry.install(conn, true)
        })
        .await
        .unwrap();
        let backend = Arc::new(Mutex::new(Backend::default()));
        let server = Router::new()
            .route("/models", get(models))
            .with_state(backend.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
        let config = Config::new(base.clone(), base, true).unwrap();
        assert!(!config.production());
        let upstream = Upstream::new(db.clone(), [7; 32], config).unwrap();
        Self {
            dir,
            db,
            upstream,
            backend,
            task,
        }
    }

    async fn revision(&self) -> Revisions {
        self.db
            .call(|conn| Ok(Registry::read(conn)?.codex))
            .await
            .unwrap()
    }
    async fn expire(&self) {
        self.db
            .call(|conn| {
                conn.execute("UPDATE oauth_accounts SET catalog_updated_at=NULL", [])?;
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn promotes_only_validated_metadata_then_rolls_back_bad_catalogs_across_restart() {
    let f = Fixture::new().await;
    assert_eq!(f.upstream.models().await.unwrap()[0].id, "original");
    f.upstream.check_catalog_revision().await.unwrap();
    assert_eq!(f.revision().await.working, "0.200.0");
    assert_eq!(
        f.upstream.models().await.unwrap()[0].id,
        "original",
        "trial does not replace fresh inventory"
    );
    f.expire().await;
    let visible = f.upstream.models().await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, "new-codex-canary");
    assert!(
        !std::fs::read_to_string(f.dir.path().join("test.sqlite.catalog.json"))
            .unwrap()
            .contains("canary")
    );
    f.backend.lock().unwrap().invalid = true;
    f.expire().await;
    let db = Database::open_existing(f.dir.path().join("test.sqlite"))
        .await
        .unwrap();
    let restarted = Upstream::new(db.clone(), [7; 32], f.upstream.config.clone()).unwrap();
    assert_eq!(restarted.models().await.unwrap()[0].id, "original");
    let rollback = db
        .call(|conn| Ok(Registry::read(conn)?.codex))
        .await
        .unwrap();
    assert_eq!(rollback.working, CODEX_CLIENT_VERSION);
    assert!(rollback.retry_at.unwrap() > Utc::now().timestamp());
    restarted.check_catalog_revision().await.unwrap();
    assert_eq!(
        f.backend.lock().unwrap().requests,
        [
            CODEX_CLIENT_VERSION,
            "0.200.0",
            "0.200.0",
            "0.200.0",
            CODEX_CLIENT_VERSION
        ]
    );
}

#[tokio::test]
async fn incompatible_candidate_never_replaces_working_version_or_pauses_the_account() {
    let f = Fixture::new().await;
    f.backend.lock().unwrap().invalid = true;
    f.upstream.check_catalog_revision().await.unwrap();
    f.upstream.check_catalog_revision().await.unwrap();
    assert_eq!(f.revision().await.working, CODEX_CLIENT_VERSION);
    assert_eq!(f.upstream.models().await.unwrap()[0].id, "original");
    assert_eq!(
        f.backend.lock().unwrap().requests,
        ["0.200.0", CODEX_CLIENT_VERSION]
    );
}

#[tokio::test]
async fn auth_quota_and_operational_failures_never_retry_an_older_revision() {
    for status in [
        StatusCode::UNAUTHORIZED,
        StatusCode::FORBIDDEN,
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        let f = Fixture::new().await;
        f.upstream.check_catalog_revision().await.unwrap();
        f.backend.lock().unwrap().status = Some(status);
        assert!(f.upstream.models().await.is_err());
        assert_eq!(f.revision().await.working, "0.200.0");
        assert_eq!(f.backend.lock().unwrap().requests, ["0.200.0", "0.200.0"]);
    }
}

#[tokio::test]
async fn a_background_trial_cannot_refresh_credentials_or_use_a_paused_account() {
    let f = Fixture::new().await;
    for change in [
        "UPDATE oauth_accounts SET expires_at=1",
        "UPDATE oauth_accounts SET expires_at=9999999999,state='disabled'",
        "UPDATE oauth_accounts SET state='active';
         INSERT INTO oauth_health SELECT id,'catalog',generation,1,9999999999,'catalog',1 FROM oauth_accounts",
        "UPDATE oauth_health SET reason='catalog_transient'",
    ] {
        f.db.call(move |conn| {conn.execute_batch(change)?;Ok(())}).await.unwrap();
        f.upstream.check_catalog_revision().await.unwrap();
    }
    assert!(f.backend.lock().unwrap().requests.is_empty());
    assert_eq!(f.revision().await.working, CODEX_CLIENT_VERSION);
}

#[test]
fn candidates_are_fresh_canonical_stable_releases_only() {
    for invalid in [
        "1",
        "1.2",
        "1.02.3",
        "1.2.3-beta",
        "1.2.3+4",
        "v1.2.3",
        "1.2.3.4",
        "1.2.3?token",
    ] {
        assert!(version(invalid).is_none());
    }
    let mut revisions = Revisions {
        latest: Some("0.99.0".into()),
        checked_at: Some(100),
        ..Revisions::default()
    };
    assert!(revisions.candidate(101).is_none());
    revisions.latest = Some("1.0.0".into());
    assert!(revisions.candidate(99).is_none());
    assert!(revisions.candidate(100 + sources::VERSION_TTL).is_none());
    assert_eq!(revisions.candidate(101), Some("1.0.0"));
}
