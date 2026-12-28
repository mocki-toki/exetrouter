//! Single-owner in-process runtime for exr. No SSH or remote management daemon.
use crate::{
    oauth::{self, Vault},
    server,
    store::Database,
    upstream::{self, Upstream},
    ControlRequest, Result,
};
use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    net::SocketAddr,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::AsRawFd,
    },
    path::Path,
    sync::Arc,
};

pub(crate) struct Local {
    pub db: Database,
    pub upstream: Arc<Upstream>,
    pub key: Vec<u8>,
    pub vault: Vault,
    pub user: i64,
    pub address: SocketAddr,
    pub issuer: String,
    pub attached: bool,
    guard: Arc<crate::server_config::ModelGuard>,
    status: Option<server::LocalStatus>,
    _lock: std::sync::Mutex<Option<fs::File>>,
    shutdown: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<Result<()>>>>,
}
fn private_file(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("local state must be owned by you with private permissions".into());
    }
    Ok(())
}
fn key(path: &Path) -> Result<[u8; 32]> {
    if !path.exists() {
        let mut value = [0; 32];
        OsRng.fill_bytes(&mut value);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(&value)?;
        file.sync_all()?;
    }
    read_key(path)
}
fn read_key(path: &Path) -> Result<[u8; 32]> {
    private_file(path)?;
    fs::read(path)?
        .try_into()
        .map_err(|_| "local key must contain 32 bytes".into())
}

fn check_root(root: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("Standalone state directory must be owned by you with mode 700".into());
    }
    Ok(())
}

fn runtime_lock_busy(file: &fs::File, mode: libc::c_int) -> Result<bool> {
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) } == 0 {
            return Ok(false);
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock => return Ok(true),
            io::ErrorKind::Interrupted => continue,
            _ => return Err(error.into()),
        }
    }
}

/// A shared probe can briefly block an exclusive lock without an API owner.
async fn runtime_owner_present(file: &fs::File, serve: bool) -> Result<bool> {
    if !serve {
        return runtime_lock_busy(file, libc::LOCK_SH);
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        if !runtime_lock_busy(file, libc::LOCK_EX)? {
            return Ok(false);
        }
        if runtime_lock_busy(file, libc::LOCK_SH)? {
            return Ok(true);
        }
        runtime_lock_busy(file, libc::LOCK_UN)?;
        if tokio::time::Instant::now() >= deadline {
            return Err("Standalone runtime lock remained busy with readers".into());
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

fn guard_policy(root: &Path) -> Result<crate::server_config::ModelGuard> {
    let path = root.join("model-guard.json");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e.into()),
        Ok(_) => private_file(&path)?,
    }
    let policy = serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| "invalid standalone model-guard.json")?;
    crate::server_config::validate_guard(&policy)?;
    Ok(policy)
}

fn owner(conn: &rusqlite::Connection, initialize: bool) -> Result<i64> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM users WHERE id>0", [], |r| r.get(0))?;
    if count == 0 && initialize {
        return crate::create_user(conn, "standalone");
    }
    if count != 1 {
        return Err("Standalone requires its own single-owner state directory".into());
    }
    let (id, name): (i64, String) =
        conn.query_row("SELECT id,name FROM users WHERE id>0", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    if name != "standalone" {
        return Err("Standalone cannot reuse a managed server database".into());
    }
    Ok(id)
}

pub(crate) async fn reset_upstream(root: &Path) -> Result<Upstream> {
    check_root(root)?;
    let hmac = read_key(&root.join("hmac.key"))?;
    let oauth_key = read_key(&root.join("oauth.key"))?;
    if hmac == oauth_key {
        return Err("Local encryption keys must differ".into());
    }
    let path = root.join("state.sqlite");
    private_file(&path)?;
    let db = Database::open_existing(path).await?;
    db.call(|conn| owner(conn, false)).await?;
    Upstream::new(
        db,
        oauth_key,
        upstream::Config::new(upstream::BACKEND.into(), oauth::ISSUER.into(), false)?,
    )
}

impl Local {
    #[cfg(test)]
    pub async fn open(root: &Path, address: SocketAddr, serve: bool) -> Result<Arc<Self>> {
        Self::open_configured(root, address, serve, Default::default()).await
    }
    pub(crate) async fn open_configured(
        root: &Path,
        address: SocketAddr,
        serve: bool,
        capacity: crate::weekly_capacity::Policy,
    ) -> Result<Arc<Self>> {
        Self::open_with_capacity(
            root,
            address,
            serve,
            upstream::Config::new(upstream::BACKEND.into(), oauth::ISSUER.into(), false)?,
            capacity,
        )
        .await
    }
    #[cfg(test)]
    pub(crate) async fn open_with(
        root: &Path,
        address: SocketAddr,
        serve: bool,
        config: upstream::Config,
    ) -> Result<Arc<Self>> {
        Self::open_with_capacity(root, address, serve, config, Default::default()).await
    }
    async fn open_with_capacity(
        root: &Path,
        address: SocketAddr,
        serve: bool,
        config: upstream::Config,
        capacity: crate::weekly_capacity::Policy,
    ) -> Result<Arc<Self>> {
        if !address.ip().is_loopback() {
            return Err("Standalone API must listen on loopback".into());
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        check_root(root)?;
        let guard = guard_policy(root)?;
        let lock_path = root.join("runtime.lock");
        let endpoint = root.join("endpoint.json");
        let mut lock = None;
        let mut running = None;
        match fs::OpenOptions::new()
            .read(true)
            .write(serve)
            .create(serve)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&lock_path)
        {
            Err(error) if !serve && error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(file) => {
                private_file(&lock_path)?;
                if runtime_owner_present(&file, serve).await? {
                    let metadata = private_file(&endpoint).and_then(|_| Ok(fs::read(&endpoint)?));
                    // The owner could have stopped while the endpoint was read.
                    if runtime_owner_present(&file, serve).await? {
                        running = Some(
                            serde_json::from_slice::<Value>(&metadata?)
                                .map_err(|_| "Local endpoint metadata unavailable")?,
                        );
                    }
                }
                if serve && running.is_none() {
                    match fs::remove_file(&endpoint) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                    lock = Some(file);
                }
            }
        }
        let attached = serve && running.is_some();
        let hmac = key(&root.join("hmac.key"))?;
        let oauth_key = key(&root.join("oauth.key"))?;
        if hmac == oauth_key {
            return Err("Local encryption keys must differ".into());
        }
        let db_path = root.join("state.sqlite");
        if !db_path.exists() {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&db_path)?;
        }
        private_file(&db_path)?;
        let db = Database::open(db_path).await?;
        let user = db.call(|conn| owner(conn, true)).await?;
        let issuer = config.issuer.clone();
        let requested_address = address;
        let (address, capacity) = if let Some(metadata) = running {
            let address: SocketAddr = metadata["address"]
                .as_str()
                .ok_or("Local endpoint metadata unavailable")?
                .parse()?;
            if serve && requested_address.port() != 0 && requested_address != address {
                return Err(
                    "Stop the existing standalone API before changing its listen address".into(),
                );
            }
            if !address.ip().is_loopback() {
                return Err("Invalid local API endpoint".into());
            }
            let running_capacity = metadata
                .get("weekly_capacity")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            (address, running_capacity)
        } else {
            (address, capacity)
        };
        let upstream = Arc::new(Upstream::with_weekly_capacity(
            db.clone(),
            oauth_key,
            config,
            Arc::new(capacity.resolve()?),
        )?);
        let (address, shutdown, task, status) = if serve && !attached {
            let runtime = server::local_api(
                db.clone(),
                hmac.to_vec(),
                upstream.clone(),
                address,
                guard.clone(),
            )
            .await?;
            let temp = root.join(format!("endpoint-{}.tmp", rand::random::<u64>()));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.write_all(
                json!({"address":runtime.address.to_string(),"weekly_capacity":capacity})
                    .to_string()
                    .as_bytes(),
            )?;
            file.sync_all()?;
            fs::rename(&temp, &endpoint)?;
            (
                runtime.address,
                Some(runtime.shutdown),
                Some(runtime.task),
                Some(runtime.status),
            )
        } else {
            (address, None, None, None)
        };
        Ok(Arc::new(Self {
            db,
            upstream,
            vault: Vault::new(oauth_key),
            key: hmac.to_vec(),
            user,
            address,
            issuer,
            attached,
            guard: Arc::new(guard),
            status,
            _lock: std::sync::Mutex::new(lock),
            shutdown: std::sync::Mutex::new(shutdown),
            task: tokio::sync::Mutex::new(task),
        }))
    }
    pub async fn request(&self, request: ControlRequest) -> Result<Value> {
        if self.status.is_none()
            && matches!(
                &request,
                ControlRequest::Doctor
                    | ControlRequest::Limits
                    | ControlRequest::Models
                    | ControlRequest::Usage { .. }
                    | ControlRequest::UsageRange { .. }
            )
        {
            self.db.call(|conn| crate::discovery::follow(conn)).await?;
        }
        match request {
            ControlRequest::TokenModelGuard { enabled: Some(true), .. } if self.guard.models.is_empty() => {
                Err("Configure models in the standalone state directory's model-guard.json and restart the API before enabling Model Guard".into())
            }
            ControlRequest::Models => {
                Ok(json!({"object":"list","data":self.upstream.models().await?}))
            }
            ControlRequest::Doctor | ControlRequest::Limits => {
                let live = matches!(request, ControlRequest::Limits);
                let user = self.user;
                let guard = self.guard.clone();
                let capacity = self.upstream.weekly_capacity.clone();
                let limits = self
                    .status
                    .as_ref()
                    .map_or_else(|| server::local_limits(user), |status| status.limits(user));
                let mut report = self
                    .db
                    .call(move |conn| {
                        let now = chrono::Utc::now().timestamp();
                        let mut report = crate::doctor::snapshot(conn, &capacity, true, limits, now)?;
                        crate::model_guard::annotate(conn, &capacity, &guard, &mut report.quota_accounts, now)?;
                        Ok(report)
                    })
                    .await?;
                self.upstream
                    .account_metadata(&mut report, live, user)
                    .await;
                let mut value = serde_json::to_value(report)?;
                let key = self.key.clone();
                let capacity = self.upstream.weekly_capacity.clone();
                self.db
                    .call(move |conn| {
                        crate::account_preferences::annotate(conn, &capacity, &key, user, &mut value)?;
                        Ok(value)
                    })
                    .await
            }
            other => {
                let key = self.key.clone();
                let user = self.user;
                self.db
                    .call(move |conn| crate::control(conn, &key, user, other))
                    .await
            }
        }
    }
    pub async fn accounts(&self) -> Result<Value> {
        let vault = self.vault.clone();
        self.db.call(move |conn| {
            let mut values = Vec::new();
            for info in oauth::list(conn)? {
                let account = oauth::load(conn,&vault,info.id)?;
                let mut row = json!({"id":info.id,"email":oauth::token_email(&account.credentials.access_token).unwrap_or_else(||"Email unavailable".into()),"state":info.state});
                if let Some(subscription) = crate::subscription::snapshot(conn, info.id)? {
                    row["subscription"] = serde_json::to_value(subscription)?;
                }
                if let Some(platform) = crate::platform::snapshot(conn, info.id)? {
                    row["platform"] = serde_json::to_value(platform)?;
                }
                values.push(row);
            }
            Ok(json!(values))
        }).await
    }
    pub async fn disable(&self, id: i64) -> Result<Value> {
        self.db
            .call(move |conn| Ok(json!({"disabled":oauth::disable(conn,id)?})))
            .await
    }
    pub async fn begin_login(&self) -> Result<oauth::DeviceCode> {
        oauth::begin_device(&upstream::http_client()?, &self.issuer).await
    }
    pub async fn finish_login(
        &self,
        code: oauth::DeviceCode,
        expected: Option<i64>,
    ) -> Result<Value> {
        let expected = if let Some(id) = expected {
            let vault = self.vault.clone();
            Some(
                self.db
                    .call(move |conn| Ok(oauth::load(conn, &vault, id)?.info.account_id))
                    .await?,
            )
        } else {
            None
        };
        let (account, credentials, expires) =
            oauth::complete_device(&upstream::http_client()?, &self.issuer, code).await?;
        if expected.is_some_and(|expected| expected != account) {
            return Err("Reauthorization returned a different account".into());
        }
        let vault = self.vault.clone();
        let id = self
            .db
            .call(move |conn| oauth::save(conn, &vault, &account, &credentials, expires))
            .await?;
        Ok(json!({"account_id":id,"state":"active"}))
    }
    pub async fn stop(&self) -> Result<()> {
        if let Some(stop) = self
            .shutdown
            .lock()
            .map_err(|_| "Local shutdown lock failed")?
            .take()
        {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.lock().await.take() {
            task.await??;
        }
        self.db.drain().await?;
        self._lock
            .lock()
            .map_err(|_| "Local runtime lock failed")?
            .take();
        Ok(())
    }
}
impl Drop for Local {
    fn drop(&mut self) {
        if let Ok(shutdown) = self.shutdown.get_mut() {
            if let Some(stop) = shutdown.take() {
                let _ = stop.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock;
    use super::*;

    #[tokio::test]
    async fn startup_retries_a_passive_reader_instead_of_attaching() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("runtime.lock");
        let reader = fs::File::create(&path)?;
        let startup = fs::OpenOptions::new().read(true).write(true).open(path)?;
        assert!(!runtime_lock_busy(&reader, libc::LOCK_SH)?);
        let (owner_present, ()) = tokio::join!(runtime_owner_present(&startup, true), async {
            tokio::task::yield_now().await;
            drop(reader);
        });
        assert!(!owner_present?);
        let probe = fs::File::open(root.path().join("runtime.lock"))?;
        assert!(runtime_owner_present(&probe, false).await?);
        Ok(())
    }

    async fn probe_capacity_usd(local: &Local) -> Result<f64> {
        let capacity = local.upstream.weekly_capacity.clone();
        local
            .db
            .call(move |conn| capacity.probe_capacity_usd(conn, 42))
            .await
    }
    #[tokio::test]
    async fn attached_dashboard_tracks_catalog_publishes_without_a_second_worker() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let config = upstream::Config::new(
            "http://127.0.0.1:1".into(),
            "http://127.0.0.1:1".into(),
            true,
        )
        .unwrap();
        let address = "127.0.0.1:0".parse().unwrap();
        let policy = crate::weekly_capacity::Policy {
            plans: [(
                20,
                crate::weekly_capacity::Plan {
                    multiplier: 1.0,
                    api_equivalent_usd_per_week: Some(125.0),
                },
            )]
            .into(),
        };
        let owner = Local::open_with_capacity(root.path(), address, true, config.clone(), policy)
            .await
            .unwrap();
        let reader = Local::open_with(root.path(), address, true, config.clone())
            .await
            .unwrap();
        assert!(reader.attached);
        assert_eq!(probe_capacity_usd(&reader).await.unwrap(), 125.0);
        let passive = Local::open_with(root.path(), address, false, config.clone())
            .await
            .unwrap();
        assert!(passive.status.is_none() && !passive.attached);
        assert_eq!(probe_capacity_usd(&passive).await.unwrap(), 125.0);
        let before = reader.request(ControlRequest::Doctor).await.unwrap();
        let count = before["catalog"]["discovery"]["platform_contracts"]
            .as_u64()
            .unwrap();
        owner
            .db
            .call(|conn| {
                let mut registry = crate::discovery::Registry::read(conn)?;
                registry.models.insert(
                    "new-embedding".into(),
                    crate::discovery::Contract::Embeddings,
                );
                registry.install(conn, true)
            })
            .await
            .unwrap();
        let after = reader.request(ControlRequest::Doctor).await.unwrap();
        assert_eq!(
            after["catalog"]["discovery"]["platform_contracts"],
            count + 1
        );
        std::fs::write(root.path().join("state.sqlite.catalog.json"), b"invalid").unwrap();
        let retained = reader.request(ControlRequest::Doctor).await.unwrap();
        assert_eq!(
            retained["catalog"]["discovery"]["platform_contracts"],
            count + 1
        );
        reader.stop().await.unwrap();
        owner.stop().await.unwrap();
        let offline = Local::open_with(root.path(), address, false, config)
            .await
            .unwrap();
        assert_eq!(probe_capacity_usd(&offline).await.unwrap(), 100.0);
    }

    #[tokio::test]
    async fn standalone_recovers_abandoned_requests_only_when_starting_the_runtime_owner() {
        async fn pending(local: &Local) -> i64 {
            local
                .db
                .call(|conn| {
                    Ok(conn.query_row(
                        "SELECT COUNT(*) FROM usage_events WHERE status IN ('accepted','sent')",
                        [],
                        |r| r.get(0),
                    )?)
                })
                .await
                .unwrap()
        }
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        // No accounts or real upstream: this tests durable bookkeeping only.
        let config = upstream::Config::new(
            "http://127.0.0.1:1".into(),
            "http://127.0.0.1:1".into(),
            true,
        )
        .unwrap();
        let address = "127.0.0.1:0".parse().unwrap();
        let offline = Local::open_with(root.path(), address, false, config.clone())
            .await
            .unwrap();
        offline
            .request(ControlRequest::TokenCreate {
                name: "Synthetic client".into(),
                expires_days: Some(1),
            })
            .await
            .unwrap();
        offline.db.call(|conn| {
            for (id, status) in [("abandoned-accepted", "accepted"), ("abandoned-sent", "sent")] {
                conn.execute("INSERT INTO usage_events(at_utc,user_id,token_id,api_surface,model,status,request_id) SELECT strftime('%s','now')-86400,user_id,id,'responses','synthetic',?1,?2 FROM access_tokens", rusqlite::params![status,id])?;
            }
            Ok(())
        }).await.unwrap();
        assert_eq!(pending(&offline).await, 2);
        offline.stop().await.unwrap();
        drop(offline);

        let owner = Local::open_with(root.path(), address, true, config.clone())
            .await
            .unwrap();
        assert_eq!(pending(&owner).await, 0);
        owner.db.call(|conn| {
            let unknown: i64 = conn.query_row("SELECT COUNT(*) FROM usage_events WHERE status='aborted_unknown' AND input_tokens IS NULL AND output_tokens IS NULL", [], |r| r.get(0))?;
            assert_eq!(unknown, 2, "recovery must not invent zero usage");
            conn.execute("INSERT INTO usage_events(at_utc,user_id,token_id,api_surface,model,status,request_id) SELECT strftime('%s','now')-86400,user_id,id,'responses','synthetic','accepted','still-owned' FROM access_tokens", [])?;
            Ok(())
        }).await.unwrap();
        // A second dashboard or a passive doctor must not recover the owner's
        // durable admissions, even if their start time is old.
        for serve in [false, true] {
            let reader = Local::open_with(root.path(), address, serve, config.clone())
                .await
                .unwrap();
            reader.request(ControlRequest::Doctor).await.unwrap();
            assert_eq!(pending(&reader).await, 1);
            assert_eq!(reader.attached, serve);
            reader.stop().await.unwrap();
        }
        assert_eq!(pending(&owner).await, 1);
        owner.stop().await.unwrap();
        drop(owner);

        let restarted = Local::open_with(root.path(), address, true, config)
            .await
            .unwrap();
        assert_eq!(pending(&restarted).await, 0);
        restarted.stop().await.unwrap();
    }

    #[tokio::test]
    async fn standalone_guard_requires_private_mappings_before_opt_in() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let addr = "127.0.0.1:0".parse().unwrap();
        let url = "http://127.0.0.1:1".to_owned();
        let config = upstream::Config::new(url.clone(), url, true).unwrap();
        let offline = Local::open_with(root.path(), addr, false, config.clone())
            .await
            .unwrap();
        let issued = offline
            .request(ControlRequest::TokenCreate {
                name: "fixture".into(),
                expires_days: Some(1),
            })
            .await
            .unwrap();
        let enable = ControlRequest::TokenModelGuard {
            id: issued["token"]["id"].as_str().unwrap().into(),
            enabled: Some(true),
        };
        assert!(offline
            .request(enable.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("model-guard.json"));
        assert!(
            offline.request(ControlRequest::TokenList).await.unwrap()[0]["model_guard"].is_null()
        );
        drop(offline);
        let path = root.path().join("model-guard.json");
        fs::write(&path, r#"{"models":{"gpt-test":{"downgrades":[]}}}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(guard_policy(root.path()).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let owner = Local::open_with(root.path(), addr, false, config)
            .await
            .unwrap();
        owner.request(enable).await.unwrap();
        assert_eq!(
            owner.request(ControlRequest::TokenList).await.unwrap()[0]["model_guard"],
            true
        );
        owner.stop().await.unwrap();
    }

    #[tokio::test]
    async fn embedded_api_routes_without_ssh_and_preserves_accounts_and_usage() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mock = Arc::new(mock::Mock::default());
        mock.accounts.lock().unwrap().insert(
            "upstream-account".into(),
            mock::Account::new(
                "upstream-access",
                "upstream-refresh",
                &["gpt-test", "gpt-6.3-astra"],
            ),
        );
        let app = mock::router(mock);
        let upstream_task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = upstream::Config::new(url.clone(), url, true).unwrap();
        let local = Local::open_with(
            root.path(),
            "127.0.0.1:0".parse().unwrap(),
            true,
            config.clone(),
        )
        .await
        .unwrap();
        let vault = local.vault.clone();
        local
            .db
            .call(move |conn| {
                oauth::save(
                    conn,
                    &vault,
                    "upstream-account",
                    &oauth::Credentials {
                        access_token: "upstream-access".into(),
                        refresh_token: "upstream-refresh".into(),
                    },
                    chrono::Utc::now().timestamp() + 3600,
                )
            })
            .await
            .unwrap();
        let token = local
            .request(ControlRequest::TokenCreate {
                name: "fixture".into(),
                expires_days: Some(1),
            })
            .await
            .unwrap();
        let secret = token["secret"].as_str().unwrap();
        let api = format!("http://{}", local.address);
        let client = reqwest::Client::new();
        let doctor = local.request(ControlRequest::Doctor).await.unwrap();
        for kind in ["generations", "websockets"] {
            assert_eq!(doctor["limits"][kind]["per_user_limit"], 12);
            assert_eq!(doctor["limits"][kind]["global_limit"], 64);
        }
        assert_eq!(
            client
                .get(format!("{api}/v1/models"))
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert!(local.request(ControlRequest::Models).await.unwrap()["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "gpt-test"));
        let response = client
            .post(format!("{api}/v1/responses"))
            .bearer_auth(secret)
            .json(&json!({"model":"gpt-test","input":"Synthetic local test"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(response
            .text()
            .await
            .unwrap()
            .contains("EXETROUTER_SMOKE_OK"));
        let usage = local
            .request(ControlRequest::Usage {
                period: "day".into(),
                by: None,
                timezone: Some("UTC".into()),
            })
            .await
            .unwrap();
        assert_eq!(usage["rows"][0]["requests"], 1);
        assert_eq!(local.accounts().await.unwrap().as_array().unwrap().len(), 1);
        let attached = Local::open_with(
            root.path(),
            "127.0.0.1:0".parse().unwrap(),
            true,
            config.clone(),
        )
        .await
        .unwrap();
        assert_eq!(attached.address, local.address);
        attached.stop().await.unwrap();
        assert_eq!(
            client
                .get(format!("{api}/healthz"))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
        drop(attached);
        local.stop().await.unwrap();
        drop(local);
        let path = root.path().join("model-guard.json");
        fs::write(&path, r#"{"models":{"gpt-6.3-astra":{"downgrades":[]}}}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let reopened = Local::open_with(root.path(), "127.0.0.1:0".parse().unwrap(), true, config)
            .await
            .unwrap();
        reopened
            .request(ControlRequest::TokenModelGuard {
                id: token["token"]["id"].as_str().unwrap().into(),
                enabled: Some(true),
            })
            .await
            .unwrap();
        for (model, status) in [("gpt-6.3-astra", 403), ("gpt-test", 200)] {
            let response = client
                .post(format!("http://{}/v1/responses", reopened.address))
                .bearer_auth(secret)
                .json(&json!({"model":model,"input":"synthetic"}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            if status == 403 {
                assert_eq!(
                    response.json::<Value>().await.unwrap()["error"]["code"],
                    "model_guard_session_required"
                );
            }
        }
        assert_eq!(
            reopened.accounts().await.unwrap().as_array().unwrap().len(),
            1
        );
        assert_eq!(
            reopened
                .request(ControlRequest::TokenList)
                .await
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            reopened
                .db
                .call(|conn| Ok(conn.query_row(
                    "SELECT COUNT(*) FROM ssh_identities",
                    [],
                    |r| r.get::<_, i64>(0)
                )?))
                .await
                .unwrap()
                == 0
        );
        reopened.stop().await.unwrap();
        upstream_task.abort();
    }
    #[tokio::test]
    async fn standalone_refuses_exposed_or_shared_state() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            Local::open(root.path(), "0.0.0.0:8787".parse().unwrap(), false)
                .await
                .is_err()
        );
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            Local::open(root.path(), "127.0.0.1:0".parse().unwrap(), false)
                .await
                .is_err()
        );
    }
}

#[cfg(test)]
#[path = "../tests/support/mock.rs"]
mod mock;
