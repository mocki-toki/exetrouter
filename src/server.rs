use crate::{
    authenticate, control, record_usage, resolve_ssh_identity, store::Database, ControlRequest,
    Result, UsageEvent,
};
use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    future::Future,
    io,
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener, UnixStream},
    sync::{watch, Semaphore},
    task::JoinSet,
};
use tokio_util::task::TaskTracker;

mod continuation;
mod encoding;
mod limits;
mod mcp;
mod native;
mod output;
pub use limits::Snapshot as LimitSnapshot;
mod transport;

pub struct ServeConfig {
    /// Production runtimes enable maintenance; isolated protocol fixtures can
    /// drive metadata/reset ticks explicitly without background OAuth races.
    pub account_maintenance: bool,
    pub gateway_uid: u32,
    pub listen: SocketAddr,
    pub socket: PathBuf,
    pub upstream: Option<Arc<crate::upstream::Upstream>>,
    /// Diagnostics still need the configured plan table when OAuth is unavailable.
    pub weekly_capacity: Arc<crate::weekly_capacity::Table>,
    pub generations_per_user: usize,
    pub websockets_per_user: usize,
    pub websockets_global: usize,
    pub fast_mode: bool,
    pub model_guard: crate::server_config::ModelGuard,
}

const CONTROL_LIMIT: u64 = 32_768;
/// A full 90-day ten-minute history must fit equally over SSH and standalone.
/// Requests, queues and concurrent management operations retain their own bounds.
pub const CONTROL_REPLY_LIMIT: usize = 8_388_608;
pub const DEFAULT_PER_USER_LIMIT: usize = 12;
pub const MAX_GENERATIONS_PER_USER: u16 = 100;
pub const DEFAULT_WEBSOCKETS_GLOBAL: usize = limits::GLOBAL_LIMIT;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);

struct AppState {
    weekly_capacity: Arc<crate::weekly_capacity::Table>,
    guard: transport::guard::Registry,
    db: Database,
    key: Arc<[u8]>,
    gateway_uid: u32,
    http_slots: Arc<Semaphore>,
    decode_slots: Arc<Semaphore>,
    continuation_bytes: Arc<Semaphore>,
    native_slots: Arc<Semaphore>,
    mcp: mcp::McpState,
    generation_slots: limits::Slots,
    websocket_slots: limits::Slots,
    fast_mode: bool,
    upstream: Option<Arc<crate::upstream::Upstream>>,
    jobs: TaskTracker,
    stopped: watch::Receiver<bool>,
}

#[derive(Clone)]
struct Identity {
    traffic_session: Option<String>,
    application: &'static str,
    guard_hint: Option<String>,
    observe_account: bool,
    user_id: i64,
    token_id: String,
    bearer: String,
    cache_hint: Option<String>,
    thread_hint: Option<String>,
    turn_state: Option<HeaderValue>,
    lite_mode: Option<HeaderValue>,
    replay_ticket: Option<HeaderValue>,
    replay_chat: Option<HeaderValue>,
}

#[derive(Clone)]
struct RequestId(String);

impl RequestId {
    fn new() -> Self {
        let mut bytes = [0; 16];
        OsRng.fill_bytes(&mut bytes);
        Self(hex::encode(bytes))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayMessage {
    pub identity: String,
    pub request: ControlRequest,
}

struct SocketGuard {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl SocketGuard {
    fn bind(path: PathBuf) -> Result<(UnixListener, Self)> {
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                return Err(
                    "control socket path already exists; inspect it before restarting".into(),
                )
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let listener = UnixListener::bind(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        let guard = Self {
            path,
            device: meta.dev(),
            inode: meta.ino(),
        };
        fs::set_permissions(&guard.path, fs::Permissions::from_mode(0o660))?;
        Ok((listener, guard))
    }

    fn cleanup(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.path) {
            Ok(meta)
                if meta.file_type().is_socket()
                    && meta.dev() == self.device
                    && meta.ino() == self.inode =>
            {
                fs::remove_file(&self.path)
            }
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if self.cleanup().is_err() {
            tracing::error!(event = "socket_cleanup_failed");
        }
    }
}

/// Also checked by exrd before it opens the database and saves routing policy.
pub fn validate_websocket_limits(per_user: usize, global: usize) -> Result<()> {
    if !(1..=Semaphore::MAX_PERMITS).contains(&global) {
        return Err(format!(
            "--websockets-global must be between 1 and {}",
            Semaphore::MAX_PERMITS
        )
        .into());
    }
    if !(1..=global).contains(&per_user) {
        return Err(format!(
            "--websockets-per-user must be between 1 and {global} (--websockets-global)"
        )
        .into());
    }
    Ok(())
}

/// The caller installs signal handlers before entering this function.
pub async fn serve(
    db: Database,
    key: Vec<u8>,
    config: ServeConfig,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    serve_on(listener, db, key, config, shutdown).await
}

/// Keep an ephemeral port reserved between discovery and startup.
pub async fn serve_on(
    listener: TcpListener,
    db: Database,
    key: Vec<u8>,
    config: ServeConfig,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<()> {
    crate::server_config::validate_guard(&config.model_guard)?;
    let actual_address = listener.local_addr()?;
    if config.listen.ip() != actual_address.ip()
        || (config.listen.port() != 0 && config.listen.port() != actual_address.port())
    {
        return Err("listener does not match the configured address".into());
    }
    if !(1..=usize::from(MAX_GENERATIONS_PER_USER)).contains(&config.generations_per_user) {
        return Err("per-user generation limit must be between 1 and 100".into());
    }
    validate_websocket_limits(config.websockets_per_user, config.websockets_global)?;
    let (stop, stopped) = watch::channel(false);
    let jobs = TaskTracker::new();
    let state = Arc::new(AppState {
        weekly_capacity: config
            .upstream
            .as_ref()
            .map(|upstream| upstream.weekly_capacity.clone())
            .unwrap_or(config.weekly_capacity),
        db,
        key: key.into(),
        gateway_uid: config.gateway_uid,
        http_slots: Arc::new(Semaphore::new(128)),
        decode_slots: Arc::new(Semaphore::new(4)),
        continuation_bytes: Arc::new(Semaphore::new(continuation::TOTAL_BYTES)),
        native_slots: Arc::new(Semaphore::new(4)),
        guard: transport::guard::Registry::new(config.model_guard),
        mcp: mcp::McpState::new(config.generations_per_user.min(limits::GLOBAL_LIMIT)),
        generation_slots: limits::Slots::with_global_limit(
            config.generations_per_user,
            config.generations_per_user.max(limits::GLOBAL_LIMIT),
        ),
        websocket_slots: limits::Slots::with_global_limit(
            config.websockets_per_user,
            config.websockets_global,
        ),
        fast_mode: config.fast_mode,
        upstream: config.upstream,
        jobs: jobs.clone(),
        stopped: stopped.clone(),
    });
    let shutdown_db = state.db.clone();
    let (control_listener, socket_guard) = SocketGuard::bind(config.socket)?;
    let recovered = state
        .db
        .call(|conn| {
            crate::affinity::prune_transfers(conn)?;
            crate::usage::recover_requests(conn)
        })
        .await?;
    if recovered > 0 {
        tracing::warn!(event = "requests_recovered", count = recovered);
    }
    let mut tasks = JoinSet::new();
    if let Some(upstream) = state
        .upstream
        .clone()
        .filter(|_| config.account_maintenance)
    {
        let worker_stop = stopped.clone();
        tasks.spawn(async move {
            upstream.maintain_accounts(worker_stop).await;
            Ok(())
        });
    }
    let http_stop = stopped.clone();
    let app = router(state.clone());
    tasks.spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(wait_for_stop(http_stop))
            .await
            .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { err.into() })
    });
    tasks.spawn(control_loop(control_listener, state, stopped));
    tracing::info!(event = "server_started", listen = %actual_address);
    tokio::pin!(shutdown);
    let first_result = tokio::select! {
        _ = &mut shutdown => Ok(()),
        result = tasks.join_next() => task_result(result.expect("server tasks exist")),
    };
    let _ = stop.send(true);
    let drained = tokio::time::timeout(SHUTDOWN_TIMEOUT, async {
        while let Some(result) = tasks.join_next().await {
            task_result(result)?;
        }
        jobs.close();
        jobs.wait().await;
        shutdown_db.drain().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })
    .await;
    if drained.is_err() {
        tracing::warn!(event = "shutdown_deadline_exceeded");
    }
    // Also abort siblings if one failed while draining.
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    socket_guard.cleanup()?;
    tracing::info!(event = "server_stopped");
    first_result?;
    drained.map_err(|_| "server shutdown timed out")??;
    Ok(())
}

pub(crate) struct LocalStatus(Arc<AppState>);
impl LocalStatus {
    pub(crate) fn limits(&self, user: i64) -> crate::doctor::LimitsReport {
        crate::doctor::LimitsReport {
            generations: self.0.generation_slots.snapshot(user),
            websockets: self.0.websocket_slots.snapshot(user),
        }
    }
}
pub(crate) struct LocalApi {
    pub address: SocketAddr,
    pub shutdown: tokio::sync::oneshot::Sender<()>,
    pub task: tokio::task::JoinHandle<Result<()>>,
    pub status: LocalStatus,
}

/// The standalone owner uses the API router in-process, without a control socket.
pub(crate) async fn local_api(
    db: Database,
    key: Vec<u8>,
    upstream: Arc<crate::upstream::Upstream>,
    address: SocketAddr,
    model_guard: crate::server_config::ModelGuard,
) -> Result<LocalApi> {
    let listener = TcpListener::bind(address).await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = watch::channel(false);
    let jobs = TaskTracker::new();
    let state = Arc::new(AppState {
        weekly_capacity: upstream.weekly_capacity.clone(),
        db: db.clone(),
        key: key.into(),
        gateway_uid: unsafe { libc::geteuid() },
        http_slots: Arc::new(Semaphore::new(128)),
        decode_slots: Arc::new(Semaphore::new(4)),
        continuation_bytes: Arc::new(Semaphore::new(continuation::TOTAL_BYTES)),
        native_slots: Arc::new(Semaphore::new(4)),
        guard: transport::guard::Registry::new(model_guard),
        mcp: mcp::McpState::new(DEFAULT_PER_USER_LIMIT),
        generation_slots: limits::Slots::new(DEFAULT_PER_USER_LIMIT),
        websocket_slots: limits::Slots::new(DEFAULT_PER_USER_LIMIT),
        fast_mode: false,
        upstream: Some(upstream.clone()),
        jobs: jobs.clone(),
        stopped: stopped.clone(),
    });
    db.call(|conn| {
        crate::affinity::prune_transfers(conn)?;
        crate::usage::recover_requests(conn)
    })
    .await?;
    let status = LocalStatus(state.clone());
    let (shutdown, signal) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let worker_stop = stopped.clone();
        let mut worker = tokio::spawn(async move { upstream.maintain_accounts(worker_stop).await });
        let app = router(state);
        let serving = std::future::IntoFuture::into_future(
            axum::serve(listener, app).with_graceful_shutdown(wait_for_stop(stopped)),
        );
        tokio::pin!(serving);
        let result: Result<()> = tokio::select! {
            result = &mut serving => result.map_err(Into::into),
            _ = signal => {
                let _=stop.send(true);
                match tokio::time::timeout(SHUTDOWN_TIMEOUT,&mut serving).await {
                    Ok(result)=>result.map_err(Into::into),
                    Err(_)=>Err("Standalone shutdown timed out".into()),
                }
            }
        };
        let _ = stop.send(true);
        match tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut worker).await {
            Ok(result) => result?,
            Err(_) => {
                // A persisted submitted claim makes an interrupted POST uncertain,
                // never retryable. Do not leave a detached maintenance task alive.
                worker.abort();
                let _ = worker.await;
                return Err("Standalone account maintenance shutdown timed out".into());
            }
        }
        result?;
        jobs.close();
        tokio::time::timeout(SHUTDOWN_TIMEOUT, jobs.wait())
            .await
            .map_err(|_| "Standalone requests did not drain")?;
        db.drain().await?;
        Ok(())
    });
    Ok(LocalApi {
        address,
        shutdown,
        task,
        status,
    })
}
pub(crate) fn local_limits(user: i64) -> crate::doctor::LimitsReport {
    crate::doctor::LimitsReport {
        generations: limits::Slots::new(DEFAULT_PER_USER_LIMIT).snapshot(user),
        websockets: limits::Slots::new(DEFAULT_PER_USER_LIMIT).snapshot(user),
    }
}

fn task_result(result: std::result::Result<Result<()>, tokio::task::JoinError>) -> Result<()> {
    result??;
    Ok(())
}

async fn wait_for_stop(mut stopped: watch::Receiver<bool>) {
    while !*stopped.borrow() {
        if stopped.changed().await.is_err() {
            break;
        }
    }
}

async fn control_loop(
    listener: UnixListener,
    state: Arc<AppState>,
    mut stopped: watch::Receiver<bool>,
) -> Result<()> {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stopped.changed() => break,
            Some(result) = clients.join_next(), if !clients.is_empty() => {
                if result.is_err() { tracing::error!(event = "control_task_failed"); }
            }
            accepted = listener.accept(), if clients.len() < 32 => {
                let (stream, _) = accepted?;
                let state = state.clone();
                clients.spawn(async move {
                    let request_id = RequestId::new();
                    if handle_control(stream, state, request_id.clone()).await.is_err() {
                        tracing::warn!(event = "control_transport_failed", request_id = %request_id.0);
                    }
                });
            }
        }
    }
    drop(listener);
    while let Some(result) = clients.join_next().await {
        if result.is_err() {
            tracing::error!(event = "control_task_failed");
        }
    }
    Ok(())
}

async fn handle_control(
    mut stream: UnixStream,
    state: Arc<AppState>,
    request_id: RequestId,
) -> Result<()> {
    if stream.peer_cred()?.uid() != state.gateway_uid {
        return Err("unauthorized control peer".into());
    }
    let result = process_control(&mut stream, state).await;
    let reply = match result {
        Ok(value) => json!({"ok":true,"result":value,"request_id":request_id.0}),
        Err(err) => {
            tracing::warn!(event = "control_request_failed", code = err.code, request_id = %request_id.0);
            json!({"ok":false,"error":err.message,"code":err.code,"request_id":request_id.0})
        }
    };
    let mut bytes = serde_json::to_vec(&reply)?;
    if bytes.len() > CONTROL_REPLY_LIMIT {
        tracing::warn!(event = "control_reply_too_large", request_id = %request_id.0);
        bytes = serde_json::to_vec(
            &json!({"ok":false,"error":"control reply too large","code":"reply_too_large","request_id":request_id.0}),
        )?;
    }
    tokio::time::timeout(IO_TIMEOUT, stream.write_all(&bytes)).await??;
    Ok(())
}

struct ControlError {
    code: &'static str,
    message: String,
}

async fn process_control(
    stream: &mut UnixStream,
    state: Arc<AppState>,
) -> std::result::Result<Value, ControlError> {
    let invalid = |code, message: &str| ControlError {
        code,
        message: message.to_owned(),
    };
    let mut input = Vec::new();
    tokio::time::timeout(
        IO_TIMEOUT,
        stream.take(CONTROL_LIMIT + 1).read_to_end(&mut input),
    )
    .await
    .map_err(|_| invalid("request_timeout", "control read timed out"))?
    .map_err(|_| invalid("invalid_request", "control read failed"))?;
    if input.len() as u64 > CONTROL_LIMIT {
        return Err(invalid("request_too_large", "control request too large"));
    }
    // Parser messages can contain request data; never return or log them.
    let frame: GatewayMessage = serde_json::from_slice(&input)
        .map_err(|_| invalid("invalid_request", "invalid control request"))?;
    let key = state.key.clone();
    let models = matches!(frame.request, ControlRequest::Models);
    let doctor = matches!(
        frame.request,
        ControlRequest::Doctor | ControlRequest::Limits
    );
    let live_limits = matches!(frame.request, ControlRequest::Limits);
    let guard_configured = !state.guard.policy.models.is_empty();
    let (user_id, result) = state
        .db
        .call(move |conn| {
            let user_id = resolve_ssh_identity(conn, &frame.identity)?
                .ok_or("SSH identity revoked or unknown")?;
            if !guard_configured
                && matches!(
                    frame.request,
                    ControlRequest::TokenModelGuard {
                        enabled: Some(true),
                        ..
                    }
                )
            {
                return Err(
                    "The operator must configure model_guard.models before enabling Model Guard"
                        .into(),
                );
            }
            Ok((
                user_id,
                if doctor {
                    Value::Null
                } else {
                    control(conn, &key, user_id, frame.request.clone())?
                },
            ))
        })
        .await
        .map_err(|err| ControlError {
            code: "control_failed",
            message: err.to_string(),
        })?;
    if doctor {
        let configured = state.upstream.is_some();
        let limits = crate::doctor::LimitsReport {
            generations: state.generation_slots.snapshot(user_id),
            websockets: state.websocket_slots.snapshot(user_id),
        };
        let app = state.clone();
        let mut report = state
            .db
            .call(move |conn| {
                let now = chrono::Utc::now().timestamp();
                let mut report =
                    crate::doctor::snapshot(conn, &app.weekly_capacity, configured, limits, now)?;
                crate::model_guard::annotate(
                    conn,
                    &app.weekly_capacity,
                    &app.guard.policy,
                    &mut report.quota_accounts,
                    now,
                )?;
                Ok(report)
            })
            .await
            .map_err(|_| invalid("storage_unavailable", "server diagnostics unavailable"))?;
        if let Some(upstream) = &state.upstream {
            upstream
                .account_metadata(&mut report, live_limits, user_id)
                .await;
        }
        let mut value = serde_json::to_value(report)
            .map_err(|_| invalid("storage_unavailable", "server diagnostics unavailable"))?;
        let key = state.key.clone();
        let capacity = state.weekly_capacity.clone();
        value = state
            .db
            .call(move |conn| {
                crate::account_preferences::annotate(conn, &capacity, &key, user_id, &mut value)?;
                Ok(value)
            })
            .await
            .map_err(|_| invalid("storage_unavailable", "account preferences unavailable"))?;
        return Ok(value);
    }
    if models {
        if let Some(upstream) = &state.upstream {
            let models = upstream
                .models()
                .await
                .map_err(|_| invalid("upstream_unavailable", "model discovery unavailable"))?;
            return Ok(json!({"object":"list","data":models}));
        }
    }
    Ok(result)
}

fn router(state: Arc<AppState>) -> Router {
    let models = Router::new()
        .route("/v1/models", get(models))
        .route("/v1/models/codex", get(codex_models))
        .route("/v1/models/opencode-v1", get(opencode_v1_models))
        .route("/v1/models/opencode-v2", get(opencode_v2_models))
        .route("/v1/responses", get(transport::websocket).post(responses))
        .route("/v1/responses/compact", post(compact))
        .route(
            "/v1/responses/replay",
            post(transport::replay_ticket).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/embeddings", post(embeddings))
        .route("/v1/images/generations", post(native::generate))
        .route("/v1/images/edits", post(native::edit))
        .route("/v1/alpha/search", post(native::search))
        .route(
            "/mcp",
            post(mcp::post)
                .get(mcp::not_allowed)
                .delete(mcp::not_allowed),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    Router::new()
        .merge(models)
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            observe_request,
        ))
        .with_state(state)
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error":{"type":code,"message":message}})),
    )
        .into_response()
}

async fn observe_request(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let id = RequestId::new();
    request.extensions_mut().insert(id.clone());
    let start = Instant::now();
    let mut response = match state.http_slots.clone().try_acquire_owned() {
        Ok(_permit) => next.run(request).await,
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_busy",
            "too many active requests",
        ),
    };
    response.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&id.0).expect("hex ID"),
    );
    tracing::info!(event = "http_request", request_id = %id.0, status = response.status().as_u16(), duration_ms = start.elapsed().as_millis() as u64);
    response
}

async fn authorize(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let bearer = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned);
    let Some(bearer) = bearer else {
        return error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "missing bearer token",
        );
    };
    let key = state.key.clone();
    let authenticating = bearer.clone();
    match state
        .db
        .call(move |conn| authenticate(conn, &key, &authenticating))
        .await
    {
        Ok(Some((user_id, token_id))) => {
            let cache_hint = [
                "session_id",
                "session-id",
                "x-session-id",
                "x-session-affinity",
            ]
            .iter()
            .find_map(|name| {
                request
                    .headers()
                    .get(*name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned)
            });
            let thread_hint = request
                .headers()
                .get("thread-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let turn_state = request.headers().get("x-codex-turn-state").cloned();
            let observe_account = request
                .headers()
                .get("x-exetrouter-observe-account")
                .is_some_and(|value| value == "true");
            let lite_mode = request
                .headers()
                .get("x-openai-internal-codex-responses-lite")
                .cloned();
            let replay_ticket = request.headers().get("x-exetrouter-replay-ticket").cloned();
            let replay_chat = request.headers().get("x-exetrouter-replay-chat").cloned();
            let guard_hint = request
                .headers()
                .get("x-exetrouter-session")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let agent = request
                .headers()
                .get("user-agent")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            let application = match agent
                .split(['/', ' '])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "codex_cli_rs" | "codex" => "codex",
                "opencode" => "opencode",
                "openai" => "openai-sdk",
                _ => "other",
            };
            let traffic_session = guard_hint
                .as_ref()
                .or(thread_hint.as_ref())
                .or(cache_hint.as_ref())
                .map(|hint| {
                    use hmac::{Hmac, Mac};
                    let mut mac =
                        Hmac::<sha2::Sha256>::new_from_slice(&state.key).expect("HMAC key");
                    mac.update(b"exetrouter-traffic-v1\0");
                    mac.update(&user_id.to_be_bytes());
                    mac.update(hint.as_bytes());
                    hex::encode(&mac.finalize().into_bytes()[..8])
                });
            request.extensions_mut().insert(Identity {
                traffic_session: traffic_session.clone(),
                application,
                guard_hint,
                observe_account,
                user_id,
                token_id,
                bearer,
                cache_hint,
                thread_hint,
                turn_state,
                lite_mode,
                replay_ticket,
                replay_chat,
            });
            if request.method() != axum::http::Method::POST {
                return match encoding::prepare(&state, request).await {
                    Ok(request) => next.run(request).await,
                    Err(e) => e.into_response(),
                };
            }
            use futures_util::StreamExt;
            let meter = crate::traffic::Meter::new(state.db.clone(), application, traffic_session);
            let input = meter.clone();
            let request = request.map(|body| {
                axum::body::Body::from_stream(body.into_data_stream().inspect(move |chunk| {
                    if let Ok(b) = chunk {
                        input.update(|c| c.client_encoded += b.len());
                    }
                }))
            });
            let request = match encoding::prepare(&state, request).await {
                Ok(request) => request,
                Err(rejection) => return rejection.into_response(),
            };
            let decoded = meter.clone();
            let request = request.map(|body| {
                axum::body::Body::from_stream(body.into_data_stream().inspect(move |chunk| {
                    if let Ok(b) = chunk {
                        decoded.update(|c| c.client_in += b.len());
                    }
                }))
            });
            let response = crate::traffic::ACTIVE
                .scope(meter.clone(), next.run(request))
                .await;
            response.map(|body| {
                axum::body::Body::from_stream(body.into_data_stream().inspect(move |chunk| {
                    if let Ok(b) = chunk {
                        meter.update(|c| c.client_out += b.len());
                    }
                }))
            })
        }
        Ok(None) => error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "invalid bearer token",
        ),
        Err(_) => {
            let id = request
                .extensions()
                .get::<RequestId>()
                .expect("request middleware");
            tracing::error!(event = "authentication_storage_failed", request_id = %id.0);
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_unavailable",
                "authentication storage unavailable",
            )
        }
    }
}

async fn models(State(state): State<Arc<AppState>>) -> Response {
    match &state.upstream {
        Some(upstream) => match upstream.models().await {
            Ok(models) => Json(json!({"object":"list","data":models})).into_response(),
            Err(_) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
                "model discovery unavailable",
            ),
        },
        None => Json(json!({"object":"list","data":[]})).into_response(),
    }
}

async fn client_models(state: Arc<AppState>, format: &str) -> Response {
    let Some(upstream) = &state.upstream else {
        return unavailable_get().await;
    };
    let result = match upstream.models().await {
        Ok(models) => match format {
            "codex" => crate::catalog::codex(&models),
            "opencode-v1" => crate::catalog::opencode_v1(&models),
            _ => crate::catalog::opencode_v2(&models),
        },
        Err(err) => Err(err),
    };
    match result {
        Ok(value) => Json(value).into_response(),
        Err(_) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "model_metadata_unavailable",
            "authoritative model metadata unavailable",
        ),
    }
}
async fn codex_models(State(state): State<Arc<AppState>>) -> Response {
    client_models(state, "codex").await
}
async fn opencode_v1_models(State(state): State<Arc<AppState>>) -> Response {
    client_models(state, "opencode-v1").await
}
async fn opencode_v2_models(State(state): State<Arc<AppState>>) -> Response {
    client_models(state, "opencode-v2").await
}

async fn unavailable_get() -> Response {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "upstream_unavailable",
        "ChatGPT OAuth upstream is not configured",
    )
}

async fn responses(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    payload: std::result::Result<Json<Value>, JsonRejection>,
) -> Response {
    model_request(state, identity, id, headers, payload, "responses").await
}

async fn compact(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    payload: std::result::Result<Json<Value>, JsonRejection>,
) -> Response {
    model_request(state, identity, id, headers, payload, "responses_compact").await
}

async fn chat_completions(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    payload: std::result::Result<Json<Value>, JsonRejection>,
) -> Response {
    model_request(state, identity, id, headers, payload, "chat_completions").await
}

async fn embeddings(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    Extension(id): Extension<RequestId>,
    headers: HeaderMap,
    payload: std::result::Result<Json<Value>, JsonRejection>,
) -> Response {
    model_request(state, identity, id, headers, payload, "embeddings").await
}

async fn model_request(
    state: Arc<AppState>,
    identity: Identity,
    id: RequestId,
    headers: HeaderMap,
    payload: std::result::Result<Json<Value>, JsonRejection>,
    surface: &'static str,
) -> Response {
    let payload = match payload {
        Ok(Json(value)) => value,
        Err(err) => {
            let rejection_kind = match &err {
                JsonRejection::JsonSyntaxError(_) => "json_syntax",
                JsonRejection::JsonDataError(_) => "json_data",
                JsonRejection::MissingJsonContentType(_) => "content_type",
                JsonRejection::BytesRejection(_) => "body_read",
                _ => "unknown",
            };
            let encoding = match headers
                .get("content-encoding")
                .and_then(|v| v.to_str().ok())
            {
                None | Some("identity") => "identity",
                Some("zstd") => "zstd",
                Some("gzip") => "gzip",
                Some(_) => "other",
            };
            let declared_bytes = headers
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok());
            tracing::info!(event = "json_request_rejected", request_id = %id.0,
                status = err.status().as_u16(), rejection_kind, encoding,
                declared_bytes, surface);
            return error(
                err.status(),
                "invalid_request_error",
                "invalid JSON request body",
            );
        }
    };
    let Some(model) = payload.get("model").and_then(Value::as_str) else {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "model is required",
        );
    };
    if model.len() > 128 || model.is_empty() || model.chars().any(char::is_control) {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid model",
        );
    }
    let model = model.to_owned();
    if surface == "embeddings" {
        return transport::embeddings(state, identity, id, payload, model).await;
    }
    if let Some(upstream) = &state.upstream {
        match upstream.has_active_account().await {
            Ok(true) => {
                return transport::http(state, identity, id, payload, model, surface, headers).await
            }
            Ok(false) => {}
            Err(_) => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "storage_unavailable",
                    "account storage unavailable",
                )
            }
        }
    }
    let result = state
        .db
        .call(move |conn| {
            record_usage(
                conn,
                UsageEvent {
                    user_id: identity.user_id,
                    token_id: &identity.token_id,
                    surface,
                    model: "unavailable",
                    status: "upstream_unavailable",
                    input: None,
                    output: None,
                    cached_input: None,
                    reasoning_output: None,
                },
            )
        })
        .await;
    if result.is_err() {
        tracing::error!(event = "usage_record_failed", request_id = %id.0);
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "usage storage unavailable",
        );
    }
    unavailable_get().await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn control_socket_rejects_wrong_unix_uid() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("state.sqlite"))
            .await
            .unwrap();
        let state = Arc::new(AppState {
            weekly_capacity: Arc::default(),
            db,
            key: vec![0; 32].into(),
            gateway_uid: unsafe { libc::geteuid() } + 1,
            http_slots: Arc::new(Semaphore::new(1)),
            decode_slots: Arc::new(Semaphore::new(4)),
            native_slots: Arc::new(Semaphore::new(4)),
            guard: Default::default(),
            mcp: mcp::McpState::new(1),
            continuation_bytes: Arc::new(Semaphore::new(continuation::TOTAL_BYTES)),
            generation_slots: limits::Slots::new(1),
            websocket_slots: limits::Slots::new(1),
            fast_mode: false,
            upstream: None,
            jobs: TaskTracker::new(),
            stopped: watch::channel(false).1,
        });
        let (server, _client) = UnixStream::pair().unwrap();
        assert!(handle_control(server, state, RequestId::new())
            .await
            .is_err());
    }
    #[tokio::test]
    async fn cleanup_preserves_replacement_file_and_existing_listener() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("control.sock");
        let (listener, guard) = SocketGuard::bind(path.clone()).unwrap();
        assert!(SocketGuard::bind(path.clone()).is_err());
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement").unwrap();
        drop(listener);
        drop(guard);
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        assert!(SocketGuard::bind(path).is_err());
    }
}
