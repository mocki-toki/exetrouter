use super::*;
use crate::traffic::{self, ACTIVE};
use crate::{
    affinity, chat,
    oauth::Account,
    upstream::{ResponsesConnection, SelectError, SseDecoder, SseFrame, Upstream, UpstreamSocket},
    usage::{self, Counters, RequestOutcome, RequestRecord},
};
use axum::{
    body::{Body, Bytes},
    extract::{
        ws::{Message, WebSocket},
        WebSocketUpgrade,
    },
    http::{header, HeaderMap, HeaderValue},
};
use codex_websocket::tungstenite::Message as UpstreamMessage;
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashSet, VecDeque};
use tokio::sync::mpsc;
use tracing::Instrument;
pub(super) mod guard;

const WS_PING_INTERVAL: Duration = Duration::from_secs(15);
const WS_PRE_RESPONSE_SILENCE: Duration = Duration::from_secs(90);
const WS_UPSTREAM_IDLE: Duration = Duration::from_secs(30);
const WS_UPSTREAM_MAX_AGE: Duration = Duration::from_secs(300);
const WS_CLIENT_IDLE: Duration = Duration::from_secs(300);
const UPSTREAM_SIZE_CODE: &str = "upstream_request_too_large";
const UPSTREAM_SIZE_MESSAGE: &str = "upstream rejected the WebSocket message size; message bytes and model context tokens are separate limits";

fn ws_retirement_deadline(connected: Instant, idle_since: Instant) -> Instant {
    (connected + WS_UPSTREAM_MAX_AGE).min(idle_since + WS_UPSTREAM_IDLE)
}

// Pongs and control frames prove life, not acceptance or semantic progress.
struct WsLiveness {
    last_frame: Instant,
    last_peer_frame: Option<Instant>,
    last_pong: Option<Instant>,
    response_started: bool,
    pings: u64,
    pongs: u64,
}

impl WsLiveness {
    fn new(now: Instant) -> Self {
        Self {
            last_frame: now,
            last_peer_frame: None,
            last_pong: None,
            response_started: false,
            pings: 0,
            pongs: 0,
        }
    }

    fn deadline(&self) -> Instant {
        self.last_frame
            + if self.response_started {
                crate::upstream::INFERENCE_IDLE_TIMEOUT
            } else {
                WS_PRE_RESPONSE_SILENCE
            }
    }

    fn received(&mut self, now: Instant, pong: bool) {
        self.last_frame = now;
        self.last_peer_frame = Some(now);
        if pong {
            self.pongs = self.pongs.saturating_add(1);
            self.last_pong = Some(now);
        }
    }
}

// Never retain an error payload or a WebSocket close reason in diagnostics.
#[derive(Debug)]
struct WsInterruption {
    reason: &'static str,
    stage: &'static str,
    transport_error_kind: Option<&'static str>,
    close_code: Option<u16>,
}

impl WsInterruption {
    fn new(reason: &'static str) -> Self {
        Self {
            reason,
            stage: "receive",
            transport_error_kind: None,
            close_code: None,
        }
    }

    fn at(mut self, stage: &'static str) -> Self {
        self.stage = stage;
        self
    }

    fn failure_side(&self) -> &'static str {
        if self.reason.starts_with("upstream_")
            || matches!(self.reason, "read_timeout" | "pre_response_silence_timeout")
        {
            "upstream"
        } else if self.reason.starts_with("client_") {
            "client"
        } else {
            "router"
        }
    }

    fn request_too_large(&self) -> bool {
        self.reason == "upstream_close" && self.close_code == Some(1009)
    }

    fn client_error(&self, id: &RequestId) -> String {
        if self.request_too_large() {
            return ws_error(
                UPSTREAM_SIZE_CODE,
                &format!(
                    "{UPSTREAM_SIZE_MESSAGE} (close_code=1009, request={})",
                    id.0
                ),
            );
        }
        let close = self
            .close_code
            .map(|code| format!(", close_code={code}"))
            .unwrap_or_default();
        ws_error(
            "upstream_interrupted",
            &format!(
                "connection interrupted (reason={}{close}, stage={}, request={})",
                self.reason, self.stage, id.0
            ),
        )
    }

    fn transport(reason: &'static str, error: &codex_websocket::tungstenite::Error) -> Self {
        Self {
            transport_error_kind: Some(crate::upstream::websocket_error_kind(error)),
            ..Self::new(reason)
        }
    }
}

impl std::fmt::Display for WsInterruption {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason)
    }
}

impl std::error::Error for WsInterruption {}

// Fixed event names only: unknown upstream types may contain private content.
#[derive(Default)]
struct LastUpstreamEvent {
    received: Option<(&'static str, i64, Instant)>,
    response_event: Option<Instant>,
    output_event: Option<Instant>,
    terminal_event_seen: bool,
    response_completed_seen: bool,
}

impl LastUpstreamEvent {
    fn observe(&mut self, kind: &str, at_ms: i64, now: Instant) {
        const KINDS: &[&str] = &[
            "response.created",
            "response.in_progress",
            "response.metadata",
            "response.output_item.added",
            "response.output_item.done",
            "response.content_part.added",
            "response.content_part.done",
            "response.output_text.delta",
            "response.output_text.done",
            "response.refusal.delta",
            "response.refusal.done",
            "response.function_call_arguments.delta",
            "response.function_call_arguments.done",
            "response.custom_tool_call_input.delta",
            "response.custom_tool_call_input.done",
            "response.reasoning_text.delta",
            "response.reasoning_text.done",
            "response.reasoning_summary_part.added",
            "response.reasoning_summary_part.done",
            "response.reasoning_summary_text.delta",
            "response.reasoning_summary_text.done",
            "response.completed",
            "response.incomplete",
            "response.failed",
            "codex.response.metadata",
            "codex.rate_limits",
            "responsesapi.websocket_timing",
            "error",
            "ping",
        ];
        let kind = KINDS
            .iter()
            .copied()
            .find(|known| *known == kind)
            .unwrap_or("other");
        self.received = Some((kind, at_ms, now));
        // Classify only the allowlisted name, never arbitrary upstream strings.
        // Metadata/control events and pongs are not response/output progress.
        if kind.starts_with("response.") && kind != "response.metadata" {
            self.response_event = Some(now);
            if !matches!(
                kind,
                "response.created"
                    | "response.in_progress"
                    | "response.completed"
                    | "response.incomplete"
                    | "response.failed"
            ) {
                self.output_event = Some(now);
            }
        }
        self.terminal_event_seen |= matches!(
            kind,
            "response.completed" | "response.incomplete" | "response.failed" | "error"
        );
        self.response_completed_seen |= kind == "response.completed";
    }

    fn fields(&self, now: Instant) -> (&'static str, Option<i64>, Option<u64>) {
        match self.received {
            Some((kind, at_ms, received)) => (
                kind,
                Some(at_ms),
                Some(
                    now.saturating_duration_since(received)
                        .as_millis()
                        .min(u64::MAX as u128) as u64,
                ),
            ),
            None => ("none", None, None),
        }
    }
}

fn observed_age_ms(received: Option<Instant>, now: Instant) -> Option<u64> {
    received.map(|received| {
        now.saturating_duration_since(received)
            .as_millis()
            .min(u64::MAX as u128) as u64
    })
}

struct WsRequestDiagnostics<'a> {
    client_connection_id: &'a str,
    frame_sequence: u64,
    connection_id: &'a str,
    connected: Instant,
    finished_requests: u64,
    liveness: &'a WsLiveness,
}

// A known, same-model Platform binding retains its affinity, while an owned
// switch must establish eligibility from the complete native inventory.
#[derive(Clone, Copy)]
enum PlatformAdmission {
    Ordinary,
    Linked,
    Bound,
}

struct Admission {
    account_id: i64,
    generation: i64,
    model: String,
    embedding: bool,
    vault: crate::oauth::Vault,
    platform: PlatformAdmission,
    sources: [Option<i64>; 2],
}

#[derive(Debug)]
enum AdmissionError {
    Storage,
    Target(SelectError),
    Source(SelectError),
}

impl Admission {
    fn check(
        &self,
        conn: &rusqlite::Connection,
    ) -> Result<std::result::Result<(), AdmissionError>> {
        let now = chrono::Utc::now().timestamp();
        let id = self.account_id;
        let generation = self.generation;
        for source in self.sources.into_iter().flatten() {
            if let Err(failure) = crate::upstream::migration_source(conn, &self.vault, source, now)?
            {
                return Ok(Err(AdmissionError::Source(failure)));
            }
        }
        if !crate::upstream::account_enabled(conn, id)? {
            return Ok(Err(AdmissionError::Target(
                SelectError::UpstreamUnavailable,
            )));
        }
        let (cooldown, health) = if id < 0 {
            let Ok(current) = crate::platform::routes::account(conn, &self.vault, id, now) else {
                return Ok(Err(AdmissionError::Target(
                    SelectError::UpstreamUnavailable,
                )));
            };
            if current.info.generation != generation {
                return Ok(Err(AdmissionError::Target(
                    SelectError::UpstreamUnavailable,
                )));
            }
            (current.info.cooldown_until, current.info.health_until)
        } else {
            let current: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM oauth_accounts WHERE id=?1 AND generation=?2 AND state='active')", rusqlite::params![id, generation], |row| row.get(0))?;
            if !current {
                return Ok(Err(AdmissionError::Target(
                    SelectError::UpstreamUnavailable,
                )));
            }
            (
                crate::quota::blocked_until(conn, id, now)?,
                crate::health::paused(conn, id, now)?,
            )
        };
        if let Some(failure) = crate::upstream::owned_pause(cooldown, health) {
            return Ok(Err(AdmissionError::Target(failure)));
        }
        if !crate::platform::routes::supports(conn, id, &self.model, self.embedding, now)? {
            return Ok(Err(AdmissionError::Target(SelectError::ModelUnavailable)));
        }
        if id < 0 {
            use crate::platform::routes;
            let permitted = match self.platform {
                PlatformAdmission::Ordinary => routes::fallback_eligible(conn, &self.model, now)?,
                PlatformAdmission::Linked => {
                    routes::linked_platform_eligible(conn, &self.model, now, false)?
                }
                PlatformAdmission::Bound => {
                    crate::platform::Policy::read(conn)?.platform_model(conn, &self.model, now)?
                }
            };
            if !permitted {
                return Ok(Err(AdmissionError::Target(SelectError::ModelUnavailable)));
            }
        }
        Ok(Ok(()))
    }
}

impl AdmissionError {
    fn response(&self, id: &RequestId) -> Response {
        match self {
            Self::Storage => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "storage_unavailable",
                "request storage unavailable",
            ),
            Self::Target(SelectError::Cooldown(until)) => cooldown_error(*until),
            Self::Target(SelectError::Backoff(until))
            | Self::Source(SelectError::Backoff(until)) => backoff_error(*until, id),
            Self::Target(SelectError::ModelUnavailable) => error(
                StatusCode::NOT_FOUND,
                "model_not_found",
                PLATFORM_MODEL_UNAVAILABLE,
            ),
            Self::Target(_) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
                "selected account unavailable",
            ),
            Self::Source(_) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
                "source account unavailable for context transfer",
            ),
        }
    }

    fn frame(self) -> String {
        match self {
            Self::Storage => ws_error("storage_unavailable", "request storage unavailable"),
            Self::Target(SelectError::Cooldown(until)) => cooldown_frame(until).to_string(),
            Self::Target(SelectError::Backoff(until)) => backoff_frame(until).to_string(),
            Self::Target(SelectError::ModelUnavailable) => {
                ws_error("model_not_found", PLATFORM_MODEL_UNAVAILABLE)
            }
            Self::Target(_) => ws_error("upstream_unavailable", "selected account unavailable"),
            Self::Source(failure) => ws_migration_source_error(failure),
        }
    }

    fn usage_status(&self) -> &'static str {
        match self {
            Self::Storage => "storage_error",
            _ => "local_rejected",
        }
    }
}

struct RequestLog {
    buffering: usage::SafetyBuffering,
    admission: Arc<Admission>,
    db: Database,
    id: String,
    start: Instant,
    transport: &'static str,
    request_id: Option<String>,
    response_id: Option<String>,
    created: bool,
    finalized: bool,
    account_id: i64,
    observation_account_id: i64,
    account_generation: i64,
    rejection_until: Option<i64>,
    user_id: i64,
    context_key: Arc<[u8]>,
    routing: Vec<Value>,
    health_order: i64,
    authentication_rejected: bool,
    events_seen: u64,
    output_seen: bool,
    last_event: LastUpstreamEvent,
    rejection_logged: bool,
}

// Only exact, fixed labels may leave the transient error body. In particular,
// never infer a cause from message/detail text or retain arbitrary param paths.
#[derive(Debug, PartialEq)]
struct RejectionDiagnostic {
    status: Option<u16>,
    code: &'static str,
    error_type: &'static str,
    param: &'static str,
}

impl RejectionDiagnostic {
    fn read(body: Option<&Value>, status: Option<u16>) -> Self {
        fn label(value: Option<&Value>, allowed: &'static [&'static str]) -> &'static str {
            allowed
                .iter()
                .copied()
                .find(|label| value.and_then(Value::as_str) == Some(*label))
                .unwrap_or("unknown")
        }
        let error = body.and_then(|body| {
            body.get("error")
                .filter(|error| error.is_object())
                .or_else(|| {
                    body.pointer("/response/error")
                        .filter(|error| error.is_object())
                })
        });
        let field = |key| error.and_then(|error| error.get(key));
        Self {
            status: status.or_else(|| {
                body.and_then(|body| body.get("status"))
                    .and_then(Value::as_u64)
                    .and_then(|status| u16::try_from(status).ok())
                    .filter(|status| (400..600).contains(status))
            }),
            code: label(
                field("code"),
                &[
                    "invalid_request_error",
                    "invalid_value",
                    "invalid_type",
                    "missing_required_parameter",
                    "unsupported_parameter",
                    "unsupported_value",
                    "context_length_exceeded",
                    "model_not_found",
                    "invalid_json_schema",
                    "rate_limit_exceeded",
                    "usage_limit_reached",
                    "server_error",
                ],
            ),
            error_type: label(
                field("type"),
                &[
                    "invalid_request_error",
                    "authentication_error",
                    "permission_error",
                    "not_found_error",
                    "rate_limit_error",
                    "server_error",
                ],
            ),
            param: label(
                field("param"),
                &[
                    "model",
                    "input",
                    "instructions",
                    "tools",
                    "tool_choice",
                    "parallel_tool_calls",
                    "reasoning",
                    "reasoning.effort",
                    "text",
                    "text.format",
                    "text.format.schema",
                    "temperature",
                    "top_p",
                    "max_output_tokens",
                    "store",
                    "stream",
                    "n",
                    "previous_response_id",
                    "conversation",
                    "include",
                    "service_tier",
                ],
            ),
        }
    }
}

enum JsonReply {
    Response(Value),
    BackendError(StatusCode, Value),
    Quota(i64),
    Authentication,
    MessageTooLarge,
}

fn backend_event_error(event: &Value) -> Option<(StatusCode, Value)> {
    if !matches!(event["type"].as_str(), Some("error" | "response.failed")) {
        return None;
    }
    event
        .get("error")
        .filter(|error| error.is_object())
        .or_else(|| {
            event
                .pointer("/response/error")
                .filter(|error| error.is_object())
        })?;
    let status = event["status"]
        .as_u64()
        .and_then(|status| u16::try_from(status).ok())
        .and_then(|status| StatusCode::from_u16(status).ok())
        .filter(|status| status.is_client_error() || status.is_server_error())
        .unwrap_or(StatusCode::BAD_GATEWAY);
    Some((
        status,
        json!({"error":{"type":"upstream_rejected","code":"upstream_rejected","message":"upstream rejected request"}}),
    ))
}

impl RequestLog {
    fn account_observation(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-exetrouter-account",
            HeaderValue::from_str(&crate::account_preferences::observation_key(
                &self.context_key,
                self.user_id,
                self.observation_account_id,
            ))
            .expect("hex metadata"),
        );
        headers.insert(
            "x-exetrouter-resource",
            HeaderValue::from_static(if self.account_id < 0 {
                "platform"
            } else {
                "codex"
            }),
        );
        headers
    }

    async fn begin(
        state: &AppState,
        mut record: RequestRecord,
        transport: &'static str,
        account: &Account,
        routing: &[Value],
        platform: PlatformAdmission,
        sources: [Option<i64>; 2],
    ) -> std::result::Result<Self, AdmissionError> {
        let id = record.request_id.clone();
        let user_id = record.user_id;
        let admission = Arc::new(Admission {
            account_id: account.info.id,
            generation: account.info.generation,
            model: record.model.clone(),
            embedding: record.surface == "embeddings",
            vault: state
                .upstream
                .as_ref()
                .expect("configured upstream")
                .vault
                .clone(),
            platform,
            sources,
        });
        let check = admission.clone();
        let (health_order, observation_account_id) = state
            .db
            .call(move |conn| {
                let tx =
                    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                if let Err(error) = check.check(&tx)? {
                    return Ok(Err(error));
                }
                if record.account_id < 0 {
                    record.account_id = crate::platform::routes::parent(&tx, record.account_id)?;
                }
                let observation_account_id = record.account_id;
                usage::begin_request(&tx, &record)?;
                // Quota and health observations share the same clock as live
                // limits; usage row IDs are not comparable to that clock.
                let health_order = crate::health::next(&tx)?;
                tx.commit()?;
                Ok(Ok((health_order, observation_account_id)))
            })
            .await
            .map_err(|_| AdmissionError::Storage)??;
        Ok(Self {
            buffering: Default::default(),
            admission,
            db: state.db.clone(),
            id,
            start: Instant::now(),
            transport,
            request_id: None,
            response_id: None,
            created: false,
            finalized: false,
            account_id: account.info.id,
            observation_account_id,
            account_generation: account.info.generation,
            rejection_until: None,
            user_id,
            context_key: state.key.clone(),
            routing: routing.to_vec(),
            health_order,
            authentication_rejected: false,
            events_seen: 0,
            output_seen: false,
            last_event: LastUpstreamEvent::default(),
            rejection_logged: false,
        })
    }
    fn rejected(&mut self, body: Option<&Value>, status: Option<u16>) {
        // HTTP errors can subsequently appear as synthetic WS error events.
        // Diagnose the original once, not the router's redacted projection.
        if self.rejection_logged {
            return;
        }
        self.rejection_logged = true;
        let diagnostic = RejectionDiagnostic::read(body, status);
        let upstream_request_id = self.request_id.as_deref().filter(|id| {
            !id.is_empty()
                && id.len() <= 256
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
        tracing::warn!(event="upstream_response_rejected",request_id=%self.id,
            upstream_transport=self.transport,upstream_request_id,
            upstream_status=diagnostic.status,error_code=diagnostic.code,
            error_type=diagnostic.error_type,error_param=diagnostic.param);
    }
    async fn quota(&self, observation: crate::quota::Observation, now: i64) -> Result<()> {
        if observation.is_empty() {
            return Ok(());
        }
        let (account, generation, order) =
            (self.account_id, self.account_generation, self.health_order);
        let result = self
            .db
            .call(move |conn| {
                crate::quota::save(conn, account, generation, order, observation, now)
            })
            .await;
        if result.is_err() {
            tracing::error!(event="quota_store_failed", request_id=%self.id);
        }
        result
    }
    async fn sent(&mut self) -> std::result::Result<(), AdmissionError> {
        if self.account_id < 0 && self.transport != "platform_http_json" {
            self.transport = "platform_http_sse";
        }
        let id = self.id.clone();
        let transport = self.transport;
        let check = self.admission.clone();
        self.db.call(move |conn| {
            // A handshake or request preparation may have overlapped a new
            // observation. Veto while this attempt is still locally unsent.
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if let Err(error) = check.check(&tx)? {
                return Ok(Err(error));
            }
            if tx.execute("UPDATE usage_events SET status='sent',upstream_transport=?1 WHERE request_id=?2 AND status='accepted'",rusqlite::params![transport,id])?!=1 { return Err("request state changed".into()); }
            tx.commit()?;
            Ok(Ok(()))
        }).await.map_err(|_| AdmissionError::Storage)?
    }
    async fn health(
        &self,
        rejection: Option<crate::health::Rejection>,
        reason: &'static str,
    ) -> Result<()> {
        self.health_retry(rejection, reason, None).await
    }
    async fn health_retry(
        &self,
        rejection: Option<crate::health::Rejection>,
        reason: &'static str,
        retry: Option<i64>,
    ) -> Result<()> {
        let (id, generation, order) = (self.account_id, self.account_generation, self.health_order);
        let observed = self
            .db
            .call(move |conn| match rejection {
                Some(crate::health::Rejection::Authentication) => crate::health::unauthorized(
                    conn,
                    id,
                    generation,
                    crate::health::Scope::Responses,
                    order,
                    chrono::Utc::now().timestamp(),
                ),
                Some(crate::health::Rejection::Temporary) => crate::health::failure(
                    conn,
                    (id, generation),
                    crate::health::Scope::Responses,
                    order,
                    reason,
                    retry,
                    chrono::Utc::now().timestamp(),
                ),
                None => crate::health::success(
                    conn,
                    id,
                    generation,
                    crate::health::Scope::Responses,
                    order,
                ),
            })
            .await;
        if observed.is_err() {
            tracing::error!(event="health_store_failed",request_id=%self.id);
        }
        observed
    }
    fn remember(&self, output: &mut Value) -> Result<()> {
        affinity::wrap_output(output, &self.context_key, self.user_id, self.account_id)
    }
    fn project_routing(&self, event: &mut Value) -> Result<Vec<Value>> {
        if self.routing.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(index) = event.get_mut("output_index") {
            *index = json!(
                index
                    .as_u64()
                    .filter(|index| *index < 1024)
                    .ok_or("invalid output index")?
                    + self.routing.len() as u64
            );
        }
        if matches!(
            event["type"].as_str(),
            Some("response.completed" | "response.incomplete")
        ) {
            if let Some(output) = event
                .pointer_mut("/response/output")
                .and_then(Value::as_array_mut)
                .filter(|items| !items.is_empty())
            {
                output.splice(0..0, self.routing.iter().cloned());
            }
        }
        if event["type"] != "response.created" {
            return Ok(Vec::new());
        }
        Ok(self
            .routing
            .iter()
            .enumerate()
            .flat_map(|(index, item)| {
                [
                    json!({"type":"response.output_item.added","output_index":index,"item":item}),
                    json!({"type":"response.output_item.done","output_index":index,"item":item}),
                ]
            })
            .collect())
    }
    async fn finish(&mut self, status: &'static str, counters: Counters) -> Result<()> {
        if self.finalized {
            return Ok(());
        }
        let outcome = RequestOutcome {
            buffering: std::mem::take(&mut self.buffering),
            status,
            counters,
            upstream_transport: self.transport,
            upstream_request_id: self.request_id.clone(),
            upstream_response_id: self.response_id.clone(),
            duration_ms: self.start.elapsed().as_millis().min(i64::MAX as u128) as i64,
        };
        let id = self.id.clone();
        let result = self
            .db
            .call(move |conn| usage::finish_request(conn, &id, &outcome))
            .await;
        self.finalized = true;
        if result.is_err() {
            tracing::error!(event="usage_finalize_failed",request_id=%self.id);
        } else {
            let (last_event_kind, last_event_at_ms, last_event_age_ms) =
                self.last_event.fields(Instant::now());
            tracing::info!(event="model_request_finished",request_id=%self.id,status,upstream_transport=self.transport,duration_ms=self.start.elapsed().as_millis() as u64,
                response_created=self.created,events_seen=self.events_seen,output_seen=self.output_seen,
                last_event_kind,last_event_at_ms,last_event_age_ms);
        }
        result
    }
    fn post_failed(&self, error: &(dyn std::error::Error + 'static)) {
        if let Some(failure) = error.downcast_ref::<crate::upstream::HttpPostFailure>() {
            tracing::info!(event="upstream_http_post_failed", request_id=%self.id,
                stage="before_headers", elapsed_ms=failure.elapsed_ms, transport_error_kind=failure.kind);
        }
    }

    fn interrupted(&self, reason: &'static str, kind: Option<&'static str>) {
        let (last_event_kind, last_event_at_ms, last_event_age_ms) =
            self.last_event.fields(Instant::now());
        tracing::info!(event="upstream_stream_interrupted",request_id=%self.id,
            upstream_transport=self.transport,response_created=self.created,
            events_seen=self.events_seen,output_seen=self.output_seen,
            last_event_kind,last_event_at_ms,last_event_age_ms,reason,stage="read_body",
            duration_ms=self.start.elapsed().as_millis() as u64,transport_error_kind=kind);
    }
    fn ws_interrupted(&self, failure: &WsInterruption, socket: Option<&WsRequestDiagnostics<'_>>) {
        let now = Instant::now();
        let (last_event_kind, last_event_at_ms, last_event_age_ms) = self.last_event.fields(now);
        tracing::info!(event="upstream_stream_interrupted",request_id=%self.id,
            upstream_transport=self.transport,response_created=self.created,
            events_seen=self.events_seen,output_seen=self.output_seen,
            duration_ms=self.start.elapsed().as_millis() as u64,
            last_event_kind,last_event_at_ms,last_event_age_ms,
            last_response_event_age_ms=observed_age_ms(self.last_event.response_event, now),
            last_output_event_age_ms=observed_age_ms(self.last_event.output_event, now),
            terminal_event_seen=self.last_event.terminal_event_seen,
            response_completed_seen=self.last_event.response_completed_seen,
            failure_side=failure.failure_side(),
            client_connection_id=socket.map(|socket| socket.client_connection_id),
            frame_sequence=socket.map(|socket| socket.frame_sequence),
            connection_id=socket.map(|socket| socket.connection_id),
            connection_age_ms=socket.map(|socket| now.saturating_duration_since(socket.connected).as_millis() as u64),
            finished_requests=socket.map(|socket| socket.finished_requests),
            pings=socket.map(|socket| socket.liveness.pings),
            pongs=socket.map(|socket| socket.liveness.pongs),
            response_started=socket.map(|socket| socket.liveness.response_started),
            last_peer_frame_age_ms=socket.and_then(|socket| observed_age_ms(socket.liveness.last_peer_frame, now)),
            last_pong_age_ms=socket.and_then(|socket| observed_age_ms(socket.liveness.last_pong, now)),
            reason=failure.reason,stage=failure.stage,
            transport_error_kind=failure.transport_error_kind,close_code=failure.close_code);
    }
    async fn observe(&mut self, event: &mut Value) -> Result<bool> {
        self.buffering.event(event);
        let received = chrono::Utc::now();
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| WsInterruption::new("upstream_event_type_missing"))?
            .to_owned();
        let kind = kind.as_str();
        self.last_event
            .observe(kind, received.timestamp_millis(), Instant::now());
        let now = received.timestamp();
        // Quota metadata must not prevent finalizing known usage or forwarding
        // the terminal event if its separate storage operation fails.
        let observation = crate::quota::event(event, now);
        if matches!(
            event.get("type").and_then(Value::as_str),
            Some("error" | "response.failed")
        ) {
            self.rejection_until = observation.cooldown_until();
        }
        let _ = self.quota(observation, now).await;
        self.events_seen = self.events_seen.saturating_add(1);
        self.output_seen |= matches!(
            kind,
            "response.output_item.added"
                | "response.output_text.delta"
                | "response.reasoning_text.delta"
                | "response.reasoning_summary_text.delta"
        );
        if matches!(kind, "error" | "response.failed") {
            self.rejected(Some(event), None);
        }
        if kind == "response.created" {
            if self.created {
                return Err(WsInterruption::new("upstream_duplicate_response_created").into());
            }
            self.created = true;
        } else if kind.starts_with("response.") && kind != "response.metadata" && !self.created {
            return Err(WsInterruption::new("upstream_event_before_response_created").into());
        }
        if matches!(
            kind,
            "response.created" | "response.completed" | "response.incomplete" | "response.failed"
        ) && event
            .pointer("/response/id")
            .and_then(Value::as_str)
            .is_none()
        {
            return Err(WsInterruption::new("upstream_response_id_missing").into());
        }
        if let Some(id) = event.pointer("/response/id").and_then(Value::as_str) {
            if id.len() > 256 || id.chars().any(char::is_control) {
                return Err(WsInterruption::new("upstream_response_id_invalid").into());
            }
            if self.response_id.as_ref().is_some_and(|old| old != id) {
                return Err(WsInterruption::new("upstream_response_id_changed").into());
            }
            self.response_id = Some(id.into());
        }
        let status = match kind {
            "response.completed" => Some("completed"),
            "response.incomplete" => Some("incomplete"),
            "response.failed" | "error" => Some("failed"),
            _ => None,
        };
        if let Some(status) = status {
            let counters = Counters::from_json(event.pointer("/response/usage"))?;
            // A binding failure must not discard already known terminal usage.
            self.finish(status, counters).await?;
        }
        if let Some(rejection) = crate::health::rejection(event) {
            self.authentication_rejected =
                matches!(rejection, crate::health::Rejection::Authentication);
            let _ = self
                .health_retry(
                    Some(rejection),
                    "upstream_5xx",
                    crate::health::event_retry(event, now),
                )
                .await;
        } else if matches!(kind, "response.completed" | "response.incomplete") {
            let _ = self.health(None, "success").await;
        }
        let output = match kind {
            "response.completed" | "response.incomplete" => event.pointer_mut("/response/output"),
            "response.output_item.added" | "response.output_item.done" => event.get_mut("item"),
            _ => None,
        };
        if let Some(output) = output {
            self.remember(output)?;
        }
        if matches!(
            kind,
            "response.created" | "response.completed" | "response.incomplete"
        ) {
            if let Some(conversation) = event
                .pointer_mut("/response/conversation")
                .filter(|v| !v.is_null())
            {
                let id = if conversation.is_string() {
                    conversation
                } else {
                    conversation
                        .get_mut("id")
                        .ok_or("invalid conversation reference")?
                };
                let raw = id.as_str().ok_or("invalid conversation reference")?;
                *id = Value::String(affinity::issue(
                    raw,
                    affinity::Kind::Conversation,
                    &self.context_key,
                    self.user_id,
                    self.account_id,
                )?);
            }
        }
        for path in ["/headers", "/response/headers"] {
            if let Some(headers) = event.pointer_mut(path).and_then(Value::as_object_mut) {
                for (name, value) in headers {
                    if name.eq_ignore_ascii_case("x-codex-turn-state") {
                        *value =
                            Value::String(self.remember_turn(
                                value.as_str().ok_or("invalid upstream turn state")?,
                            )?);
                    }
                }
            }
        }
        Ok(status.is_some())
    }

    fn remember_turn(&self, value: &str) -> Result<String> {
        affinity::issue(
            value,
            affinity::Kind::Turn,
            &self.context_key,
            self.user_id,
            self.account_id,
        )
    }
}

fn normalize_messages(payload: &mut Value) {
    if let Some(input) = payload.get_mut("input").and_then(Value::as_array_mut) {
        for item in input {
            if item["role"] == "system" && item.get("type").is_none_or(|kind| kind == "message") {
                item["role"] = json!("developer");
            }
        }
    }
}

// Fast is a client-side preference, not an authority to spend priority quota.
// Only the server's policy (with a token override) may forward it upstream.
async fn enforce_fast_mode(
    state: &AppState,
    identity: &Identity,
    payload: &mut Value,
) -> Result<()> {
    if !matches!(
        payload.get("service_tier").and_then(Value::as_str),
        Some("priority" | "fast")
    ) {
        return Ok(());
    }
    let (user, token) = (identity.user_id, identity.token_id.clone());
    let override_ = state
        .db
        .call(move |conn| crate::auth::token_fast_mode(conn, user, &token))
        .await?;
    if !override_.unwrap_or(state.fast_mode) {
        payload
            .as_object_mut()
            .expect("validated payload")
            .remove("service_tier");
    }
    Ok(())
}
fn prepare(payload: &mut Value, compact: bool) -> Result<bool> {
    // This backend accepts developer instructions but rejects the public API's
    // system role. Preserve message ordering and content during translation.
    normalize_messages(payload);
    let object = payload
        .as_object_mut()
        .ok_or("request must be a JSON object")?;
    if let Some(Value::String(text)) = object.get("input") {
        let text = text.clone();
        object.insert("input".into(), json!([{"role":"user","content":text}]));
    }
    if !object.get("input").is_some_and(Value::is_array) {
        return Err("input must be text or an array".into());
    }
    object.entry("instructions").or_insert(json!(""));
    if object
        .get("previous_response_id")
        .is_some_and(|v| !v.is_null())
    {
        return Err("HTTP continuation requires full input; previous_response_id is supported only on the original WebSocket connection".into());
    }
    if compact {
        let input = object
            .get_mut("input")
            .and_then(Value::as_array_mut)
            .expect("validated input");
        if input
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
        {
            return Err("compaction input must not contain a compaction trigger".into());
        }
        input.push(json!({"type":"compaction_trigger"}));
        object.entry("instructions").or_insert(json!(""));
        object.entry("store").or_insert(json!(false));
        object.insert("stream".into(), json!(true));
        return Ok(false);
    }
    let streaming = match object.get("stream") {
        None => false,
        Some(Value::Bool(value)) => *value,
        _ => return Err("stream must be a boolean".into()),
    };
    object.entry("store").or_insert(json!(false));
    object.insert("stream".into(), json!(true));
    Ok(streaming)
}

fn upstream_responses_payload(
    payload: &Value,
    key: &[u8],
    user_id: i64,
    account_id: i64,
) -> Result<Value> {
    let mut dispatch = affinity::upstream_payload(payload, key, user_id)?;
    // Codex does not accept this public API field. Adapt only the outbound
    // copy so an independently eligible Platform fallback keeps the limit.
    if account_id > 0 {
        dispatch
            .as_object_mut()
            .expect("validated Responses request")
            .remove("max_output_tokens");
    }
    Ok(dispatch)
}

fn lite_mode(identity: &Identity) -> Result<bool> {
    match &identity.lite_mode {
        None => Ok(false),
        Some(mode) if mode == "true" => Ok(true),
        Some(_) => Err("Responses Lite header must be true when present".into()),
    }
}

fn record(
    identity: &Identity,
    id: &RequestId,
    account: &Account,
    model: &str,
    surface: &'static str,
    client_transport: &'static str,
    session_digest: Option<[u8; 32]>,
) -> RequestRecord {
    RequestRecord {
        session_digest,
        model_guard_check_id: None,
        request_id: id.0.clone(),
        user_id: identity.user_id,
        token_id: identity.token_id.clone(),
        account_id: account.info.id,
        surface,
        model: model.into(),
        client_transport,
    }
}

enum ContextError {
    Invalid,
    Missing,
    Conflict,
    Storage,
}
impl ContextError {
    fn code(&self) -> &'static str {
        match self {
            Self::Invalid => "invalid_request_error",
            Self::Missing => "context_not_found",
            Self::Conflict => "context_account_mismatch",
            Self::Storage => "storage_unavailable",
        }
    }
    fn message(&self) -> &'static str {
        match self {
            Self::Invalid => "invalid or excessive opaque context",
            Self::Missing => {
                "opaque context is unknown or invalid; send full text and tool context"
            }
            Self::Conflict => {
                "opaque context belongs to different accounts; send full text and tool context"
            }
            Self::Storage => "context binding storage unavailable",
        }
    }
    fn response(&self) -> Response {
        let storage = matches!(self, Self::Storage);
        (if storage { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::BAD_REQUEST },Json(json!({"error":{"type":if storage {"storage_unavailable"} else {"invalid_request_error"},"code":self.code(),"message":self.message()}}))).into_response()
    }
}

fn replay_scope(chat: &str, model: &str) -> Option<String> {
    (chat.len() == 64
        && chat
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !model.is_empty()
        && model.len() <= 256
        && model.bytes().all(|b| b.is_ascii_graphic()))
    .then(|| format!("{chat}.{model}"))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReplayRequest {
    chat: String,
    model: String,
    checkpoint: String,
}

/// Exchange an already issued, user-owned opaque proof for an account-only
/// ticket. This endpoint never submits inference.
pub(super) async fn replay_ticket(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    headers: HeaderMap,
    body: std::result::Result<Json<ReplayRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Ok(Json(body)) = body else {
        return ContextError::Invalid.response();
    };
    let Some(scope) = replay_scope(&body.chat, &body.model) else {
        return ContextError::Invalid.response();
    };
    if let Err(e) = guard::Session::open(
        &state,
        &identity,
        &json!({"prompt_cache_key":body.chat}),
        &body.model,
        None,
    )
    .await
    {
        return e.response();
    }
    let Ok(owner) = affinity::reasoning_owner(&body.checkpoint, &state.key, identity.user_id)
    else {
        return ContextError::Missing.response();
    };
    let Some(upstream) = &state.upstream else {
        return StatusCode::NO_CONTENT.into_response();
    };
    // Explicit rebuilding can be necessary even when the checkpoint's original
    // resource is usable (for example, when compacting a mixed-history fork).
    let rebuild = headers
        .get("x-exetrouter-replay-mode")
        .is_some_and(|mode| mode == "rebuild");
    let eligible = if rebuild {
        match upstream.select_replay(&body.model, owner).await {
            // A pinned project does not establish that Platform spending is
            // currently allowed for the requested model.
            Ok(account) if account.info.id < 0 => upstream
                .check_owned_platform_model(&body.model)
                .await
                .is_ok(),
            Ok(_) => true,
            Err(_) => false,
        }
    } else {
        upstream
            .replay_replacement(&body.model, owner)
            .await
            .is_some()
    };
    if !eligible {
        return StatusCode::NO_CONTENT.into_response();
    }
    match affinity::issue(
        &scope,
        affinity::Kind::Replay,
        &state.key,
        identity.user_id,
        owner,
    ) {
        Ok(ticket) => (
            StatusCode::NO_CONTENT,
            [
                ("cache-control", "no-store"),
                ("x-exetrouter-replay-ticket", ticket.as_str()),
            ],
        )
            .into_response(),
        Err(_) => ContextError::Storage.response(),
    }
}

fn replay_owner(
    state: &AppState,
    identity: &Identity,
    model: &str,
) -> std::result::Result<Option<i64>, ContextError> {
    match (&identity.replay_ticket, &identity.replay_chat) {
        (None, None) => Ok(None),
        (Some(ticket), Some(chat)) => {
            let scope = chat
                .to_str()
                .ok()
                .and_then(|chat| replay_scope(chat, model))
                .ok_or(ContextError::Invalid)?;
            let ticket = ticket.to_str().map_err(|_| ContextError::Invalid)?;
            affinity::replay_owner(ticket, &scope, &state.key, identity.user_id)
                .map(Some)
                .map_err(|_| ContextError::Missing)
        }
        _ => Err(ContextError::Invalid),
    }
}

async fn verify_replay_owner(
    upstream: &crate::upstream::Upstream,
    replay: Option<i64>,
    context: Option<i64>,
) -> std::result::Result<(), ContextError> {
    if let Some((replay, context)) = replay.zip(context).filter(|(a, b)| a != b) {
        if !upstream
            .linked_resources(replay, context)
            .await
            .map_err(|_| ContextError::Storage)?
        {
            return Err(ContextError::Conflict);
        }
    }
    Ok(())
}

async fn context_account(
    state: &AppState,
    identity: &Identity,
    payload: &Value,
) -> std::result::Result<(Option<i64>, bool), ContextError> {
    affinity::digests(&payload["input"], &state.key, identity.user_id)
        .map_err(|_| ContextError::Invalid)?;
    let mut refs = affinity::references(&payload["input"], &state.key, identity.user_id)
        .map_err(|_| ContextError::Missing)?;
    if !payload["conversation"].is_null() {
        let id = payload["conversation"]
            .as_str()
            .or_else(|| payload["conversation"]["id"].as_str())
            .ok_or(ContextError::Invalid)?;
        refs.push(
            affinity::reference(
                id,
                affinity::Kind::Conversation,
                &state.key,
                identity.user_id,
            )
            .map_err(|_| ContextError::Missing)?,
        );
    }
    if let Some(turn) = payload
        .pointer("/client_metadata/x-codex-turn-state")
        .filter(|v| !v.is_null())
    {
        let turn = affinity::reference(
            turn.as_str().ok_or(ContextError::Invalid)?,
            affinity::Kind::Turn,
            &state.key,
            identity.user_id,
        )
        .map_err(|_| ContextError::Missing)?;
        if !affinity::retired_turn(&refs, &turn) {
            refs.push(turn);
        }
    }
    if refs.is_empty() {
        return Ok((None, false));
    }
    let user = identity.user_id;
    match state
        .db
        .call(move |conn| affinity::lookup_references(conn, user, &refs))
        .await
        .map_err(|_| ContextError::Storage)?
    {
        affinity::Lookup::None => Ok((None, false)),
        affinity::Lookup::Account(id) => Ok((Some(id), false)),
        affinity::Lookup::Portable(id) => Ok((Some(id), true)),
        affinity::Lookup::Conflict => Err(ContextError::Conflict),
    }
}

// A request owns at most one short wait, and only before upstream submission.
#[derive(Default)]
struct AdmissionBackoff {
    waited: bool,
}

impl AdmissionBackoff {
    fn delay<T>(
        &mut self,
        result: &std::result::Result<T, crate::upstream::SelectError>,
    ) -> Option<Duration> {
        let Err(crate::upstream::SelectError::Backoff(until)) = result else {
            return None;
        };
        let remaining_ms = until
            .saturating_mul(1000)
            .saturating_sub(chrono::Utc::now().timestamp_millis())
            .max(0);
        if self.waited || remaining_ms > 5000 {
            return None;
        }
        self.waited = true;
        tracing::info!(event = "upstream_admission_wait", delay_ms = remaining_ms);
        Some(Duration::from_millis(remaining_ms as u64))
    }

    async fn check<T, F>(
        &mut self,
        stopped: watch::Receiver<bool>,
        mut check: impl FnMut() -> F,
    ) -> std::result::Result<T, crate::upstream::SelectError>
    where
        F: std::future::Future<Output = std::result::Result<T, crate::upstream::SelectError>>,
    {
        let result = check().await;
        let Some(delay) = self.delay(&result) else {
            return result;
        };
        tokio::select! {
            biased;
            _ = wait_for_stop(stopped) => result,
            _ = tokio::time::sleep(delay) => check().await,
        }
    }

    async fn ws_check<T, F>(
        &mut self,
        client: &mut WebSocket,
        seen: &mut Instant,
        stopped: watch::Receiver<bool>,
        mut check: impl FnMut() -> F,
    ) -> std::result::Result<std::result::Result<T, crate::upstream::SelectError>, WsInterruption>
    where
        F: std::future::Future<Output = std::result::Result<T, crate::upstream::SelectError>>,
    {
        let result = check().await;
        let Some(delay) = self.delay(&result) else {
            return Ok(result);
        };
        ws_await_operation(client, seen, stopped, async {
            tokio::time::sleep(delay).await;
            Ok(())
        })
        .await?;
        Ok(check().await)
    }
}

async fn token_is_active(state: &AppState, identity: &Identity) -> bool {
    let bearer = identity.bearer.clone();
    let key = state.key.clone();
    matches!(
        state
            .db
            .call(move |conn| authenticate(conn, &key, &bearer))
            .await,
        Ok(Some(_))
    )
}

/// Use the latest backend's reasoning on a reconnect, or the existing socket's
/// when available. A full transcript can carry both sides of the linked route.
async fn project_mixed_reasoning(
    state: &AppState,
    identity: &Identity,
    upstream: &crate::upstream::Upstream,
    payload: &mut Value,
    bound: Option<i64>,
) -> std::result::Result<(), ContextError> {
    if !crate::platform::replay_safe(payload) || !payload["previous_response_id"].is_null() {
        return Ok(());
    }
    let owners = replay_owners(state, identity, payload)?;
    let (Some(first), Some(last)) = (
        owners.iter().flatten().copied().chain(bound).min(),
        owners.iter().flatten().copied().chain(bound).max(),
    ) else {
        return Ok(());
    };
    if first == last {
        return Ok(());
    }
    if owners.iter().flatten().any(|&id| id != first && id != last)
        || !upstream
            .linked_resources(first, last)
            .await
            .map_err(|_| ContextError::Storage)?
    {
        return Err(ContextError::Conflict);
    }
    let selected = bound
        .filter(|&id| id == first || id == last)
        .unwrap_or_else(|| *owners.iter().flatten().next_back().expect("observed owner"));
    retain_reasoning(payload, owners, selected);
    Ok(())
}

fn replay_owners(
    state: &AppState,
    identity: &Identity,
    payload: &Value,
) -> std::result::Result<Vec<Option<i64>>, ContextError> {
    payload["input"]
        .as_array()
        .expect("replayable transcript")
        .iter()
        .map(|item| {
            crate::platform::replay_reasoning(item)
                .map(|proof| {
                    affinity::reasoning_owner(proof, &state.key, identity.user_id)
                        .map_err(|_| ContextError::Missing)
                })
                .transpose()
        })
        .collect()
}

fn retain_reasoning(payload: &mut Value, owners: Vec<Option<i64>>, target: i64) {
    let mut owners = owners.into_iter();
    payload["input"]
        .as_array_mut()
        .expect("replayable transcript")
        .retain(|_| owners.next().flatten().is_none_or(|id| id == target));
}

async fn select_context_account(
    upstream: &crate::upstream::Upstream,
    model: &str,
    session: Option<&str>,
    owner: Option<i64>,
    payload: &Value,
    replay: Option<i64>,
    avoid: &[i64],
) -> std::result::Result<crate::upstream::Selection, crate::upstream::SelectError> {
    if !payload["conversation"].is_null() {
        let id = owner.ok_or(crate::upstream::SelectError::UpstreamUnavailable)?;
        upstream.select_pinned(model, id).await
    } else {
        let owner = owner.or(replay);
        let selected = if replay.is_some() {
            upstream
                .select_replay(model, owner.expect("replay owner"))
                .await?
        } else {
            upstream
                .select_continuation_excluding(model, session, owner, avoid)
                .await?
        };
        if let Some(id) =
            owner.filter(|id| *id != selected.info.id && (*id < 0 || selected.info.id < 0))
        {
            if !crate::platform::transfer_safe(payload) && !crate::platform::replay_safe(payload) {
                return upstream.select_pinned(model, id).await;
            }
        }
        Ok(selected)
    }
}

fn quota_refusal(event: &Value) -> bool {
    event["type"] == "error"
        && event.get("response").is_none()
        && event.get("response_id").is_none()
        && event.get("usage").is_none()
        && ["code", "type"].iter().any(|key| {
            matches!(
                event["error"][*key].as_str(),
                Some(
                    "usage_limit_reached"
                        | "rate_limit_exceeded"
                        | "slow_down"
                        | "rate_limit_error"
                )
            )
        })
}

async fn transfer_context(
    state: &AppState,
    identity: &Identity,
    payload: &mut Value,
    previous_account: i64,
    account: &Account,
    pending: &mut Vec<Value>,
) -> std::result::Result<(), ContextError> {
    if !payload["conversation"].is_null() {
        return Err(ContextError::Conflict);
    }
    let target = account.info.id;
    if (previous_account < 0) != (target < 0) {
        if !payload["previous_response_id"].is_null()
            || !state
                .upstream
                .as_ref()
                .expect("configured upstream")
                .linked_resources(previous_account, target)
                .await
                .map_err(|_| ContextError::Storage)?
        {
            return Err(ContextError::Conflict);
        }
        if !crate::platform::transfer_safe(payload) {
            if !crate::platform::replay_safe(payload) {
                return Err(ContextError::Conflict);
            }
            let owners = replay_owners(state, identity, payload)?;
            if owners.iter().flatten().any(|&id| id != previous_account) {
                return Err(ContextError::Conflict);
            }
            retain_reasoning(payload, owners, target);
        }
    } else if target < 0 && !crate::platform::transfer_safe(payload) {
        return Err(ContextError::Conflict);
    }
    let refs = affinity::references(&payload["input"], &state.key, identity.user_id)
        .map_err(|_| ContextError::Missing)?;
    let (user, id, generation) = (identity.user_id, account.info.id, account.info.generation);
    if !affinity::can_transfer(&refs, id) {
        return Err(ContextError::Conflict);
    }
    let has_context = !refs.is_empty();
    let digests = state
        .db
        .call(move |conn| affinity::transfer_references(conn, user, id, generation, &refs))
        .await
        .map_err(|_| ContextError::Storage)?;
    if has_context {
        if pending.len() >= affinity::TRANSFER_OUTPUTS {
            return Err(ContextError::Invalid);
        }
        let item = affinity::transfer_item(&state.key, user, id, &digests)
            .map_err(|_| ContextError::Invalid)?;
        payload["input"]
            .as_array_mut()
            .ok_or(ContextError::Invalid)?
            .push(item.clone());
        pending.push(item);
    }
    if let Some(metadata) = payload
        .get_mut("client_metadata")
        .and_then(Value::as_object_mut)
    {
        metadata.remove("x-codex-turn-state");
    }
    Ok(())
}

const PLATFORM_MODEL_UNAVAILABLE: &str =
    "Platform routing unavailable for this model with the current context";

const PLATFORM_TRIGGER_UNSUPPORTED: &str =
    "Platform API requires /v1/responses/compact or client-side summary compaction";

fn has_compaction_trigger(payload: &Value) -> bool {
    payload["input"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["type"] == "compaction_trigger")
    })
}

const ULTRA_UNSUPPORTED: &str = "Ultra reasoning is unavailable; select a supported model effort";

fn requests_ultra(payload: &Value) -> bool {
    payload["reasoning"]["effort"] == "ultra"
        || payload["input"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["type"] == "configuration_update" && item["reasoning"]["effort"] == "ultra"
            })
        })
}

fn persistent_route_error(account: i64, payload: &Value) -> Option<&'static str> {
    if account < 0 && crate::platform::codex_persistent_reasoning(payload) {
        return Some("Codex Persistent mode requires a Codex subscription route");
    }
    if crate::platform::persistent_reasoning(payload) {
        if payload["background"] == true {
            return Some("Persistent reasoning requires a connected Responses client; background jobs are not supported");
        }
        if account > 0 {
            return Some("Public Persistent reasoning requires a Platform route");
        }
    }
    None
}

fn ws_unsupported_route_option(
    account: &crate::upstream::Selection,
    payload: &Value,
) -> Option<String> {
    // Keep the existing non-generating warmup refusal paths.
    let unsupported = persistent_route_error(account.info.id, payload).or_else(|| {
        (account.info.id < 0 && payload["generate"] != false && has_compaction_trigger(payload))
            .then_some(PLATFORM_TRIGGER_UNSUPPORTED)
    })?;
    Some(ws_error("unsupported_parameter", unsupported))
}

fn routing_outputs<'a>(payload: &Value, pending: &'a [Value]) -> &'a [Value] {
    // A compaction checkpoint replaces the preceding context, so it needs no
    // separate receipt and must retain its exact one-checkpoint output contract.
    if has_compaction_trigger(payload) {
        &[]
    } else {
        pending
    }
}

fn transferred_turn(state: &AppState, identity: &Identity, payload: &Value, owner: i64) -> bool {
    affinity::references(&payload["input"], &state.key, identity.user_id)
        .is_ok_and(|refs| affinity::receipt_owners(&refs).contains(&owner))
}

async fn turn_account(
    state: &AppState,
    identity: &Identity,
    turn: Option<&HeaderValue>,
) -> std::result::Result<Option<i64>, ContextError> {
    let Some(value) = turn else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| ContextError::Invalid)?;
    let item = affinity::reference(value, affinity::Kind::Turn, &state.key, identity.user_id)
        .map_err(|_| ContextError::Missing)?;
    let user = identity.user_id;
    match state
        .db
        .call(move |conn| affinity::lookup_references(conn, user, &[item]))
        .await
    {
        Ok(affinity::Lookup::Account(account)) => Ok(Some(account)),
        Ok(_) => Err(ContextError::Missing),
        Err(_) => Err(ContextError::Storage),
    }
}

fn response_metadata(headers: &HeaderMap) -> HeaderMap {
    let mut result = HeaderMap::new();
    result.extend(
        crate::quota::headers(headers, 200, chrono::Utc::now().timestamp()).response_headers(),
    );
    for name in [
        "openai-model",
        "x-openai-model",
        "x-models-etag",
        "x-reasoning-included",
    ] {
        if let Some(value) = headers.get(name) {
            if value.to_str().ok().is_some_and(|text| {
                !text.is_empty()
                    && text.len() <= 128
                    && text.bytes().all(|b| b.is_ascii_graphic())
                    && (name != "x-reasoning-included" || matches!(text, "true" | "false"))
            }) {
                result.insert(header::HeaderName::from_static(name), value.clone());
            }
        }
    }
    result
}

fn ws_response_metadata(
    headers: &HeaderMap,
    log: &RequestLog,
    observe_account: bool,
) -> std::result::Result<Option<String>, WsInterruption> {
    let mut safe = response_metadata(headers);
    if observe_account {
        safe.extend(log.account_observation());
    }
    if let Some(value) = headers.get("x-codex-turn-state") {
        let turn = value
            .to_str()
            .map_err(|_| WsInterruption::new("invalid_turn_state").at("handshake_metadata"))?;
        let turn = log
            .remember_turn(turn)
            .map_err(|_| WsInterruption::new("turn_binding_failed").at("handshake_metadata"))?;
        safe.insert(
            "x-codex-turn-state",
            HeaderValue::from_str(&turn).map_err(|_| WsInterruption::new("invalid_turn_state"))?,
        );
    }
    Ok((!safe.is_empty()).then(|| {
        let headers = safe
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_owned(),
                    json!(value.to_str().expect("validated metadata")),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        json!({"type":"response.metadata","headers":headers}).to_string()
    }))
}

pub(super) async fn http(
    state: Arc<AppState>,
    identity: Identity,
    id: RequestId,
    mut payload: Value,
    model: String,
    surface: &'static str,
    headers: HeaderMap,
) -> Response {
    let chat_request = surface == "chat_completions";
    let mut guard = match guard::Session::open(&state, &identity, &payload, &model, None).await {
        Ok(guard) => guard,
        Err(e) => return e.response(),
    };
    let chat_prefers_websocket = chat_request
        && headers
            .get("x-exetrouter-upstream-transport")
            .is_some_and(|value| value.as_bytes() == b"websocket");
    let responses_lite = match lite_mode(&identity) {
        Ok(mode) => mode,
        Err(err) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &err.to_string(),
            )
        }
    };
    let compact = surface == "responses_compact";
    let mut chat_stream = None;
    let prepared = if chat_request {
        match chat::prepare(payload) {
            Ok(request) => {
                payload = request.payload;
                chat_stream = Some(chat::Stream::new(request.include_usage));
                Ok(request.streaming)
            }
            Err(err) => return (StatusCode::BAD_REQUEST, Json(json!({"error":{"type":"invalid_request_error","code":"invalid_parameter","param":err.param,"message":err.message}}))).into_response(),
        }
    } else {
        prepare(&mut payload, compact)
    };
    let streaming = match prepared {
        Ok(value) => value,
        Err(err) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                &err.to_string(),
            )
        }
    };
    if requests_ultra(&payload) {
        return error(
            StatusCode::BAD_REQUEST,
            "unsupported_parameter",
            ULTRA_UNSUPPORTED,
        );
    }
    if enforce_fast_mode(&state, &identity, &mut payload)
        .await
        .is_err()
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "Fast mode policy unavailable",
        );
    }
    let cache = match crate::cache::prepare(
        &state.key,
        identity.user_id,
        &mut payload,
        identity.cache_hint.as_deref(),
        identity.thread_hint.as_deref(),
        None,
    ) {
        Ok(value) => value,
        Err(err) => {
            return error(StatusCode::BAD_REQUEST, err.code, &err.message);
        }
    };
    let permit = match state.generation_slots.acquire(identity.user_id) {
        Ok(permit) => permit,
        Err(full) => return concurrency_error(full),
    };
    let upstream = state
        .upstream
        .as_ref()
        .expect("configured upstream")
        .clone();
    let mut turn_state = headers.get("x-codex-turn-state").cloned();
    let mut turn_account = match turn_account(&state, &identity, turn_state.as_ref()).await {
        Ok(account) => account,
        Err(err) => return err.response(),
    };
    if let Err(err) =
        project_mixed_reasoning(&state, &identity, &upstream, &mut payload, None).await
    {
        return err.response();
    }
    if turn_account.is_some_and(|account| transferred_turn(&state, &identity, &payload, account)) {
        turn_account = None;
        turn_state = None;
        if let Some(metadata) = payload
            .get_mut("client_metadata")
            .and_then(Value::as_object_mut)
        {
            metadata.remove("x-codex-turn-state");
        }
    }
    let (mut context, portable) = match context_account(&state, &identity, &payload).await {
        Ok(context) => context,
        Err(err) => return err.response(),
    };
    if portable && turn_account.is_some() {
        context = turn_account;
    }
    let retiring_turn_account = match turn_account {
        Some(previous)
            if context.is_some_and(|id| id != previous)
                && upstream.quota_exhausted(previous).await.unwrap_or(false) =>
        {
            Some(previous)
        }
        _ => None,
    };
    if retiring_turn_account.is_some() {
        turn_account = None;
        turn_state = None;
        if let Some(metadata) = payload
            .get_mut("client_metadata")
            .and_then(Value::as_object_mut)
        {
            metadata.remove("x-codex-turn-state");
        }
    }
    if context.zip(turn_account).is_some_and(|(a, b)| a != b) {
        return ContextError::Conflict.response();
    }
    let owner = context.or(turn_account);
    let replay = match replay_owner(&state, &identity, &model) {
        Ok(replay) => replay,
        Err(err) => return err.response(),
    };
    if let Err(err) = verify_replay_owner(&upstream, replay, owner).await {
        return err.response();
    }
    let preference = cache.preferred.then_some(cache.session.as_str());
    let avoid = match guard
        .exclusions(&state, &identity, &payload, preference)
        .await
    {
        Ok(ids) => ids,
        Err(e) => return e.response(),
    };
    let mut backoff = AdmissionBackoff::default();
    let selected = backoff
        .check(state.stopped.clone(), || {
            select_context_account(
                &upstream, &model, preference, owner, &payload, replay, &avoid,
            )
        })
        .await;
    if backoff.waited && !token_is_active(&state, &identity).await {
        return error(
            StatusCode::UNAUTHORIZED,
            "authentication_error",
            "token inactive",
        );
    }
    let mut account = match selected {
        Err(crate::upstream::SelectError::UpstreamUnavailable) if !avoid.is_empty() => {
            return guard::Failure::Unknown.response()
        }
        Ok(account) => account,
        Err(crate::upstream::SelectError::ModelUnavailable) => {
            return error(
                StatusCode::NOT_FOUND,
                "model_not_found",
                "model unavailable",
            )
        }
        Err(crate::upstream::SelectError::Cooldown(until)) => return cooldown_error(until),
        Err(crate::upstream::SelectError::Backoff(until)) => return backoff_error(until, &id),
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
                "OAuth account or model catalog unavailable",
            )
        }
    };
    let trigger_requires_codex = !compact && has_compaction_trigger(&payload);
    if let Some(message) = persistent_route_error(account.info.id, &payload) {
        return error(StatusCode::BAD_REQUEST, "unsupported_parameter", message);
    }
    if trigger_requires_codex && account.info.id < 0 {
        return error(
            StatusCode::BAD_REQUEST,
            "unsupported_parameter",
            PLATFORM_TRIGGER_UNSUPPORTED,
        );
    }
    let ownership = owner.or(replay);
    let platform = if ownership.is_some() {
        PlatformAdmission::Linked
    } else {
        PlatformAdmission::Ordinary
    };
    if let Err(e) = guard
        .verify(
            &state,
            &identity,
            &account,
            &payload,
            platform,
            &cache.identity_session,
        )
        .await
    {
        return e.response();
    }
    let mut pending_routing = Vec::new();
    if let Some(previous) = owner.filter(|&id| id != account.info.id) {
        if let Err(err) = transfer_context(
            &state,
            &identity,
            &mut payload,
            previous,
            &account,
            &mut pending_routing,
        )
        .await
        {
            return err.response();
        }
        turn_state = None;
    }
    let same_pair = replay.is_some() || ownership.is_some_and(|id| id < 0);
    let migration_source = ownership.filter(|&source| source != account.info.id);
    let mut dispatch_payload =
        match upstream_responses_payload(&payload, &state.key, identity.user_id, account.info.id) {
            Ok(value) => value,
            Err(_) => return ContextError::Missing.response(),
        };
    let mut log = match RequestLog::begin(
        &state,
        record(
            &identity,
            &id,
            &account,
            &model,
            surface,
            if streaming { "http_sse" } else { "http_json" },
            guard.id,
        ),
        if compact && account.info.id < 0 {
            "platform_http_json"
        } else if chat_prefers_websocket {
            "websocket"
        } else {
            "http_sse"
        },
        &account,
        routing_outputs(&payload, &pending_routing),
        platform,
        [migration_source, retiring_turn_account],
    )
    .await
    {
        Ok(log) => log,
        Err(failure) => return failure.response(&id),
    };
    let session = cache.identity_session;
    let thread = cache.thread;
    let stopped = state.stopped.clone();
    let mut fallback = false;
    let socket = if chat_prefers_websocket
        && account.info.id > 0
        && !crate::upstream::prefer_http(&dispatch_payload)
    {
        tokio::select! {
            _=wait_for_stop(stopped.clone())=> {
                let _=log.finish("interrupted", Counters::default()).await;
                return error(StatusCode::SERVICE_UNAVAILABLE, "service_stopping", "service stopping");
            },
            socket=upstream.websocket(&account,(&session,&thread),true,&dispatch_payload,responses_lite).instrument(tracing::info_span!("upstream_handshake", request_id=%id.0))=>match socket {
                Ok((socket, headers))=>{log.buffering.headers(&headers);Some(socket)},
                Err(crate::upstream::SocketError::Cooldown(until))=> {
                    let _=log.finish("local_rejected", Counters::default()).await;
                    return cooldown_error(until);
                },
                Err(crate::upstream::SocketError::Storage)=> {
                    let _=log.finish("storage_error", Counters::default()).await;
                    return error(StatusCode::SERVICE_UNAVAILABLE,"storage_unavailable","quota storage unavailable");
                },
                Err(crate::upstream::SocketError::Backoff(until))=> {let _=log.finish("local_rejected",Counters::default()).await;return backoff_error(until, &id);},
                Err(crate::upstream::SocketError::Authentication)=> {let _=log.finish("local_rejected",Counters::default()).await;return error(StatusCode::BAD_GATEWAY,"upstream_authentication_error","upstream credentials rejected; a separate new request may refresh them");},
                Err(_)=> {
                    log.transport="http_sse";
                    fallback=true;
                    tracing::info!(event="websocket_handshake_failed",request_id=%id.0,fallback="upstream_http");
                    None
                }
            },
        }
    } else {
        if log.transport == "websocket" {
            log.transport = "http_sse";
        }
        None
    };
    let mut response_turn_state: Option<HeaderValue> = None;
    let mut response_headers = HeaderMap::new();
    let mut source = if let Some(mut socket) = socket {
        dispatch_payload["type"] = json!("response.create");
        // Streaming is inherent to response.create; Codex WS rejects the HTTP
        // stream parameter. Keep it only when using the HTTP fallback below.
        dispatch_payload
            .as_object_mut()
            .expect("validated payload")
            .remove("stream");
        if let Err(failure) = log.sent().await {
            let _ = log
                .finish(failure.usage_status(), Counters::default())
                .await;
            return failure.response(&id);
        }
        let reason = if migration_source.is_some() {
            "transfer"
        } else {
            "none"
        };
        ACTIVE.with(|m| m.start(&log.id, "full", reason, false));
        let sent = tokio::select! {
            biased;
            _=guard.cancelled()=>{let _=log.finish("interrupted",Counters::default()).await;return guard::Failure::Terminated.response();},
            _=wait_for_stop(stopped.clone())=>Err(WsInterruption::new("service_stopping")),
            sent=send_upstream(&mut socket,UpstreamMessage::Text(dispatch_payload.to_string().into()))=>sent,
        };
        drop(dispatch_payload);
        if let Err(failure) = sent {
            log.ws_interrupted(&failure.at("request_write"), None);
            if !*stopped.borrow() {
                let _ = log
                    .health(Some(crate::health::Rejection::Temporary), "transport")
                    .await;
            }
            let _ = log.finish("interrupted", Counters::default()).await;
            return error(
                StatusCode::BAD_GATEWAY,
                "upstream_connection_error",
                "upstream write failed",
            );
        }
        Source::WebSocket(Box::new(socket))
    } else {
        let prepare_post = |account: &Account, body: &Value, turn_state: Option<&HeaderValue>| {
            upstream.prepare_post(
                account,
                if compact && account.info.id < 0 {
                    "responses/compact"
                } else {
                    "responses"
                },
                body,
                Some((&session, &thread)),
                crate::upstream::InferenceHeaders {
                    turn_state,
                    responses_lite,
                },
            )
        };
        let dispatch_turn = turn_state
            .as_ref()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| affinity::upstream_turn(v, &state.key, identity.user_id).ok())
            .and_then(|v| HeaderValue::from_str(&v).ok());
        let request = match prepare_post(&account, &dispatch_payload, dispatch_turn.as_ref()) {
            Ok(request) => request,
            Err(_) => {
                let _ = log.finish("local_rejected", Counters::default()).await;
                return error(
                    StatusCode::BAD_GATEWAY,
                    "upstream_connection_error",
                    "upstream request preparation failed",
                );
            }
        };
        drop(dispatch_payload);
        let mut raw_len = traffic::body_len(&request);
        let mut request = upstream.encode_post(&account, request).await;
        if let Err(failure) = log.sent().await {
            let _ = log
                .finish(failure.usage_status(), Counters::default())
                .await;
            return failure.response(&id);
        }
        let mut excluded = Vec::new();
        let response = 'http_attempt: loop {
            let retry = log.id != id.0;
            ACTIVE.with(|m| {
                m.start(
                    &log.id,
                    if retry { "replay" } else { "full" },
                    if retry {
                        "quota"
                    } else if fallback {
                        "handshake"
                    } else if migration_source.is_some() {
                        "transfer"
                    } else if chat_prefers_websocket && account.info.id > 0 {
                        "size"
                    } else {
                        "none"
                    },
                    retry,
                )
            });
            traffic::count(|c| {
                c.upstream_out = raw_len;
                c.http_encoded = Some(traffic::body_len(&request));
            });
            let response = tokio::select! {
                biased;
                _=guard.cancelled()=>{let _=log.finish("interrupted",Counters::default()).await;return guard::Failure::Terminated.response();},
                _=wait_for_stop(stopped.clone())=>Err("service stopping".into()),
                response=upstream.submit_post(&account,request,log.health_order)=>response,
            };
            let response = match response {
                Ok(response) => response,
                Err(error_cause) => {
                    log.post_failed(error_cause.as_ref());
                    let _ = log.finish("interrupted", Counters::default()).await;
                    return error(
                        StatusCode::BAD_GATEWAY,
                        "upstream_connection_error",
                        "upstream interrupted",
                    );
                }
            };
            log.buffering.headers(response.headers());
            response_headers = response_metadata(response.headers());
            log.request_id = response
                .headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .filter(|v| v.len() <= 256)
                .map(str::to_owned);
            let now = chrono::Utc::now().timestamp();
            if !response.status().is_success() {
                let status = response.status();
                let headers = response.headers().clone();
                // Backend validation evolves independently of the router. Read a
                // bounded structured error without logging or persisting its body.
                let body = tokio::time::timeout(
                    Duration::from_secs(5),
                    traffic::inference_json(response, 65_536),
                )
                .await
                .ok()
                .and_then(std::result::Result::ok);
                log.rejected(body.as_ref(), Some(status.as_u16()));
                let quota_saved = log
                    .quota(
                        crate::quota::http(&headers, status.as_u16(), body.as_ref(), now),
                        now,
                    )
                    .await;
                let accounted = log.finish("upstream_rejected", Counters::default()).await;
                let mut refusal = body.clone().unwrap_or(Value::Null);
                if let Some(object) = refusal.as_object_mut() {
                    object.insert("type".into(), json!("error"));
                }
                'platform_refusal: {
                    if quota_saved.is_ok()
                        && accounted.is_ok()
                        && status.as_u16() == 429
                        && payload["conversation"].is_null()
                        && quota_refusal(&refusal)
                        && upstream
                            .account_enabled(account.info.id)
                            .await
                            .unwrap_or(false)
                    {
                        excluded.push(account.info.id);
                        if excluded.len() < 4 {
                            if let Ok(alternate) = upstream
                                .select_after_quota_excluding(
                                    &model,
                                    account.info.id,
                                    &excluded,
                                    same_pair,
                                    &avoid,
                                )
                                .await
                            {
                                if persistent_route_error(alternate.info.id, &payload).is_some() {
                                    break 'platform_refusal;
                                }
                                if (account.info.id < 0 || alternate.info.id < 0)
                                    && !crate::platform::transfer_safe(&payload)
                                    && !crate::platform::replay_safe(&payload)
                                {
                                    break 'platform_refusal;
                                }
                                if trigger_requires_codex && alternate.info.id < 0 {
                                    return error(
                                        StatusCode::BAD_REQUEST,
                                        "unsupported_parameter",
                                        PLATFORM_TRIGGER_UNSUPPORTED,
                                    );
                                }
                                if let Err(e) = guard
                                    .verify(
                                        &state,
                                        &identity,
                                        &alternate,
                                        &payload,
                                        PlatformAdmission::Linked,
                                        &session,
                                    )
                                    .await
                                {
                                    return e.response();
                                }
                                let previous = account.info.id;
                                if let Err(err) = transfer_context(
                                    &state,
                                    &identity,
                                    &mut payload,
                                    previous,
                                    &alternate,
                                    &mut pending_routing,
                                )
                                .await
                                {
                                    return err.response();
                                }
                                let Ok(dispatch) = upstream_responses_payload(
                                    &payload,
                                    &state.key,
                                    identity.user_id,
                                    alternate.info.id,
                                ) else {
                                    break 'platform_refusal;
                                };
                                let Ok(next_request) = prepare_post(&alternate, &dispatch, None)
                                else {
                                    break 'platform_refusal;
                                };
                                drop(dispatch);
                                raw_len = traffic::body_len(&next_request);
                                let next_request =
                                    upstream.encode_post(&alternate, next_request).await;
                                let mut next_log = match RequestLog::begin(
                                    &state,
                                    record(
                                        &identity,
                                        &RequestId::new(),
                                        &alternate,
                                        &model,
                                        surface,
                                        if streaming { "http_sse" } else { "http_json" },
                                        guard.id,
                                    ),
                                    if compact && alternate.info.id < 0 {
                                        "platform_http_json"
                                    } else {
                                        "http_sse"
                                    },
                                    &alternate,
                                    routing_outputs(&payload, &pending_routing),
                                    PlatformAdmission::Linked,
                                    [Some(previous), None],
                                )
                                .await
                                {
                                    Ok(log) => log,
                                    Err(_) => break 'platform_refusal,
                                };
                                if let Err(failure) = next_log.sent().await {
                                    let _ = next_log
                                        .finish(failure.usage_status(), Counters::default())
                                        .await;
                                    break 'platform_refusal;
                                }
                                account = alternate;
                                request = next_request;
                                log = next_log;
                                tracing::info!(event="upstream_http_quota_retry",
                                    request_id=%id.0, attempt_request_id=%log.id);
                                continue 'http_attempt;
                            }
                        }
                    }
                }
                return http_refusal(status, &headers);
            }
            break response;
        };
        let now = chrono::Utc::now().timestamp();
        // The successful inference must still be drained and accounted for if
        // quota persistence fails; it cannot safely be retried.
        let _ = log
            .quota(
                crate::quota::headers(response.headers(), response.status().as_u16(), now),
                now,
            )
            .await;
        if compact && account.info.id < 0 {
            return platform_compact(
                response,
                &mut log,
                stopped.clone(),
                identity.observe_account,
                &guard,
            )
            .await;
        }
        // The Codex backend can omit Content-Type. Its missing header must not
        // discard a possibly completed inference: the bounded SSE decoder and
        // response lifecycle below still validate the actual event stream.
        if response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                !s.split(';')
                    .next()
                    .unwrap_or(s)
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
        {
            tracing::error!(event="upstream_protocol_rejected",upstream_status=response.status().as_u16(),request_id=%log.id);
            let _ = log
                .health(Some(crate::health::Rejection::Temporary), "protocol")
                .await;
            let _ = log.finish("invalid_response", Counters::default()).await;
            return error(
                StatusCode::BAD_GATEWAY,
                "upstream_protocol_error",
                "expected an SSE stream",
            );
        }
        if let Some(value) = response.headers().get("x-codex-turn-state") {
            response_turn_state = value
                .to_str()
                .ok()
                .and_then(|v| log.remember_turn(v).ok())
                .and_then(|v| HeaderValue::from_str(&v).ok());
        }
        tracing::info!(event="upstream_stream_opened",request_id=%log.id,turn_state_returned=response_turn_state.is_some());
        Source::Http(response)
    };
    let observation = identity.observe_account.then(|| log.account_observation());
    let (send, receive) = mpsc::channel::<Bytes>(crate::payload::SSE_QUEUE_CHUNKS);
    let (mut json_send, json_receive) = tokio::sync::oneshot::channel::<Result<JsonReply>>();
    state.jobs.spawn(ACTIVE.scope(ACTIVE.with(Clone::clone),async move {
        let _permit = permit;
        let _selection = account;
        let mut decoder = SseDecoder::default();
        let mut output = (!streaming || chat_request).then(super::output::CompletionOutput::default);
        let mut terminal = None;
        let mut end_reason = "terminal_event";
        let mut chat_done_queued = false;
        let process = async {
            loop {
                let frames = tokio::select! {
                    _=wait_for_stop(stopped.clone())=>{end_reason="service_stopping";return Err("service stopping".into());},
                    _=send.closed(),if streaming=>{end_reason="downstream_closed";return Err("client disconnected".into());},
                    _=json_send.closed(),if !streaming=>return Err("client disconnected".into()),
                    frames=source.next(&mut decoder)=>match frames {
                        Ok(Some(frames))=>Some(frames),
                        Ok(None)=> {
                            end_reason="upstream_eof";
                            log.interrupted("upstream_eof", None);
                            let _=log.health(Some(crate::health::Rejection::Temporary),"transport").await;
                            None
                        },
                        Err(err)=> {
                            end_reason="upstream_read_error";
                            if let Some(failure) = err.downcast_ref::<WsInterruption>() {
                                log.ws_interrupted(failure, None);
                            } else if let Some(http) = err.downcast_ref::<reqwest::Error>() {
                                let reason = if http.is_timeout() { "read_timeout" } else { "upstream_read_error" };
                                log.interrupted(reason, Some(crate::upstream::http_error_kind(http)));
                            } else {
                                log.interrupted("upstream_invalid_sse_event", None);
                            }
                            if !err.downcast_ref::<WsInterruption>().is_some_and(WsInterruption::request_too_large) {
                                let _=log.health(Some(crate::health::Rejection::Temporary),"transport").await;
                            }
                            return Err(err);
                        }
                    },
                };
                let Some(frames) = frames else {
                    if !decoder.is_empty() {
                        return Err("upstream stream ended inside an SSE event".into());
                    }
                    return Err("upstream stream ended without a terminal event".into());
                };
                for mut frame in frames {
                    let mut routing = Vec::new();
                    let ended = match &mut frame.event {
                        Some(event) => {
                            let ended=log.observe(event).await.inspect_err(|_| end_reason="event_observation_failed")?;
                            routing=log.project_routing(event).inspect_err(|_| end_reason="routing_projection_failed")?;
                            frame.wire = format!("event: {}\ndata: {}\n\n", event["type"].as_str().unwrap_or("error"), event).into_bytes();
                            if let Some(output)=&mut output {output.observe(event).inspect_err(|_| end_reason="output_assembly_failed")?;}
                            if let Some(output)=&mut output {for event in &mut routing {output.observe(event).inspect_err(|_| end_reason="output_assembly_failed")?;}}
                            ended
                        },
                        None => false,
                    };
                    if ended && !streaming {
                        if log.authentication_rejected {terminal=Some(JsonReply::Authentication);return Ok(());}
                        if let Some(until) = log.rejection_until {
                            terminal = Some(JsonReply::Quota(until));
                            return Ok(());
                        }
                        if let Some((status, value)) = frame.event.as_ref().and_then(backend_event_error) {
                            if chat_request || frame.event.as_ref().is_some_and(|event| event["type"] == "error") {
                                terminal = Some(JsonReply::BackendError(status, value));
                                return Ok(());
                            }
                        }
                        let value = frame
                            .event
                            .as_ref()
                            .and_then(|event| event.get("response"))
                            .cloned();
                        terminal = if compact {
                            Some(super::output::compaction(&value.ok_or("upstream returned no response")?)?)
                        } else if chat_request {
                            Some(chat::completion(
                                &value.ok_or("upstream returned no response")?,
                            )?)
                        } else {
                            value
                        }
                        .map(JsonReply::Response);
                    }
                    if streaming {
                        let chunks = match (&mut chat_stream, &frame.event) {
                            (adapter,_) if log.authentication_rejected=>vec![if adapter.is_some() {format!("data: {}\n\n",ws_error("upstream_authentication_error","upstream credentials rejected")).into_bytes()} else {sse_error("upstream_authentication_error","upstream credentials rejected").into_bytes()}],
                            (Some(_), Some(_)) if ended && log.rejection_until.is_some() => {
                                vec![format!(
                                    "data: {}\n\n",
                                    cooldown_frame(log.rejection_until.expect("checked"))
                                )
                                .into_bytes()]
                            }
                            (Some(_), Some(event)) if backend_event_error(event).is_some() => {
                                vec![format!("data: {}\n\n", backend_event_error(event).expect("checked").1).into_bytes()]
                            }
                            (Some(adapter), Some(event)) => adapter.event(event).inspect_err(|_| end_reason="chat_projection_failed")?,
                            (Some(_), None) => Vec::new(),
                            (None, _) => vec![frame.wire],
                        };
                        for chunk in chunks {
                            let done = chat_request && chunk == b"data: [DONE]\n\n";
                            queue_sse_chunk(&send, Bytes::from(chunk)).await.inspect_err(|&reason| end_reason = reason)?;
                            chat_done_queued |= done;
                        }
                        if !chat_request {
                            for event in routing {
                                let wire = format!("event: {}\ndata: {}\n\n", event["type"].as_str().expect("routing event"), event);
                                queue_sse_chunk(&send, Bytes::from(wire)).await.inspect_err(|&reason| end_reason = reason)?;
                            }
                        }
                    }
                    if ended {
                        return Ok(());
                    }
                }
            }
        };
        let result:Result<()>=tokio::select!{
            biased;
            _=guard.cancelled()=>Err("session terminated".into()),
            r=process=>r,
        };
        if guard.dead(){
            let _=log.finish("interrupted",Counters::default()).await;
            let failure=guard::Failure::Terminated;
            if streaming {let _=tokio::time::timeout(Duration::from_secs(1),send.send(failure.stream(chat_request))).await;}
            else {let _=json_send.send(Ok(JsonReply::BackendError(StatusCode::FORBIDDEN,json!({"error":failure.error()}))));}
            return;
        }
        if streaming {
            let (last_event_kind, _, last_event_age_ms) = log.last_event.fields(Instant::now());
            tracing::info!(event="http_sse_finished", request_id=%log.id, upstream_transport=log.transport,
                reason=end_reason, last_event_kind, last_event_age_ms, events_seen=log.events_seen,
                output_seen=log.output_seen, upstream_completed_seen=log.last_event.response_completed_seen,
                chat_done_queued=chat_request.then_some(chat_done_queued));
        }
        let too_large = result.as_ref().err().is_some_and(|error| {
            error.downcast_ref::<WsInterruption>().is_some_and(WsInterruption::request_too_large)
        });
        if result.is_err() {
            let _ = log.finish("interrupted", Counters::default()).await;
            if streaming {
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    send.send(Bytes::from(if too_large && chat_request {
                        format!("data: {}\n\n", ws_error(UPSTREAM_SIZE_CODE, UPSTREAM_SIZE_MESSAGE)).into_bytes()
                    } else if too_large {
                        sse_error(UPSTREAM_SIZE_CODE, UPSTREAM_SIZE_MESSAGE).into_bytes()
                    } else if chat_request {
                        chat::stream_error()
                    } else {
                        sse_error(
                            "upstream_interrupted",
                            "stream interrupted; do not retry blindly",
                        )
                        .into_bytes()
                    })),
                )
                .await;
            }
        }
        let _ = json_send.send(if too_large {
            Ok(JsonReply::MessageTooLarge)
        } else if result.is_ok() {
            terminal.ok_or("upstream returned no response".into())
        } else {
            Err("upstream interrupted".into())
        });
    }));
    let mut response = if streaming {
        let body = Body::from_stream(futures_util::stream::unfold(
            receive,
            |mut receive| async move {
                next_sse_chunk(&mut receive, Duration::from_secs(15))
                    .await
                    .map(|chunk| (Ok::<_, std::convert::Infallible>(chunk), receive))
            },
        ));
        (
            [
                (header::CONTENT_TYPE, "text/event-stream"),
                (header::CACHE_CONTROL, "no-cache"),
                (header::HeaderName::from_static("x-accel-buffering"), "no"),
            ],
            body,
        )
            .into_response()
    } else {
        drop(receive);
        match json_receive.await {
            Ok(Ok(JsonReply::Response(value))) => Json(value).into_response(),
            Ok(Ok(JsonReply::BackendError(status, value))) => (status, Json(value)).into_response(),
            Ok(Ok(JsonReply::Quota(until))) => cooldown_error(until),
            Ok(Ok(JsonReply::Authentication)) => error(
                StatusCode::BAD_GATEWAY,
                "upstream_authentication_error",
                "upstream credentials rejected; a separate new request may refresh them",
            ),
            Ok(Ok(JsonReply::MessageTooLarge)) => error(
                StatusCode::PAYLOAD_TOO_LARGE,
                UPSTREAM_SIZE_CODE,
                UPSTREAM_SIZE_MESSAGE,
            ),
            _ => error(
                StatusCode::BAD_GATEWAY,
                "upstream_interrupted",
                "upstream response interrupted",
            ),
        }
    };
    response.headers_mut().extend(response_headers);
    if let Some(observation) = observation.filter(|_| response.status().is_success()) {
        response.headers_mut().extend(observation);
    }
    if let Some(value) = response_turn_state {
        response.headers_mut().insert("x-codex-turn-state", value);
    }
    response
}

fn http_refusal(status: StatusCode, headers: &HeaderMap) -> Response {
    let mut failure = if status == StatusCode::UNAUTHORIZED {
        error(
            StatusCode::BAD_GATEWAY,
            "upstream_authentication_error",
            "upstream credentials rejected; a separate new request may refresh them",
        )
    } else {
        error(status, "upstream_rejected", "upstream rejected the request")
    };
    if let Some(value) = headers.get("retry-after") {
        failure.headers_mut().insert("retry-after", value.clone());
    }
    failure
}

pub(super) async fn embeddings(
    state: Arc<AppState>,
    identity: Identity,
    id: RequestId,
    payload: Value,
    model: String,
) -> Response {
    let Some(upstream) = &state.upstream else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "upstream_unavailable",
            "Platform route unavailable",
        );
    };
    if payload["input"].is_null() {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "input is required",
        );
    }
    let _permit = match state.generation_slots.acquire(identity.user_id) {
        Ok(permit) => permit,
        Err(full) => return concurrency_error(full),
    };
    let account = match upstream.select_embedding(&model).await {
        Ok(account) => account,
        Err(crate::upstream::SelectError::Cooldown(until)) => return cooldown_error(until),
        Err(crate::upstream::SelectError::Backoff(until)) => return backoff_error(until, &id),
        Err(crate::upstream::SelectError::ModelUnavailable) => {
            return error(
                StatusCode::NOT_FOUND,
                "model_not_found",
                "embedding model unavailable",
            )
        }
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
                "Platform route unavailable",
            )
        }
    };
    let Ok(request) =
        upstream.prepare_post(&account, "embeddings", &payload, None, Default::default())
    else {
        return error(
            StatusCode::BAD_GATEWAY,
            "upstream_connection_error",
            "upstream request preparation failed",
        );
    };
    let mut log = match RequestLog::begin(
        &state,
        record(
            &identity,
            &id,
            &account,
            &model,
            "embeddings",
            "http_json",
            None,
        ),
        "platform_http_json",
        &account,
        &[],
        PlatformAdmission::Ordinary,
        [None, None],
    )
    .await
    {
        Ok(log) => log,
        Err(failure) => return failure.response(&id),
    };
    if let Err(failure) = log.sent().await {
        let _ = log
            .finish(failure.usage_status(), Counters::default())
            .await;
        return failure.response(&id);
    }
    ACTIVE.with(|m| m.start(&log.id, "full", "none", false));
    traffic::count(|c| {
        c.upstream_out = traffic::body_len(&request);
        c.http_encoded = Some(c.upstream_out);
    });
    let response = tokio::select! {
        _=wait_for_stop(state.stopped.clone())=>Err("service stopping".into()),
        response=upstream.submit_post(&account,request,log.health_order)=>response,
    };
    let Ok(response) = response.inspect_err(|error| log.post_failed(error.as_ref())) else {
        let _ = log.finish("interrupted", Counters::default()).await;
        return error(
            StatusCode::BAD_GATEWAY,
            "upstream_connection_error",
            "upstream interrupted",
        );
    };
    log.buffering.headers(response.headers());
    let status = response.status();
    if !status.is_success() {
        let headers = response.headers().clone();
        let body = tokio::time::timeout(
            Duration::from_secs(5),
            traffic::inference_json(response, 65536),
        )
        .await
        .ok()
        .and_then(Result::ok);
        log.rejected(body.as_ref(), Some(status.as_u16()));
        let now = chrono::Utc::now().timestamp();
        let _ = log
            .quota(
                crate::quota::http(&headers, status.as_u16(), body.as_ref(), now),
                now,
            )
            .await;
        if log
            .finish("upstream_rejected", Counters::default())
            .await
            .is_err()
        {
            return ContextError::Storage.response();
        }
        return http_refusal(status, &headers);
    }
    let read = tokio::select! {
        _=wait_for_stop(state.stopped.clone())=>Err("service stopping".into()),
        value=traffic::inference_json(response,crate::payload::PROJECTED_OUTPUT_BYTES)=>value,
    };
    let Ok(value) = read else {
        let _ = log.finish("interrupted", Counters::default()).await;
        return error(
            StatusCode::BAD_GATEWAY,
            "upstream_protocol_error",
            "embedding response unavailable",
        );
    };
    let input = value
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_i64)
        .filter(|v| *v >= 0);
    let valid = value["object"] == "list"
        && value["model"] == model
        && value["data"].as_array().is_some_and(|rows| {
            !rows.is_empty()
                && rows.iter().all(|row| {
                    row["object"] == "embedding"
                        && row["index"].is_u64()
                        && (row["embedding"].as_str().is_some_and(|s| !s.is_empty())
                            || row["embedding"]
                                .as_array()
                                .is_some_and(|v| !v.is_empty() && v.iter().all(Value::is_number)))
                })
        });
    let counters = Counters {
        input,
        output: Some(0),
        cached_input: Some(0),
        reasoning_output: Some(0),
    };
    if log
        .finish(
            if valid {
                "completed"
            } else {
                "invalid_response"
            },
            counters,
        )
        .await
        .is_err()
    {
        return ContextError::Storage.response();
    }
    if !valid {
        return error(
            StatusCode::BAD_GATEWAY,
            "upstream_protocol_error",
            "invalid embedding response",
        );
    }
    let _ = log.health(None, "success").await;
    unary_json(value, &log, identity.observe_account)
}

/// Public Platform compaction is unary and may retain visible messages beside
/// its checkpoint. Do not project it through Codex's single-checkpoint adapter.
async fn platform_compact(
    response: reqwest::Response,
    log: &mut RequestLog,
    stopped: watch::Receiver<bool>,
    observe_account: bool,
    guard: &guard::Session,
) -> Response {
    let read = tokio::select! {
        biased;
        _=guard.cancelled()=>{let _=log.finish("interrupted",Counters::default()).await;return guard::Failure::Terminated.response();},
        _=wait_for_stop(stopped)=>Err("service stopping".into()),
        value=traffic::inference_json(response,crate::payload::PROJECTED_OUTPUT_BYTES)=>value,
    };
    let mut value = match read {
        Ok(value) => value,
        Err(_) => {
            let _ = log.finish("interrupted", Counters::default()).await;
            return error(
                StatusCode::BAD_GATEWAY,
                "upstream_protocol_error",
                "compaction response unavailable",
            );
        }
    };
    let counters = Counters::from_json(value.get("usage"));
    let valid = value["object"] == "response.compaction"
        && value["id"].as_str().is_some_and(|id| {
            !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
        })
        && value["output"].as_array().is_some_and(|items| {
            items.len() <= 16384
                && items
                    .iter()
                    .filter(|item| {
                        item["type"] == "compaction"
                            && item["encrypted_content"]
                                .as_str()
                                .is_some_and(|s| !s.is_empty())
                    })
                    .count()
                    == 1
        });
    if !valid || counters.is_err() {
        let _ = log
            .finish("invalid_response", counters.unwrap_or_default())
            .await;
        return error(
            StatusCode::BAD_GATEWAY,
            "upstream_protocol_error",
            "invalid compaction response",
        );
    }
    log.response_id = value["id"].as_str().map(str::to_owned);
    if log
        .finish("completed", counters.expect("validated counters"))
        .await
        .is_err()
    {
        return ContextError::Storage.response();
    }
    let _ = log.health(None, "success").await;
    if log.remember(&mut value["output"]).is_err() {
        return error(
            StatusCode::BAD_GATEWAY,
            "upstream_protocol_error",
            "invalid compaction context",
        );
    }
    unary_json(value, log, observe_account)
}

fn unary_json(value: Value, log: &RequestLog, observe_account: bool) -> Response {
    let mut response = Json(value).into_response();
    if observe_account {
        response.headers_mut().extend(log.account_observation());
    }
    response
}

enum Source {
    Http(reqwest::Response),
    WebSocket(Box<UpstreamSocket>),
}

impl Source {
    async fn next(&mut self, decoder: &mut SseDecoder) -> Result<Option<Vec<SseFrame>>> {
        match self {
            Self::Http(response) => response
                .chunk()
                .await
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?
                .map(|chunk| {
                    traffic::count(|c| c.upstream_in += chunk.len());
                    decoder.push(&chunk)
                })
                .transpose(),
            Self::WebSocket(socket) => {
                match tokio::time::timeout(crate::upstream::INFERENCE_IDLE_TIMEOUT, socket.next())
                    .await
                    .map_err(|_| WsInterruption::new("read_timeout"))?
                    .transpose()
                    .map_err(|err| WsInterruption::transport("upstream_read_error", &err))?
                {
                    Some(UpstreamMessage::Text(text)) => {
                        traffic::count(|c| c.upstream_in += text.len());
                        let event = serde_json::from_str(&text)
                            .map_err(|_| WsInterruption::new("upstream_invalid_event"))?;
                        Ok(Some(vec![SseFrame {
                            wire: Vec::new(),
                            event: Some(event),
                        }]))
                    }
                    Some(UpstreamMessage::Ping(bytes)) => {
                        send_upstream(socket, UpstreamMessage::Pong(bytes)).await?;
                        Ok(Some(Vec::new()))
                    }
                    Some(UpstreamMessage::Pong(_)) => Ok(Some(Vec::new())),
                    Some(UpstreamMessage::Close(frame)) => Err(WsInterruption {
                        close_code: frame.map(|frame| u16::from(frame.code)),
                        ..WsInterruption::new("upstream_close")
                    }
                    .into()),
                    None => Err(WsInterruption::new("upstream_eof").into()),
                    _ => Err(WsInterruption::new("upstream_unexpected_frame").into()),
                }
            }
        }
    }
}

// The downstream protocol remains native WS. Only the selected account's
// upstream transport changes; no worker or replay queue. Recovery uses the
// separately bounded, transient continuation window.
enum WsSource<'a> {
    WebSocket(&'a mut UpstreamSocket),
    Http {
        response: reqwest::Response,
        decoder: SseDecoder,
        pending: VecDeque<SseFrame>,
    },
    Rejected(Option<Value>),
}

enum WsIncoming {
    Message(UpstreamMessage),
    HttpActivity,
}

impl<'a> WsSource<'a> {
    async fn http(
        response: reqwest::Response,
        log: &mut RequestLog,
    ) -> std::result::Result<(Self, HeaderMap), WsInterruption> {
        log.buffering.headers(response.headers());
        log.request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .filter(|v| v.len() <= 256)
            .map(str::to_owned);
        let now = chrono::Utc::now().timestamp();
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let body = tokio::time::timeout(
                Duration::from_secs(5),
                traffic::inference_json(response, 65_536),
            )
            .await
            .ok()
            .and_then(std::result::Result::ok);
            log.rejected(body.as_ref(), Some(status));
            let observation = crate::quota::http(&headers, status, body.as_ref(), now);
            let until = observation.cooldown_until();
            log.rejection_until = until;
            log.authentication_rejected = status == 401;
            let saved = log.quota(observation, now).await.is_ok();
            let accounted = log
                .finish("upstream_rejected", Counters::default())
                .await
                .is_ok();
            let mut refusal = body.unwrap_or(Value::Null);
            if let Some(body) = refusal.as_object_mut() {
                body.insert("type".into(), json!("error"));
            }
            let code = if status == 429 && saved && accounted && quota_refusal(&refusal) {
                "usage_limit_reached"
            } else {
                "upstream_rejected"
            };
            // Never echo an HTTP error body. Keep only status, a fixed code and
            // validated numeric retry information for native error handling.
            let mut event = json!({"type":"error","status":status,"error":{"code":code,"type":code,"message":"upstream rejected the request"}});
            if let Some(until) = until {
                event["headers"] =
                    json!({"retry-after":until.saturating_sub(now).max(0).to_string()});
            }
            return Ok((Self::Rejected(Some(event)), HeaderMap::new()));
        }
        let _ = log
            .quota(crate::quota::headers(response.headers(), 200, now), now)
            .await;
        if response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                !s.split(';')
                    .next()
                    .unwrap_or(s)
                    .trim()
                    .eq_ignore_ascii_case("text/event-stream")
            })
        {
            let _ = log
                .health(Some(crate::health::Rejection::Temporary), "protocol")
                .await;
            return Err(WsInterruption::new("upstream_invalid_content_type"));
        }
        let headers = response.headers().clone();
        Ok((
            Self::Http {
                response,
                decoder: SseDecoder::default(),
                pending: VecDeque::new(),
            },
            headers,
        ))
    }

    async fn next(&mut self) -> std::result::Result<Option<WsIncoming>, WsInterruption> {
        match self {
            Self::WebSocket(socket) => socket
                .next()
                .await
                .transpose()
                .map(|message| {
                    message.map(|msg| {
                        if let UpstreamMessage::Text(ref t) = msg {
                            traffic::count(|c| c.upstream_in += t.len());
                        }
                        WsIncoming::Message(msg)
                    })
                })
                .map_err(|error| WsInterruption::transport("upstream_read_error", &error)),
            Self::Rejected(event) => Ok(event
                .take()
                .map(|event| WsIncoming::Message(UpstreamMessage::Text(event.to_string().into())))),
            Self::Http {
                response,
                decoder,
                pending,
            } => {
                if let Some(frame) = pending.pop_front() {
                    return Ok(Some(match frame.event {
                        Some(event) => {
                            WsIncoming::Message(UpstreamMessage::Text(event.to_string().into()))
                        }
                        None => WsIncoming::HttpActivity,
                    }));
                }
                let chunk = response.chunk().await.map_err(|error| WsInterruption {
                    transport_error_kind: Some(crate::upstream::http_error_kind(&error)),
                    ..WsInterruption::new(if error.is_timeout() {
                        "read_timeout"
                    } else {
                        "upstream_read_error"
                    })
                })?;
                let Some(chunk) = chunk else {
                    if !decoder.is_empty() {
                        return Err(WsInterruption::new("upstream_incomplete_sse_event"));
                    }
                    return Ok(None);
                };
                traffic::count(|c| c.upstream_in += chunk.len());
                pending.extend(
                    decoder
                        .push(&chunk)
                        .map_err(|_| WsInterruption::new("upstream_invalid_sse_event"))?,
                );
                Ok(Some(WsIncoming::HttpActivity))
            }
        }
    }

    async fn control(
        &mut self,
        message: UpstreamMessage,
    ) -> std::result::Result<(), WsInterruption> {
        if let Self::WebSocket(socket) = self {
            send_upstream(socket, message).await?;
        }
        Ok(())
    }

    fn deadline(&self, liveness: &WsLiveness) -> Instant {
        if matches!(self, Self::WebSocket(_)) {
            liveness.deadline()
        } else {
            liveness.last_frame + crate::upstream::INFERENCE_IDLE_TIMEOUT
        }
    }
}

async fn ws_client_control(
    client: &mut WebSocket,
    incoming: Option<std::result::Result<Message, axum::Error>>,
) -> std::result::Result<(), WsInterruption> {
    match incoming {
        Some(Ok(Message::Ping(bytes))) => send_client_message(client, Message::Pong(bytes))
            .await
            .map_err(|failure| failure.at("client_pong_write")),
        Some(Ok(Message::Pong(_))) => Ok(()),
        Some(Ok(Message::Close(frame))) => Err(WsInterruption {
            close_code: frame.map(|frame| frame.code),
            ..WsInterruption::new("client_close")
        }),
        None => Err(WsInterruption::new("client_eof")),
        Some(Err(_)) => Err(WsInterruption::new("client_read_error")),
        Some(Ok(Message::Text(_))) => Err(WsInterruption::new("client_concurrent_request")),
        Some(Ok(Message::Binary(_))) => Err(WsInterruption::new("client_invalid_frame")),
    }
}

// Keep servicing the client during backoff, HTTP preparation and submission.
async fn ws_await_operation<T>(
    client: &mut WebSocket,
    client_seen: &mut Instant,
    stopped: watch::Receiver<bool>,
    operation: impl std::future::Future<Output = std::result::Result<T, WsInterruption>>,
) -> std::result::Result<T, WsInterruption> {
    tokio::pin!(operation);
    let mut heartbeat = tokio::time::interval(WS_PING_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    heartbeat.tick().await;
    loop {
        tokio::select! {
            result = &mut operation => return result,
            _ = wait_for_stop(stopped.clone()) => return Err(WsInterruption::new("service_stopping")),
            _ = heartbeat.tick() => {
                send_client_message(client, Message::Ping(Bytes::new())).await?;
                send_client(client, json!({"type":"ping"}).to_string()).await?;
            },
            incoming = client.next() => {
                *client_seen = Instant::now();
                ws_client_control(client, incoming).await?;
            }
        }
    }
}

fn ws_error(code: &str, message: &str) -> String {
    json!({"type":"error","error":{"type":code,"code":code,"message":message}}).to_string()
}

fn concurrency_error(full: limits::Full) -> Response {
    error(
        if full == limits::Full::User {
            StatusCode::TOO_MANY_REQUESTS
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        full.code(),
        full.message(),
    )
}
fn sse_error(code: &str, message: &str) -> String {
    // Keep the generic error for existing SDK readers; Codex recognizes the
    // terminal response.failed envelope rather than arbitrary error events.
    let failed = json!({"type":"response.failed","response":{"status":"failed","error":{"type":code,"code":code,"message":message}}});
    format!(
        "event: error\ndata: {}\n\nevent: response.failed\ndata: {failed}\n\n",
        ws_error(code, message)
    )
}

fn cooldown_frame(until: i64) -> Value {
    json!({"type":"error","status":429,"error":{"type":"upstream_cooldown","code":"upstream_cooldown","message":"upstream limit reached; wait before starting a new request","retry_after":until.saturating_sub(chrono::Utc::now().timestamp()).max(0)}})
}

fn backoff_frame(until: i64) -> Value {
    json!({"type":"error","status":503,"error":{"type":"upstream_backoff","code":"upstream_backoff","message":"upstream account temporarily unavailable; wait before starting a new request","retry_after":until.saturating_sub(chrono::Utc::now().timestamp()).max(0)}})
}
fn backoff_error(until: i64, id: &RequestId) -> Response {
    tracing::info!(event="upstream_request_deferred",request_id=%id.0,
        reason="operational_backoff",retry_after=until.saturating_sub(chrono::Utc::now().timestamp()).max(0));
    let value = backoff_frame(until);
    let retry = value["error"]["retry_after"].to_string();
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error":value["error"]})),
    )
        .into_response();
    if let Ok(retry) = retry.parse() {
        response.headers_mut().insert(header::RETRY_AFTER, retry);
    }
    response
}

fn ws_migration_source_error(failure: crate::upstream::SelectError) -> String {
    match failure {
        crate::upstream::SelectError::Backoff(until) => backoff_frame(until).to_string(),
        _ => ws_error(
            "upstream_unavailable",
            "source account unavailable for context transfer",
        ),
    }
}

fn cooldown_error(until: i64) -> Response {
    let value = cooldown_frame(until);
    let retry = value["error"]["retry_after"].to_string();
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({"error":value["error"]})),
    )
        .into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        retry.parse().expect("nonnegative integer"),
    );
    response
}

pub(super) async fn websocket(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    Extension(id): Extension<RequestId>,
    ws: std::result::Result<
        WebSocketUpgrade,
        axum::extract::ws::rejection::WebSocketUpgradeRejection,
    >,
) -> Response {
    tracing::info!(event="client_websocket_upgrade_received",client_connection_id=%id.0);
    let Some(upstream) = state.upstream.as_ref().cloned() else {
        return unavailable_get().await;
    };
    let ws = match ws {
        Ok(ws) => ws,
        Err(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "WebSocket upgrade required",
            )
        }
    };
    let permit = match state.websocket_slots.acquire(identity.user_id) {
        Ok(permit) => permit,
        Err(full) => return concurrency_error(full),
    };
    match AdmissionBackoff::default()
        .check(state.stopped.clone(), || upstream.check_available())
        .await
    {
        Ok(()) => {}
        Err(crate::upstream::SelectError::Cooldown(until)) => return cooldown_error(until),
        Err(crate::upstream::SelectError::Backoff(until)) => return backoff_error(until, &id),
        Err(_) => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
                "OAuth account unavailable",
            )
        }
    }
    let jobs = state.jobs.clone();
    let upgrade_id = id.clone();
    // Axum exposes usize rather than Option<usize>; usize::MAX disables its
    // default message/frame ceilings without imposing a router context limit.
    ws.max_message_size(usize::MAX)
        .max_frame_size(usize::MAX)
        .on_failed_upgrade(move |_| {
            tracing::info!(event="client_websocket_upgrade_failed",client_connection_id=%upgrade_id.0);
        })
        .on_upgrade(move |client| {
            jobs.track_future(ws_loop(
                client,
                WsSession {
                    state,
                    identity,
                    upstream,
                    client_connection_id: id,
                    _permit: permit,
                },
            ))
        })
}

async fn send_client(
    client: &mut WebSocket,
    value: String,
) -> std::result::Result<(), WsInterruption> {
    let len = value.len();
    send_client_message(client, Message::Text(value.into())).await?;
    traffic::count(|c| c.client_out += len);
    Ok(())
}

async fn send_client_message(
    client: &mut WebSocket,
    message: Message,
) -> std::result::Result<(), WsInterruption> {
    tokio::time::timeout(Duration::from_secs(10), client.send(message))
        .await
        .map_err(|_| WsInterruption::new("client_write_timeout"))?
        .map_err(|_| WsInterruption::new("client_write_error"))
}

async fn send_upstream(
    socket: &mut UpstreamSocket,
    message: UpstreamMessage,
) -> std::result::Result<(), WsInterruption> {
    if let UpstreamMessage::Text(ref t) = message {
        traffic::count(|c| {
            c.upstream_out = t.len();
            c.deflate = socket.compressed;
            c.reused.get_or_insert(false);
        });
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        if socket.compressed {
            // Raw continuation frames bypass Tungstenite's negotiated message
            // compressor. Send the whole message through its RFC 7692 encoder.
            // This changes wire encoding only, never input content or context.
            return socket.send(message).await;
        }
        if let UpstreamMessage::Text(text) = message {
            use codex_websocket::tungstenite::protocol::{
                frame::coding::{Data, OpCode},
                frame::Frame,
            };
            // Fragment one text message, not the request/context. Receivers
            // reassemble identical UTF-8 bytes even across character boundaries.
            // Flushing each fragment also bounds the socket's write buffer.
            let bytes = Bytes::from(text);
            let chunk = crate::payload::UPSTREAM_WS_FRAME_BYTES;
            for start in (0..bytes.len()).step_by(chunk) {
                let end = start.saturating_add(chunk).min(bytes.len());
                let opcode = OpCode::Data(if start == 0 {
                    Data::Text
                } else {
                    Data::Continue
                });
                socket
                    .send(UpstreamMessage::Frame(Frame::message(
                        bytes.slice(start..end),
                        opcode,
                        end == bytes.len(),
                    )))
                    .await?;
            }
            if bytes.is_empty() {
                socket.send(UpstreamMessage::Text("".into())).await?;
            }
            Ok(())
        } else {
            socket.send(message).await
        }
    })
    .await
    .map_err(|_| WsInterruption::new("upstream_write_timeout"))?
    .map_err(|error| WsInterruption::transport("upstream_write_error", &error))
}

struct WsSession {
    state: Arc<AppState>,
    identity: Identity,
    upstream: Arc<Upstream>,
    client_connection_id: RequestId,
    _permit: limits::Permit,
}

// Fixed reasons and generated IDs only; never retain frame or close-reason text.
struct ClientWsLog {
    id: RequestId,
    opened: Instant,
    frames: u64,
    reason: &'static str,
    close_code: Option<u16>,
}

impl ClientWsLog {
    fn handshake_span(&self) -> tracing::Span {
        tracing::info_span!("upstream_handshake", client_connection_id=%self.id.0, frame_sequence=self.frames)
    }

    fn handshake_unavailable(&self, message: &str) -> String {
        let detail = format!(
            "{message}; reconnect with full context (client_connection_id={}, frame_sequence={})",
            self.id.0, self.frames
        );
        ws_error("upstream_websocket_unavailable", &detail)
    }
}

impl Drop for ClientWsLog {
    fn drop(&mut self) {
        tracing::info!(event="client_websocket_closed",client_connection_id=%self.id.0,
            duration_ms=self.opened.elapsed().as_millis() as u64,frames_received=self.frames,
            reason=self.reason,close_code=self.close_code);
    }
}

struct WsBinding {
    account: crate::upstream::Selection,
    connection: Option<ResponsesConnection>,
    metadata: Option<HeaderMap>,
    // At most one bounded idle metadata notification, delivered after created.
    pending_metadata: Option<String>,
    connection_id: RequestId,
    connected: Instant,
    idle_since: Instant,
    finished: u64,
    responses: HashSet<String>,
}

impl WsBinding {
    fn new(
        account: crate::upstream::Selection,
        connection: ResponsesConnection,
        metadata: HeaderMap,
    ) -> Self {
        Self {
            account,
            connection: Some(connection),
            metadata: Some(metadata),
            pending_metadata: None,
            connection_id: RequestId::new(),
            connected: Instant::now(),
            idle_since: Instant::now(),
            finished: 0,
            responses: HashSet::new(),
        }
    }

    async fn close(&mut self) {
        if let Some(ResponsesConnection::WebSocket(mut socket)) = self.connection.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
        }
        self.metadata = None;
        self.pending_metadata = None;
    }

    fn idle_closed(&self, failure: &WsInterruption) {
        tracing::info!(event="upstream_websocket_idle_closed",connection_id=%self.connection_id.0,
            connection_age_ms=self.connected.elapsed().as_millis() as u64,
            finished_requests=self.finished, reason=failure.reason,
            transport_error_kind=failure.transport_error_kind,close_code=failure.close_code);
    }
}

fn restore_incremental_input(payload: &mut Value, previous: Option<Value>, delta_len: usize) {
    if let Some(previous) = previous {
        let input = payload["input"].as_array_mut().expect("expanded input");
        let delta = input.split_off(input.len() - delta_len);
        payload["input"] = Value::Array(delta);
        payload["previous_response_id"] = previous;
    }
}

enum WsDispatch {
    Native(UpstreamMessage),
    Http(Box<reqwest::Request>),
}

fn prepare_ws_dispatch(
    upstream: &Upstream,
    state: &AppState,
    identity: &Identity,
    payload: &Value,
    account: &Account,
    http_session: Option<(&str, &str)>,
    responses_lite: bool,
) -> std::result::Result<WsDispatch, WsInterruption> {
    let mut dispatch =
        upstream_responses_payload(payload, &state.key, identity.user_id, account.info.id)
            .map_err(|_| WsInterruption::new("context_proof_invalid"))?;
    let Some(session) = http_session else {
        return Ok(WsDispatch::Native(UpstreamMessage::Text(
            dispatch.to_string().into(),
        )));
    };
    let body = dispatch.as_object_mut().expect("validated request");
    body.remove("type");
    if body.get("generate") == Some(&Value::Bool(true)) {
        body.remove("generate");
    }
    body.insert("stream".into(), json!(true));
    let turn = dispatch
        .pointer("/client_metadata/x-codex-turn-state")
        .and_then(Value::as_str)
        .map(HeaderValue::from_str)
        .transpose()
        .map_err(|_| WsInterruption::new("invalid_turn_state"))?;
    let request = upstream
        .prepare_post(
            account,
            "responses",
            &dispatch,
            Some(session),
            crate::upstream::InferenceHeaders {
                turn_state: turn.as_ref(),
                responses_lite,
            },
        )
        .map_err(|_| WsInterruption::new("request_preparation_failed"))?;
    Ok(WsDispatch::Http(Box::new(request)))
}

async fn ws_loop(mut client: WebSocket, session: WsSession) {
    let WsSession {
        state,
        identity,
        upstream,
        client_connection_id,
        _permit,
    } = session;
    tracing::info!(event="client_websocket_opened",client_connection_id=%client_connection_id.0);
    let mut client_log = ClientWsLog {
        id: client_connection_id,
        opened: Instant::now(),
        frames: 0,
        reason: "session_ended",
        close_code: None,
    };
    let mut responses = HashSet::new();
    let mut retired_accounts = HashSet::new();
    let mut binding: Option<WsBinding> = None;
    let mut last_model = None;
    let mut window: Option<super::continuation::Window> = None;
    let mut idle_log: Option<RequestLog> = None;
    let mut ws_scope = None;
    let mut guard = guard::Session::default();
    let stopped = state.stopped.clone();
    let mut idle_deadline = Instant::now() + WS_CLIENT_IDLE;
    let mut client_seen = Instant::now();
    let mut keepalive = tokio::time::interval(WS_PING_INTERVAL);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    keepalive.tick().await;
    'frames: loop {
        let message = loop {
            let retirement = binding
                .as_ref()
                .filter(|bound| {
                    matches!(bound.connection, Some(ResponsesConnection::WebSocket(_)))
                        && window.is_some()
                })
                .map(|bound| ws_retirement_deadline(bound.connected, bound.idle_since));
            tokio::select! {
                // Consume queued upstream closure before a simultaneously ready new request.
                biased;
                _=guard.cancelled()=>{guard::Failure::Terminated.close(&mut client).await;break 'frames;},
                _ = wait_for_stop(stopped.clone()) => {
                    client_log.reason = "service_stopping";
                    break 'frames;
                },
                _ = tokio::time::sleep_until(idle_deadline.into()) => {
                    client_log.reason = "client_idle_timeout";
                    break 'frames;
                },
                _ = tokio::time::sleep_until((client_seen + WS_PRE_RESPONSE_SILENCE).into()) => {
                    client_log.reason = "client_liveness_timeout";
                    break 'frames;
                },
                _ = async {
                    match retirement {
                        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let bound = binding.as_mut().expect("retirement binding");
                    let reason = if bound.connected.elapsed() >= WS_UPSTREAM_MAX_AGE {
                        "connection_max_age"
                    } else { "connection_idle_expired" };
                    bound.idle_closed(&WsInterruption::new(reason));
                    bound.close().await;
                },
                _ = keepalive.tick() => {
                    if send_client_message(&mut client, Message::Ping(Bytes::new())).await.is_err() {
                        client_log.reason = "client_ping_write_failed";
                        break 'frames;
                    }
                },
                incoming = async {
                    match binding.as_mut().and_then(|bound| bound.connection.as_mut()).and_then(ResponsesConnection::socket_mut) {
                        Some(socket) => socket.next().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let bound = binding.as_mut().expect("polled binding");
                    let failure = match incoming {
                        Some(Ok(UpstreamMessage::Ping(bytes))) => {
                            send_upstream(bound.connection.as_mut().and_then(ResponsesConnection::socket_mut).expect("polled socket"), UpstreamMessage::Pong(bytes))
                                .await.err()
                        }
                        Some(Ok(UpstreamMessage::Pong(_))) => None,
                        Some(Ok(UpstreamMessage::Text(text))) => {
                            let event = serde_json::from_str::<Value>(&text).ok();
                            if let Some(mut event) = event.filter(|event| matches!(event["type"].as_str(),
                                Some("ping" | "codex.rate_limits" | "codex.response.metadata" | "response.metadata" | "responsesapi.websocket_timing"))) {
                                if let Some(log) = &mut idle_log {
                                    if log.observe(&mut event).await.is_err() {
                                        bound.idle_closed(&WsInterruption::new("event_observation_failed"));
                                        break 'frames;
                                    }
                                }
                                if matches!(event["type"].as_str(), Some("codex.response.metadata" | "response.metadata")) {
                                    if text.len() > 64 * 1024 {
                                        bound.idle_closed(&WsInterruption::new("idle_metadata_capacity_exceeded"));
                                        break 'frames;
                                    }
                                    bound.pending_metadata = Some(event.to_string());
                                } else if send_client(&mut client, text.to_string()).await.is_err() {
                                    break 'frames;
                                }
                                None
                            } else {
                                // Never treat a late terminal/error as a refusal of the next request.
                                bound.idle_closed(&WsInterruption::new("upstream_unexpected_idle_event"));
                                break 'frames;
                            }
                        }
                        Some(Ok(UpstreamMessage::Close(frame))) => Some(WsInterruption {
                            close_code: frame.map(|frame| u16::from(frame.code)),
                            ..WsInterruption::new("upstream_close")
                        }),
                        Some(Err(error)) => Some(WsInterruption::transport("upstream_read_error", &error)),
                        None => Some(WsInterruption::new("upstream_eof")),
                        _ => {
                            bound.idle_closed(&WsInterruption::new("upstream_invalid_frame"));
                            break 'frames;
                        }
                    };
                    if let Some(failure) = failure {
                        bound.idle_closed(&failure);
                        bound.close().await;
                    }
                }
                incoming = client.next() => match incoming {
                    Some(Ok(message)) => {
                        client_seen = Instant::now();
                        break message;
                    },
                    Some(Err(_)) => {
                        client_log.reason = "client_read_error";
                        break 'frames;
                    },
                    None => {
                        client_log.reason = "client_eof";
                        break 'frames;
                    },
                },
            }
        };
        let text = match message {
            Message::Text(text) => text,
            Message::Close(frame) => {
                client_log.reason = "client_close";
                client_log.close_code = frame.map(|frame| frame.code);
                break;
            }
            Message::Ping(bytes) => {
                if send_client_message(&mut client, Message::Pong(bytes))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
            Message::Pong(_) => continue,
            _ => {
                let _ = send_client(
                    &mut client,
                    ws_error("invalid_request_error", "text JSON frames required"),
                )
                .await;
                continue;
            }
        };
        client_log.frames = client_log.frames.saturating_add(1);
        idle_deadline = Instant::now() + WS_CLIENT_IDLE;
        let frame_received = Instant::now();
        let frame_len = text.len();
        tracing::info!(event="client_websocket_frame_received",client_connection_id=%client_log.id.0,
            frame_sequence=client_log.frames,frame_bytes=text.len());
        if !token_is_active(&state, &identity).await {
            let _ = send_client(
                &mut client,
                ws_error(
                    "authentication_error",
                    "token inactive or authentication storage unavailable",
                ),
            )
            .await;
            break;
        }
        let mut payload: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(_) => {
                let _ = send_client(
                    &mut client,
                    ws_error("invalid_request_error", "invalid JSON frame"),
                )
                .await;
                continue;
            }
        };
        let valid = payload.as_object().is_some_and(|body| {
            body.get("type").and_then(Value::as_str) == Some("response.create")
                && body.get("input").is_some_and(Value::is_array)
        });
        if !valid {
            let _ = send_client(
                &mut client,
                ws_error(
                    "invalid_request_error",
                    "expected response.create with input array",
                ),
            )
            .await;
            continue;
        }
        if requests_ultra(&payload) {
            let _ = send_client(
                &mut client,
                ws_error("unsupported_parameter", ULTRA_UNSUPPORTED),
            )
            .await;
            continue;
        }
        let responses_lite = match lite_mode(&identity) {
            Ok(mode) => mode,
            Err(err) => {
                let _ = send_client(
                    &mut client,
                    ws_error("invalid_request_error", &err.to_string()),
                )
                .await;
                continue;
            }
        };
        let incremental = payload["previous_response_id"].is_string();
        if let Some(previous) = payload.get("previous_response_id").filter(|v| !v.is_null()) {
            if !previous.as_str().is_some_and(|id| responses.contains(id)) {
                let _ = send_client(
                    &mut client,
                    ws_error(
                        "previous_response_not_found",
                        "response is not owned by this connection",
                    ),
                )
                .await;
                continue;
            }
        }
        let Some(model) = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            let _ = send_client(
                &mut client,
                ws_error("invalid_request_error", "model is required"),
            )
            .await;
            continue;
        };
        guard = match guard::Session::open(&state, &identity, &payload, &model, Some(&guard)).await
        {
            Ok(g) => g,
            Err(e) => {
                e.close(&mut client).await;
                break 'frames;
            }
        };
        let replay = match replay_owner(&state, &identity, &model) {
            Ok(replay) => replay,
            Err(err) => {
                let _ = send_client(&mut client, ws_error(err.code(), err.message())).await;
                continue;
            }
        };
        normalize_messages(&mut payload);
        if enforce_fast_mode(&state, &identity, &mut payload)
            .await
            .is_err()
        {
            let _ = send_client(
                &mut client,
                ws_error("storage_unavailable", "Fast mode policy unavailable"),
            )
            .await;
            continue;
        }
        let body = payload.as_object_mut().expect("validated object");
        body.entry("store").or_insert(json!(false));
        body.entry("instructions").or_insert(json!(""));
        body.remove("stream");
        let cache = match crate::cache::prepare(
            &state.key,
            identity.user_id,
            &mut payload,
            identity.cache_hint.as_deref(),
            identity.thread_hint.as_deref(),
            ws_scope.as_ref(),
        ) {
            Ok(value) => value,
            Err(err) => {
                if send_client(&mut client, ws_error(err.code, &err.message))
                    .await
                    .is_err()
                {
                    break;
                }
                continue;
            }
        };
        let scoped_identity = (cache.identity_session.as_str(), cache.thread.as_str());
        let permit = match state.generation_slots.acquire(identity.user_id) {
            Ok(permit) => permit,
            Err(full) => {
                let _ = send_client(&mut client, ws_error(full.code(), full.message())).await;
                continue;
            }
        };
        tracing::info!(event="client_websocket_generation_admitted",client_connection_id=%client_log.id.0,
            frame_sequence=client_log.frames,duration_ms=frame_received.elapsed().as_millis() as u64);
        if retired_accounts.len() >= 1024 {
            let _ = send_client(
                &mut client,
                ws_error(
                    "context_recovery_unavailable",
                    "connection recovery capacity reached; reconnect with full context",
                ),
            )
            .await;
            break 'frames;
        }
        let preference = cache.preferred.then_some(cache.session.as_str());
        let avoid = match guard
            .exclusions(&state, &identity, &payload, preference)
            .await
        {
            Ok(ids) => ids,
            Err(e) => {
                e.close(&mut client).await;
                break 'frames;
            }
        };
        let mut rejected_accounts = Vec::new();
        let mut pending_routing = Vec::new();
        let mut backoff = AdmissionBackoff::default();
        let mut migration_source = None;
        let (mut provisional, owned_context, same_pair) = {
            let mut provisional = None;
            let mut frame_turn = match payload.pointer("/client_metadata/x-codex-turn-state") {
                None | Some(Value::Null) => identity.turn_state.clone(),
                Some(Value::String(value)) => match HeaderValue::from_str(value) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        let _ = send_client(
                            &mut client,
                            ws_error("invalid_request_error", "invalid turn state"),
                        )
                        .await;
                        continue 'frames;
                    }
                },
                _ => {
                    let _ = send_client(
                        &mut client,
                        ws_error("invalid_request_error", "invalid turn state"),
                    )
                    .await;
                    continue 'frames;
                }
            };
            let mut owner = match turn_account(&state, &identity, frame_turn.as_ref()).await {
                Ok(owner) => owner,
                Err(err) => {
                    let _ = send_client(&mut client, ws_error(err.code(), err.message())).await;
                    continue 'frames;
                }
            };
            if owner.is_some_and(|id| {
                retired_accounts.contains(&id) || transferred_turn(&state, &identity, &payload, id)
            }) {
                owner = None;
                frame_turn = None;
                if let Some(metadata) = payload
                    .get_mut("client_metadata")
                    .and_then(Value::as_object_mut)
                {
                    metadata.remove("x-codex-turn-state");
                }
            }
            // Codex replays its first turn token even after an authorized transfer.
            // Authenticate and discard retired state before comparing it with the
            // replacement account's opaque output in a full-context request.
            if let Err(err) = project_mixed_reasoning(
                &state,
                &identity,
                &upstream,
                &mut payload,
                binding.as_ref().map(|b| b.account.info.id),
            )
            .await
            {
                let _ = send_client(&mut client, ws_error(err.code(), err.message())).await;
                continue 'frames;
            }
            let (mut context, portable) = match context_account(&state, &identity, &payload).await {
                Ok(context) => context,
                Err(err) => {
                    if send_client(&mut client, ws_error(err.code(), err.message()))
                        .await
                        .is_err()
                    {
                        break 'frames;
                    }
                    if matches!(err, ContextError::Storage) {
                        break 'frames;
                    }
                    continue 'frames;
                }
            };
            if portable {
                if let Some(bound) = &binding {
                    context = Some(bound.account.info.id);
                } else if owner.is_some() {
                    context = owner;
                }
            }
            if context.zip(owner).is_some_and(|(a, b)| a != b) {
                let _ = send_client(
                    &mut client,
                    ws_error(
                        "context_account_mismatch",
                        "turn state and opaque context belong to different accounts",
                    ),
                )
                .await;
                continue 'frames;
            }
            let context = context.or(owner);
            if let Err(err) = verify_replay_owner(&upstream, replay, context).await {
                let _ = send_client(&mut client, ws_error(err.code(), err.message())).await;
                continue 'frames;
            }
            if let Some(value) = &frame_turn {
                let metadata = payload
                    .as_object_mut()
                    .expect("validated object")
                    .entry("client_metadata")
                    .or_insert_with(|| json!({}));
                let Some(metadata) = metadata.as_object_mut() else {
                    let _ = send_client(
                        &mut client,
                        ws_error("invalid_request_error", "client_metadata must be an object"),
                    )
                    .await;
                    continue 'frames;
                };
                metadata.insert(
                    "x-codex-turn-state".into(),
                    json!(value.to_str().expect("validated turn state")),
                );
            }
            if binding
                .as_ref()
                .is_some_and(|binding| context.is_some_and(|id| id != binding.account.info.id))
            {
                if send_client(
                    &mut client,
                    ws_error(
                        "context_account_mismatch",
                        "opaque context belongs to a different account than this connection",
                    ),
                )
                .await
                .is_err()
                {
                    break 'frames;
                }
                continue 'frames;
            }
            let same_pair = replay.is_some()
                || context.is_some_and(|id| id < 0)
                || binding
                    .as_ref()
                    .is_some_and(|bound| bound.account.info.id < 0);
            'migration: {
                if let Some(bound) = &binding {
                    let id = bound.account.info.id;
                    let disabled = match upstream.account_enabled(id).await {
                        Ok(enabled) => !enabled,
                        Err(_) => {
                            let _ = send_client(
                                &mut client,
                                ws_error("storage_unavailable", "account availability unavailable"),
                            )
                            .await;
                            continue 'frames;
                        }
                    };
                    let prefer_codex = if id < 0
                        && payload["conversation"].is_null()
                        && !crate::platform::persistent_reasoning(&payload)
                    {
                        upstream
                            .recovered_codex(&model, id)
                            .await
                            .filter(|a| !avoid.contains(&a.info.id))
                    } else {
                        None
                    };
                    let exhausted = upstream.quota_exhausted(id).await.unwrap_or(false);
                    let model_unavailable = id > 0
                        && last_model.as_deref() != Some(model.as_str())
                        && !disabled
                        && !exhausted
                        && matches!(
                            upstream.validate(&bound.account, &model).await,
                            Err(crate::upstream::SelectError::ModelUnavailable)
                        );
                    if prefer_codex.is_some()
                        || disabled
                        || exhausted
                        || model_unavailable
                        || upstream.threshold_reached(id).await.unwrap_or(false)
                        || upstream
                            .routing_preempted(&model, id)
                            .await
                            .unwrap_or(false)
                    {
                        let selected = match prefer_codex {
                            Some(account) => Ok(account),
                            None => {
                                select_context_account(
                                    &upstream,
                                    &model,
                                    None,
                                    Some(id),
                                    &payload,
                                    replay,
                                    &avoid,
                                )
                                .await
                            }
                        };
                        if let Ok(account) = selected {
                            if account.info.id != id {
                                if account.info.id < 0 && payload["generate"] == false {
                                    let _ = send_client(
                                        &mut client,
                                        ws_error(
                                            "unsupported_parameter",
                                            "Platform HTTP does not support non-generating warmup",
                                        ),
                                    )
                                    .await;
                                    continue 'frames;
                                }
                                if let Some(error) = ws_unsupported_route_option(&account, &payload)
                                {
                                    let _ = send_client(&mut client, error).await;
                                    continue 'frames;
                                }
                                let crosses_resource = (id < 0) != (account.info.id < 0);
                                let required = disabled
                                    || model_unavailable
                                    || upstream.quota_exhausted(id).await.unwrap_or(true);
                                let previous = payload
                                    .get("previous_response_id")
                                    .filter(|value| !value.is_null())
                                    .cloned();
                                let delta_len = payload["input"].as_array().map_or(0, Vec::len);
                                if payload
                                    .get("previous_response_id")
                                    .is_some_and(|v| !v.is_null())
                                    && !window
                                        .as_ref()
                                        .is_some_and(|history| history.expand(&mut payload))
                                {
                                    // An automatic soft preference must not interrupt an
                                    // otherwise usable session without recovery history.
                                    if !required {
                                        break 'migration;
                                    }
                                    let code = if crosses_resource
                                        || bound
                                            .connection
                                            .as_ref()
                                            .is_some_and(ResponsesConnection::is_http)
                                    {
                                        "previous_response_not_found"
                                    } else {
                                        "context_recovery_unavailable"
                                    };
                                    let _ = send_client(&mut client, ws_error(code, "account unavailable; full current context required before switching accounts")).await;
                                    continue 'frames;
                                }
                                // Recovering an incremental request can restore a trigger.
                                if previous.is_some() {
                                    if let Some(error) =
                                        ws_unsupported_route_option(&account, &payload)
                                    {
                                        let _ = send_client(&mut client, error).await;
                                        continue 'frames;
                                    }
                                }
                                if crosses_resource
                                    && !crate::platform::transfer_safe(&payload)
                                    && !crate::platform::replay_safe(&payload)
                                {
                                    if required {
                                        let err = ContextError::Conflict;
                                        let _ = send_client(
                                            &mut client,
                                            ws_error(err.code(), err.message()),
                                        )
                                        .await;
                                        continue 'frames;
                                    }
                                    restore_incremental_input(&mut payload, previous, delta_len);
                                    break 'migration;
                                }
                                // Keep only bounded routing metadata to restore a soft
                                // transfer whose handshake fails, never clone full history.
                                let old_turn = payload
                                    .get_mut("client_metadata")
                                    .and_then(Value::as_object_mut)
                                    .and_then(|metadata| metadata.remove("x-codex-turn-state"));
                                let replacement = if required {
                                    upstream
                                        .connect_with_quota_fallback(
                                            account,
                                            &model,
                                            scoped_identity,
                                            &mut affinity::upstream_payload(
                                                &payload,
                                                &state.key,
                                                identity.user_id,
                                            )
                                            .expect("validated context"),
                                            responses_lite,
                                            same_pair,
                                            &avoid,
                                        )
                                        .instrument(client_log.handshake_span())
                                        .await
                                } else {
                                    // A proactive preference may fall back to the existing
                                    // healthy connection if its alternative refuses the handshake.
                                    upstream
                                        .connect(
                                            &account,
                                            scoped_identity,
                                            &affinity::upstream_payload(
                                                &payload,
                                                &state.key,
                                                identity.user_id,
                                            )
                                            .expect("validated context"),
                                            responses_lite,
                                        )
                                        .instrument(client_log.handshake_span())
                                        .await
                                        .map(|(socket, metadata)| (account, socket, metadata))
                                };
                                match replacement {
                                    Ok((account, socket, metadata)) => {
                                        // A native handshake can select Platform after a quota refusal.
                                        if let Some(error) =
                                            ws_unsupported_route_option(&account, &payload)
                                        {
                                            let _ = send_client(&mut client, error).await;
                                            continue 'frames;
                                        }
                                        let replacement_id = account.info.id;
                                        // Handshake fallback can return to the original account.
                                        if replacement_id != id {
                                            if let Err(err) = transfer_context(
                                                &state,
                                                &identity,
                                                &mut payload,
                                                id,
                                                &account,
                                                &mut pending_routing,
                                            )
                                            .await
                                            {
                                                let _ = send_client(
                                                    &mut client,
                                                    ws_error(err.code(), err.message()),
                                                )
                                                .await;
                                                continue 'frames;
                                            }
                                            migration_source = Some(id);
                                        }
                                        provisional =
                                            Some(WsBinding::new(account, socket, metadata));
                                        frame_turn = None;
                                    }
                                    Err(ref failure)
                                        if !required
                                            && !matches!(
                                                failure,
                                                crate::upstream::SocketError::Storage
                                            )
                                            && upstream.select_pinned(&model, id).await.is_ok() =>
                                    {
                                        restore_incremental_input(
                                            &mut payload,
                                            previous,
                                            delta_len,
                                        );
                                        if let Some(turn) = old_turn {
                                            payload["client_metadata"]
                                                .as_object_mut()
                                                .expect("validated metadata")
                                                .insert("x-codex-turn-state".into(), turn);
                                        }
                                        break 'migration;
                                    }
                                    Err(crate::upstream::SocketError::Cooldown(until)) => {
                                        let _ = send_client(
                                            &mut client,
                                            cooldown_frame(until).to_string(),
                                        )
                                        .await;
                                        continue 'frames;
                                    }
                                    Err(_) => {
                                        let _ = send_client(
                                            &mut client,
                                            client_log.handshake_unavailable(
                                                "replacement handshake failed before inference",
                                            ),
                                        )
                                        .await;
                                        continue 'frames;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if binding.is_none() {
                let selected = match backoff
                    .ws_check(&mut client, &mut client_seen, stopped.clone(), || {
                        select_context_account(
                            &upstream, &model, preference, context, &payload, replay, &avoid,
                        )
                    })
                    .await
                {
                    Ok(result) => result,
                    Err(failure) => {
                        client_log.reason = failure.reason;
                        break 'frames;
                    }
                };
                let account = match selected {
                    Err(crate::upstream::SelectError::UpstreamUnavailable) if !avoid.is_empty() => {
                        guard::Failure::Unknown.close(&mut client).await;
                        break 'frames;
                    }
                    Ok(account) => account,
                    Err(crate::upstream::SelectError::Cooldown(until)) => {
                        if send_client(&mut client, cooldown_frame(until).to_string())
                            .await
                            .is_err()
                        {
                            break 'frames;
                        }
                        continue 'frames;
                    }
                    Err(crate::upstream::SelectError::Backoff(until)) => {
                        if send_client(&mut client, backoff_frame(until).to_string())
                            .await
                            .is_err()
                        {
                            break 'frames;
                        }
                        continue 'frames;
                    }
                    Err(crate::upstream::SelectError::ModelUnavailable) => {
                        if send_client(
                            &mut client,
                            ws_error("model_not_found", "model unavailable"),
                        )
                        .await
                        .is_err()
                        {
                            break 'frames;
                        }
                        continue 'frames;
                    }
                    Err(_) => {
                        let _ = send_client(
                            &mut client,
                            ws_error(
                                "upstream_unavailable",
                                "no available account or model catalog",
                            ),
                        )
                        .await;
                        break 'frames;
                    }
                };
                if account.info.id < 0 && payload["generate"] == false {
                    let _ = send_client(
                        &mut client,
                        ws_error(
                            "unsupported_parameter",
                            "Platform HTTP does not support non-generating warmup",
                        ),
                    )
                    .await;
                    continue 'frames;
                }
                if let Some(error) = ws_unsupported_route_option(&account, &payload) {
                    let _ = send_client(&mut client, error).await;
                    continue 'frames;
                }
                let initial_id = context.unwrap_or(account.info.id);
                if initial_id != account.info.id {
                    if let Some(metadata) = payload
                        .get_mut("client_metadata")
                        .and_then(Value::as_object_mut)
                    {
                        metadata.remove("x-codex-turn-state");
                    }
                }

                let (account, socket, metadata) = match upstream
                    .connect_with_quota_fallback(
                        account,
                        &model,
                        scoped_identity,
                        &mut affinity::upstream_payload(&payload, &state.key, identity.user_id)
                            .expect("validated context"),
                        responses_lite,
                        same_pair,
                        &avoid,
                    )
                    .instrument(client_log.handshake_span())
                    .await
                {
                    Ok(socket) => socket,
                    Err(crate::upstream::SocketError::Cooldown(until)) => {
                        if send_client(&mut client, cooldown_frame(until).to_string())
                            .await
                            .is_err()
                        {
                            break 'frames;
                        }
                        continue 'frames;
                    }
                    Err(crate::upstream::SocketError::Storage) => {
                        let _ = send_client(
                            &mut client,
                            ws_error("storage_unavailable", "quota storage unavailable"),
                        )
                        .await;
                        break 'frames;
                    }
                    Err(crate::upstream::SocketError::Backoff(until)) => {
                        if send_client(&mut client, backoff_frame(until).to_string())
                            .await
                            .is_err()
                        {
                            break 'frames;
                        }
                        continue 'frames;
                    }
                    Err(crate::upstream::SocketError::Authentication) => {
                        let _=send_client(&mut client,ws_error("upstream_authentication_error","upstream credentials rejected; reconnect with full context using a separate new request")).await;
                        break 'frames;
                    }
                    Err(_) => {
                        let _ = send_client(
                            &mut client,
                            client_log.handshake_unavailable(
                                "upstream handshake failed before inference",
                            ),
                        )
                        .await;
                        break 'frames;
                    }
                };
                if let Some(error) = ws_unsupported_route_option(&account, &payload) {
                    let _ = send_client(&mut client, error).await;
                    continue 'frames;
                }
                if initial_id != account.info.id {
                    if let Err(err) = transfer_context(
                        &state,
                        &identity,
                        &mut payload,
                        initial_id,
                        &account,
                        &mut pending_routing,
                    )
                    .await
                    {
                        let _ = send_client(&mut client, ws_error(err.code(), err.message())).await;
                        continue 'frames;
                    }
                    frame_turn = None;
                }
                let source = context.or(replay).unwrap_or(initial_id);
                migration_source = (source != account.info.id).then_some(source);
                provisional = Some(WsBinding::new(account, socket, metadata));
            }
            if let Some(metadata) = payload
                .get_mut("client_metadata")
                .and_then(Value::as_object_mut)
            {
                if let Some(value) = &frame_turn {
                    metadata.insert(
                        "x-codex-turn-state".into(),
                        json!(value.to_str().expect("validated turn state")),
                    );
                }
            }
            // On a new connection, ownership proofs do not establish the
            // last model. Apply the same gate as a bound Platform model switch.
            (provisional, context.or(replay).is_some(), same_pair)
        };
        // Keep the last submitted attempt until its replacement is admitted.
        // A local veto can still send the original refusal to the client.
        let meter = traffic::Meter::new(
            state.db.clone(),
            identity.application,
            identity
                .traffic_session
                .clone()
                .or_else(|| Some(client_log.id.0[..16].to_owned())),
        );
        let send_refusal = async |client: &mut WebSocket, frame: String| {
            ACTIVE
                .scope(meter.clone(), send_client(client, frame))
                .await
        };
        let mut retry_refusal = None;
        'attempt: loop {
            let preserve_binding = provisional.is_some() && binding.is_some();
            let known_binding = binding.as_ref().map(|bound| bound.account.info.id);
            let candidate = provisional
                .as_mut()
                .or(binding.as_mut())
                .expect("prepared binding");
            let account = &candidate.account;
            let platform = if known_binding == Some(account.info.id)
                && last_model.as_deref() == Some(model.as_str())
            {
                PlatformAdmission::Bound
            } else if known_binding.is_some() || owned_context || migration_source.is_some() {
                PlatformAdmission::Linked
            } else {
                PlatformAdmission::Ordinary
            };
            if !upstream
                .account_enabled(account.info.id)
                .await
                .unwrap_or(false)
            {
                let _ = send_refusal(
                    &mut client,
                    retry_refusal.take().unwrap_or_else(|| {
                        ws_error(
                            "account_disabled",
                            "this account is deactivated by the server operator",
                        )
                    }),
                )
                .await;
                if preserve_binding {
                    continue 'frames;
                }
                break 'frames;
            }
            let validation = match backoff
                .ws_check(&mut client, &mut client_seen, stopped.clone(), || {
                    upstream.validate(account, &model)
                })
                .await
            {
                Ok(result) => result,
                Err(failure) => {
                    client_log.reason = failure.reason;
                    break 'frames;
                }
            };
            if backoff.waited && !token_is_active(&state, &identity).await {
                let _ = send_refusal(
                    &mut client,
                    ws_error("authentication_error", "token inactive"),
                )
                .await;
                break 'frames;
            }
            let validation_error = match validation {
                Ok(()) => None,
                Err(crate::upstream::SelectError::Cooldown(until)) => {
                    Some((cooldown_frame(until).to_string(), false))
                }
                Err(crate::upstream::SelectError::Backoff(until)) => {
                    Some((backoff_frame(until).to_string(), false))
                }
                Err(crate::upstream::SelectError::ModelUnavailable) => Some((
                    ws_error(
                        "model_not_found",
                        "model unavailable on this connection's account; reconnect with full context to select another account",
                    ),
                    false,
                )),
                Err(_) => Some((
                    ws_error(
                        "upstream_unavailable",
                        "account changed or unavailable; reconnect with full context",
                    ),
                    !preserve_binding,
                )),
            };
            if let Some((frame, close_client)) = validation_error {
                let frame = retry_refusal.take().unwrap_or(frame);
                if send_refusal(&mut client, frame).await.is_err() || close_client {
                    break 'frames;
                }
                continue 'frames;
            }
            let WsBinding {
                account,
                connection,
                metadata,
                pending_metadata,
                connection_id,
                connected,
                idle_since,
                finished,
                responses: upstream_responses,
            } = candidate;
            if account.info.id < 0 && payload["generate"] == false {
                let _ = send_refusal(
                    &mut client,
                    ws_error(
                        "unsupported_parameter",
                        "Platform HTTP does not support non-generating warmup",
                    ),
                )
                .await;
                continue 'frames;
            }
            // HTTP cannot use a WS response ID, even on the same account. Ask
            // the client for full input before submission if bounded recovery
            // cannot expand it. Native clients implement this explicit refusal.
            let was_http = connection
                .as_ref()
                .is_some_and(ResponsesConnection::is_http);
            let mut http = account.info.id < 0 || crate::upstream::prefer_http(&payload);
            if payload
                .get("previous_response_id")
                .and_then(Value::as_str)
                .is_some_and(|id| {
                    was_http || http || connection.is_none() || !upstream_responses.contains(id)
                })
            {
                if !window
                    .as_ref()
                    .is_some_and(|history| history.expand(&mut payload))
                {
                    let _ = send_refusal(
                        &mut client,
                        ws_error(
                            if http || was_http {
                                "previous_response_not_found"
                            } else {
                                "context_recovery_unavailable"
                            },
                            "full current context required before upstream submission",
                        ),
                    )
                    .await;
                    continue 'frames;
                }
                // A tiny tool delta may still require a large complete request.
                // Only return to WS if the reconstructed input also fits.
                http = account.info.id < 0 || crate::upstream::prefer_http(&payload);
            }
            if let Some(error) = ws_unsupported_route_option(account, &payload) {
                let _ = send_refusal(&mut client, error).await;
                continue 'frames;
            }
            if http && !was_http {
                if let Some(ResponsesConnection::WebSocket(mut socket)) = connection.take() {
                    let _ = tokio::time::timeout(Duration::from_secs(1), socket.close(None)).await;
                }
                if let Some(meta) = payload
                    .get_mut("client_metadata")
                    .and_then(Value::as_object_mut)
                {
                    meta.remove("x-codex-turn-state");
                }
                *metadata = None;
                *pending_metadata = None;
                upstream_responses.clear();
                *connection = Some(ResponsesConnection::Http);
            }
            if connection.is_none() || (was_http && !http) {
                // This is a new, unsent operation after a completed response, not a retry.
                // Keep the HTTP binding until a fresh socket is ready.
                if let Some(meta) = payload
                    .get_mut("client_metadata")
                    .and_then(Value::as_object_mut)
                {
                    meta.remove("x-codex-turn-state");
                }
                match upstream
                    .connect(
                        account,
                        scoped_identity,
                        &affinity::upstream_payload(&payload, &state.key, identity.user_id)
                            .expect("validated context"),
                        responses_lite,
                    )
                    .instrument(client_log.handshake_span())
                    .await
                {
                    Ok((replacement, headers)) => {
                        *connection = Some(replacement);
                        *metadata = Some(headers);
                        *pending_metadata = None;
                        *connection_id = RequestId::new();
                        *connected = Instant::now();
                        *idle_since = Instant::now();
                        *finished = 0;
                        upstream_responses.clear();
                        tracing::info!(event="upstream_websocket_reconnected", connection_id=%connection_id.0);
                    }
                    Err(crate::upstream::SocketError::Cooldown(until)) => {
                        let _ = send_refusal(&mut client, cooldown_frame(until).to_string()).await;
                        continue 'frames;
                    }
                    Err(crate::upstream::SocketError::Backoff(until)) => {
                        let _ = send_refusal(&mut client, backoff_frame(until).to_string()).await;
                        continue 'frames;
                    }
                    Err(crate::upstream::SocketError::Authentication) => {
                        let _ = send_refusal(
                            &mut client,
                            ws_error(
                                "upstream_authentication_error",
                                "upstream credentials rejected before inference",
                            ),
                        )
                        .await;
                        break 'frames;
                    }
                    Err(_) => {
                        let _ = send_refusal(
                            &mut client,
                            client_log.handshake_unavailable(
                                "replacement handshake failed before inference",
                            ),
                        )
                        .await;
                        continue 'frames;
                    }
                }
            }
            let http = connection.as_ref().expect("connected transport").is_http();
            match ws_await_operation(&mut client, &mut client_seen, stopped.clone(), async {
                Ok(guard
                    .verify(
                        &state,
                        &identity,
                        account,
                        &payload,
                        platform,
                        scoped_identity.0,
                    )
                    .await)
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    ACTIVE.scope(meter.clone(), e.close(&mut client)).await;
                    break 'frames;
                }
                Err(failure) => {
                    client_log.reason = failure.reason;
                    break 'frames;
                }
            }
            let id = RequestId::new();
            let dispatch = match prepare_ws_dispatch(
                &upstream,
                &state,
                &identity,
                &payload,
                account,
                http.then_some(scoped_identity),
                responses_lite,
            ) {
                Ok(dispatch) => dispatch,
                Err(failure) => {
                    let frame = retry_refusal
                        .take()
                        .unwrap_or_else(|| failure.at("before_submission").client_error(&id));
                    if send_refusal(&mut client, frame).await.is_err() {
                        break 'frames;
                    }
                    continue 'frames;
                }
            };
            let raw_len = match &dispatch {
                WsDispatch::Http(req) => traffic::body_len(req),
                _ => 0,
            };
            let dispatch = match dispatch {
                WsDispatch::Http(request) => {
                    match ws_await_operation(
                        &mut client,
                        &mut client_seen,
                        stopped.clone(),
                        async { Ok(upstream.encode_post(account, *request).await) },
                    )
                    .await
                    {
                        Ok(request) => WsDispatch::Http(Box::new(request)),
                        Err(failure) => {
                            client_log.reason = failure.reason;
                            break 'frames;
                        }
                    }
                }
                native => native,
            };
            let mut log = match RequestLog::begin(
                &state,
                record(
                    &identity,
                    &id,
                    account,
                    &model,
                    "responses",
                    "websocket",
                    guard.id,
                ),
                if http { "http_sse" } else { "websocket" },
                account,
                routing_outputs(&payload, &pending_routing),
                platform,
                [migration_source, None],
            )
            .await
            {
                Ok(log) => log,
                Err(failure) => {
                    let frame = retry_refusal.take().unwrap_or_else(|| failure.frame());
                    if send_refusal(&mut client, frame).await.is_err() {
                        break 'frames;
                    }
                    continue 'frames;
                }
            };
            let handshake_metadata = match metadata.take() {
                Some(headers) => {
                    log.buffering.headers(&headers);
                    ws_response_metadata(&headers, &log, identity.observe_account)
                }
                None if identity.observe_account => {
                    ws_response_metadata(&HeaderMap::new(), &log, true)
                }
                None => Ok(None),
            };
            let mut handshake_metadata = match handshake_metadata {
                Ok(headers) => headers,
                Err(failure) => {
                    let _ = log.finish("local_rejected", Counters::default()).await;
                    let frame = retry_refusal
                        .take()
                        .unwrap_or_else(|| failure.client_error(&id));
                    if send_refusal(&mut client, frame).await.is_err() {
                        break 'frames;
                    }
                    continue 'frames;
                }
            };
            if let Err(failure) = log.sent().await {
                let _ = log
                    .finish(failure.usage_status(), Counters::default())
                    .await;
                let frame = retry_refusal.take().unwrap_or_else(|| failure.frame());
                if send_refusal(&mut client, frame).await.is_err() {
                    break 'frames;
                }
                continue 'frames;
            }
            // Commit the binding only once all local work succeeded. Drop the
            // retired socket without waiting for a close handshake.
            let transfer = migration_source.is_some();
            if let Some(candidate) = provisional.take() {
                if let Some(source) = migration_source.take() {
                    retired_accounts.insert(source);
                }
                retired_accounts.remove(&candidate.account.info.id);
                if binding.is_none() {
                    ws_scope = Some(crate::cache::WebSocketScope::new(&model, &cache));
                }
                binding = Some(candidate);
            }
            last_model = Some(model.clone());
            backoff.waited = true; // Later attempts in this frame are quota recovery after submission.
            let WsBinding {
                account,
                connection,
                metadata: _,
                pending_metadata,
                connection_id,
                connected,
                idle_since,
                finished,
                responses: upstream_responses,
            } = binding.as_mut().expect("admitted binding");
            let connection = connection.as_mut().expect("connected transport");
            let mut rejected_quota = None;
            let mut safe_to_switch = true;
            let mut recovered = None;
            let mut recovery_output = Some(super::output::CompletionOutput::default());
            let mut liveness = WsLiveness::new(Instant::now());
            let retry = retry_refusal.is_some();
            let delta = payload["previous_response_id"].is_string();
            let mode = if delta {
                "delta"
            } else if incremental || retry {
                "replay"
            } else {
                "full"
            };
            let reason = if retry {
                "quota"
            } else if transfer {
                "transfer"
            } else if incremental && !delta {
                if http || was_http {
                    "http"
                } else {
                    "reconnect"
                }
            } else if http && account.info.id > 0 {
                "size"
            } else {
                "none"
            };
            meter.start(&log.id, mode, reason, retry);
            meter.update(|c| {
                if !retry {
                    c.client_in = frame_len;
                    c.client_encoded = frame_len;
                }
                match &dispatch {
                    WsDispatch::Native(_) => c.reused = Some(*finished > 0),
                    WsDispatch::Http(req) => {
                        c.upstream_out = raw_len;
                        c.http_encoded = Some(traffic::body_len(req));
                    }
                }
            });
            let process = async {
                tracing::info!(event="upstream_websocket_request_started",request_id=%log.id,
                    connection_id=%connection_id.0,connection_age_ms=connected.elapsed().as_millis() as u64,
                    finished_requests=*finished,client_connection_id=%client_log.id.0,
                    upstream_transport=log.transport,
                    frame_sequence=client_log.frames,preparation_ms=frame_received.elapsed().as_millis() as u64);
                let write_started = Instant::now();
                let mut source = match (connection, dispatch) {
                    (ResponsesConnection::WebSocket(socket), WsDispatch::Native(message)) => {
                        if let Err(failure) = send_upstream(socket, message).await {
                            let _ = log
                                .health(Some(crate::health::Rejection::Temporary), "transport")
                                .await;
                            return Err(failure.at("request_write"));
                        }
                        WsSource::WebSocket(socket)
                    }
                    (ResponsesConnection::Http, WsDispatch::Http(request)) => {
                        let (source, headers) = ws_await_operation(
                            &mut client,
                            &mut client_seen,
                            stopped.clone(),
                            async {
                                let response = upstream
                                    .submit_post(account, *request, log.health_order)
                                    .await
                                    .inspect_err(|error| log.post_failed(error.as_ref()))
                                    .map_err(|_| {
                                        WsInterruption::new("upstream_connection_failed")
                                            .at("request_write")
                                    })?;
                                WsSource::http(response, &mut log).await
                            },
                        )
                        .await?;
                        // As on HTTP, an unbindable header is omitted while the
                        // accepted inference is still drained and accounted for.
                        handshake_metadata =
                            ws_response_metadata(&headers, &log, identity.observe_account)
                                .ok()
                                .flatten();
                        source
                    }
                    _ => unreachable!("prepared dispatch matches its connection"),
                };
                if let WsSource::Rejected(event) = &mut source {
                    let event = event.take().expect("one HTTP refusal");
                    // HTTP status/quota/auth observations were already saved
                    // from the actual headers/body. Do not reinterpret this
                    // redacted projection as a second upstream observation.
                    if payload["conversation"].is_null() && quota_refusal(&event) {
                        rejected_quota = Some(event.to_string());
                    } else {
                        send_client(&mut client, if log.authentication_rejected {
                            ws_error("upstream_authentication_error", "upstream credentials rejected; reconnect with full context using a separate new request")
                        } else { event.to_string() }).await.map_err(|failure| failure.at("event_write"))?;
                    }
                    return Ok(());
                }
                tracing::info!(event="upstream_websocket_request_sent",request_id=%log.id,
                    connection_id=%connection_id.0,upstream_transport=log.transport,duration_ms=write_started.elapsed().as_millis() as u64);
                liveness.last_frame = Instant::now();
                let mut heartbeat = tokio::time::interval(WS_PING_INTERVAL);
                heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                heartbeat.tick().await;
                loop {
                    let deadline = source.deadline(&liveness);
                    let message = tokio::select! {
                        _ = heartbeat.tick() => {
                            source.control(UpstreamMessage::Ping(Bytes::new())).await
                                .map_err(|failure| failure.at("upstream_ping_write"))?;
                            if !http { liveness.pings = liveness.pings.saturating_add(1); }
                            send_client_message(&mut client, Message::Ping(Bytes::new())).await
                                .map_err(|failure| failure.at("client_ping_write"))?;
                            send_client(&mut client, json!({"type":"ping"}).to_string()).await
                                .map_err(|failure| failure.at("heartbeat_write"))?;
                            continue;
                        },
                        _ = wait_for_stop(stopped.clone()) => return Err(WsInterruption::new("service_stopping")),
                        message = tokio::time::timeout_at(deadline.into(), source.next()) => match message {
                            Ok(Ok(Some(WsIncoming::HttpActivity))) => {
                                liveness.received(Instant::now(), false);
                                continue;
                            },
                            Ok(Ok(Some(WsIncoming::Message(message)))) => {
                                if matches!(message, UpstreamMessage::Pong(_)) && liveness.pongs == 0 {
                                    tracing::info!(event="upstream_websocket_peer_alive",request_id=%log.id,
                                        connection_id=%connection_id.0,pings=liveness.pings,
                                        duration_ms=write_started.elapsed().as_millis() as u64);
                                }
                                // Closing is not evidence that the peer was alive
                                // immediately before closure; retain its prior activity.
                                if !matches!(message, UpstreamMessage::Close(_)) {
                                    liveness.received(Instant::now(), matches!(message, UpstreamMessage::Pong(_)));
                                }
                                message
                            },
                            result => {
                                let failure = match result {
                                    Err(_) => {
                                        tracing::info!(event="upstream_websocket_silence_timeout",request_id=%log.id,
                                            response_started=liveness.response_started,pings=liveness.pings,pongs=liveness.pongs,
                                            last_frame_age_ms=liveness.last_frame.elapsed().as_millis() as u64);
                                        WsInterruption::new(if http || liveness.response_started { "read_timeout" } else { "pre_response_silence_timeout" })
                                    },
                                    Ok(Ok(None)) => WsInterruption::new("upstream_eof"),
                                    Ok(Err(failure)) => failure,
                                    Ok(Ok(Some(_))) => unreachable!(),
                                };
                                let _ = log.health(Some(crate::health::Rejection::Temporary), "transport").await;
                                return Err(failure);
                            }
                        },
                        incoming = client.next() => {
                            client_seen = Instant::now();
                            ws_client_control(&mut client, incoming).await?;
                            continue;
                        },
                    };
                    let text = match message {
                        UpstreamMessage::Text(text) => text,
                        UpstreamMessage::Ping(bytes) => {
                            source
                                .control(UpstreamMessage::Pong(bytes))
                                .await
                                .map_err(|failure| failure.at("upstream_pong_write"))?;
                            continue;
                        }
                        UpstreamMessage::Pong(_) => continue,
                        message => {
                            let failure = match message {
                                UpstreamMessage::Close(frame) => WsInterruption {
                                    close_code: frame.map(|frame| u16::from(frame.code)),
                                    ..WsInterruption::new("upstream_close")
                                },
                                _ => WsInterruption::new("upstream_invalid_frame"),
                            };
                            // A provider message-size rejection is request-specific,
                            // not evidence that the whole account is unavailable.
                            if !failure.request_too_large() {
                                let _ = log
                                    .health(Some(crate::health::Rejection::Temporary), "transport")
                                    .await;
                            }
                            return Err(failure);
                        }
                    };
                    let mut event: Value = match serde_json::from_str(&text) {
                        Ok(event) => event,
                        Err(_) => {
                            let _ = log
                                .health(Some(crate::health::Rejection::Temporary), "protocol")
                                .await;
                            return Err(WsInterruption::new("upstream_invalid_json"));
                        }
                    };
                    let pre_generation_quota = safe_to_switch
                        && payload["conversation"].is_null()
                        && !log.created
                        && quota_refusal(&event);
                    safe_to_switch &= matches!(
                        event["type"].as_str(),
                        Some(
                            "ping"
                                | "codex.rate_limits"
                                | "codex.response.metadata"
                                | "response.metadata"
                                | "responsesapi.websocket_timing"
                        )
                    );
                    liveness.response_started |= !safe_to_switch;
                    let terminal = log.observe(&mut event).await.map_err(|error| {
                        error
                            .downcast::<WsInterruption>()
                            .map(|failure| failure.at("event_observation"))
                            .unwrap_or_else(|_| {
                                WsInterruption::new("event_observation_failed")
                                    .at("event_observation")
                            })
                    })?;
                    let mut routing = log
                        .project_routing(&mut event)
                        .map_err(|_| WsInterruption::new("routing_projection_failed"))?;
                    if log.events_seen == 1 {
                        tracing::info!(event="upstream_websocket_first_event",request_id=%log.id,
                            connection_id=%connection_id.0,duration_ms=write_started.elapsed().as_millis() as u64);
                    }
                    if pre_generation_quota && terminal {
                        rejected_quota = Some(text.to_string());
                        return Ok(());
                    }
                    send_client(&mut client, if log.authentication_rejected {
                        ws_error("upstream_authentication_error", "upstream credentials rejected; reconnect with full context using a separate new request")
                    } else {
                        event.to_string()
                    }).await.map_err(|failure| failure.at("event_write"))?;
                    // OpenCode's sequential driver rejects response.* notifications
                    // before response.created; Codex also accepts metadata here.
                    if event["type"] == "response.created" {
                        if let Some(metadata) = handshake_metadata.take() {
                            send_client(&mut client, metadata)
                                .await
                                .map_err(|failure| failure.at("metadata_write"))?;
                        }
                        if let Some(metadata) = pending_metadata.take() {
                            send_client(&mut client, metadata)
                                .await
                                .map_err(|failure| failure.at("metadata_write"))?;
                        }
                    }
                    for routed in &mut routing {
                        send_client(&mut client, routed.to_string())
                            .await
                            .map_err(|failure| failure.at("routing_write"))?;
                        if let Some(output) = &mut recovery_output {
                            if output.observe(routed).is_err() {
                                recovery_output = None;
                            }
                        }
                    }
                    if let Some(output) = &mut recovery_output {
                        if output.observe(&mut event).is_err() {
                            recovery_output = None;
                        }
                    }
                    if terminal {
                        if event["type"] == "response.completed" && recovery_output.is_some() {
                            recovered = event.get_mut("response").map(Value::take);
                        }
                        return Ok(());
                    }
                }
            };
            let result: std::result::Result<(), WsInterruption> = tokio::select! {
                biased;
                _=guard.cancelled()=>Err(WsInterruption::new("session_terminated")),
                r=ACTIVE.scope(meter.clone(),process)=>r,
            };
            if guard.dead() {
                let _ = log.finish("interrupted", Counters::default()).await;
                ACTIVE
                    .scope(meter.clone(), guard::Failure::Terminated.close(&mut client))
                    .await;
                break 'frames;
            }
            if let Err(failure) = result {
                log.ws_interrupted(
                    &failure,
                    Some(&WsRequestDiagnostics {
                        client_connection_id: &client_log.id.0,
                        frame_sequence: client_log.frames,
                        connection_id: &connection_id.0,
                        connected: *connected,
                        finished_requests: *finished,
                        liveness: &liveness,
                    }),
                );
                client_log.reason = failure.reason;
                if failure.reason == "client_close" {
                    client_log.close_code = failure.close_code;
                }
                let _ = log.finish("interrupted", Counters::default()).await;
                let _ = send_refusal(&mut client, failure.client_error(&id)).await;
                break 'frames;
            }
            if let Some(mut refusal) = rejected_quota {
                let old_id = account.info.id;
                rejected_accounts.push(old_id);
                'replacement: {
                    if rejected_accounts.len() >= 4
                        || !upstream.account_enabled(old_id).await.unwrap_or(false)
                    {
                        break 'replacement;
                    }
                    let Ok(alternate) = upstream
                        .select_after_quota_excluding(
                            &model,
                            old_id,
                            &rejected_accounts,
                            same_pair || old_id < 0,
                            &avoid,
                        )
                        .await
                    else {
                        break 'replacement;
                    };
                    let recoverable = payload
                        .get("previous_response_id")
                        .is_none_or(Value::is_null)
                        || window
                            .as_ref()
                            .is_some_and(|history| history.expand(&mut payload));
                    if !recoverable || !super::continuation::Window::fits(&payload) {
                        break 'replacement;
                    }
                    if persistent_route_error(alternate.info.id, &payload).is_some() {
                        break 'replacement;
                    }
                    if let Some(error) = ws_unsupported_route_option(&alternate, &payload) {
                        refusal = error;
                        break 'replacement;
                    }
                    if let Some(meta) = payload
                        .get_mut("client_metadata")
                        .and_then(Value::as_object_mut)
                    {
                        meta.remove("x-codex-turn-state");
                    }
                    let Ok((alternate, socket, metadata)) = upstream
                        .connect_with_quota_fallback(
                            alternate,
                            &model,
                            scoped_identity,
                            &mut affinity::upstream_payload(&payload, &state.key, identity.user_id)
                                .expect("validated context"),
                            responses_lite,
                            same_pair || old_id < 0,
                            &avoid,
                        )
                        .instrument(client_log.handshake_span())
                        .await
                    else {
                        break 'replacement;
                    };
                    let replacement_id = alternate.info.id;
                    if rejected_accounts.contains(&replacement_id) {
                        break 'replacement;
                    }
                    if persistent_route_error(replacement_id, &payload).is_some() {
                        break 'replacement;
                    }
                    if let Some(error) = ws_unsupported_route_option(&alternate, &payload) {
                        refusal = error;
                        break 'replacement;
                    }
                    if transfer_context(
                        &state,
                        &identity,
                        &mut payload,
                        old_id,
                        &alternate,
                        &mut pending_routing,
                    )
                    .await
                    .is_err()
                    {
                        break 'replacement;
                    }
                    migration_source = Some(old_id);
                    retry_refusal = Some(refusal);
                    provisional = Some(WsBinding::new(alternate, socket, metadata));
                    // This attempt finished on the original connection even
                    // if the replacement is later rejected locally.
                    *finished = finished.saturating_add(1);
                    *idle_since = Instant::now();
                    idle_log = Some(log);
                    continue 'attempt;
                }
                // Preserve the confirmed refusal unless a selected Platform
                // replacement must reject the native compaction trigger.
                if send_refusal(&mut client, refusal).await.is_err() {
                    break 'frames;
                }
            }
            if let Some(mut response) = recovered {
                window = super::continuation::Window::completed(
                    window.take(),
                    &mut payload,
                    &mut response,
                    &state.continuation_bytes,
                );
            } else if log.created {
                window = None;
            }
            if log.authentication_rejected {
                break 'frames;
            }
            *finished = finished.saturating_add(1);
            *idle_since = Instant::now();
            if let Some(response) = log.response_id.clone() {
                if responses.len() >= 1024 {
                    break 'frames;
                }
                upstream_responses.insert(response.clone());
                responses.insert(response);
            }
            idle_log = Some(log);
            break 'attempt;
        }
        drop(permit);
        idle_deadline = Instant::now() + WS_CLIENT_IDLE;
    }
    if let Some(mut binding) = binding {
        binding.close().await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), client.close()).await;
}

// Data events, unlike SSE comments, wake Codex's event-level idle timer.
// This downstream heartbeat never resets the upstream read deadline.
async fn queue_sse_chunk(
    send: &mpsc::Sender<Bytes>,
    chunk: Bytes,
) -> std::result::Result<(), &'static str> {
    tokio::time::timeout(Duration::from_secs(10), send.send(chunk))
        .await
        .map_err(|_| "downstream_queue_timeout")?
        .map_err(|_| "downstream_closed")
}

async fn next_sse_chunk(receive: &mut mpsc::Receiver<Bytes>, interval: Duration) -> Option<Bytes> {
    match tokio::time::timeout(interval, receive.recv()).await {
        Ok(chunk) => chunk,
        Err(_) => Some(Bytes::from_static(
            b"event: ping\ndata: {\"type\":\"ping\"}\n\n",
        )),
    }
}

#[cfg(test)]
mod heartbeat_tests {
    use super::*;

    #[test]
    fn rejection_diagnostics_only_retain_exact_fixed_labels() {
        let private = "synthetic-private-error-content";
        let error = json!({"error":{"code":"unsupported_parameter","type":"invalid_request_error","param":"max_output_tokens","message":private},"status":400});
        let expected = RejectionDiagnostic {
            status: Some(400),
            code: "unsupported_parameter",
            error_type: "invalid_request_error",
            param: "max_output_tokens",
        };
        assert_eq!(RejectionDiagnostic::read(Some(&error), None), expected);
        let nested = json!({"response":{"error":error["error"]}});
        assert_eq!(
            RejectionDiagnostic::read(Some(&nested), Some(400)),
            expected
        );
        // Actual HTTP status takes precedence over an untrusted body field.
        assert_eq!(
            RejectionDiagnostic::read(Some(&error), Some(422)).status,
            Some(422)
        );
        for value in [
            json!(private),
            json!({"message":"unsupported_parameter max_output_tokens"}),
            json!({"error":{"code":private,"type":private,"param":private,"message":private}}),
            json!({"error":{"code":["unsupported_parameter"],"type":{},"param":42}}),
            json!({"error":{"code":"unsupported_parameter PRIVATE","param":"tools[0].private_schema"}}),
            json!({"detail":private,"status":200}),
        ] {
            let diagnostic = RejectionDiagnostic::read(Some(&value), None);
            assert_eq!(
                diagnostic,
                RejectionDiagnostic {
                    status: None,
                    code: "unknown",
                    error_type: "unknown",
                    param: "unknown",
                }
            );
            assert!(!format!("{diagnostic:?}").contains(private));
        }
        assert_eq!(RejectionDiagnostic::read(None, Some(400)).code, "unknown");
    }

    #[allow(
        clippy::result_large_err,
        reason = "Tungstenite fixes the handshake callback's error type."
    )]
    async fn compression_pair(
        negotiate: bool,
    ) -> (
        UpstreamSocket,
        codex_websocket::WebSocketStream<tokio::net::TcpStream>,
    ) {
        use codex_tungstenite::{
            extensions::compression::deflate::DeflateConfig,
            handshake::server::{Request, Response},
            protocol::WebSocketConfig,
        };
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("state.sqlite"))
            .await
            .unwrap();
        let id = db
            .call(|conn| {
                crate::oauth::save(
                    conn,
                    &crate::oauth::Vault::new([2; 32]),
                    "synthetic-account",
                    &crate::oauth::Credentials {
                        access_token: "synthetic-access".into(),
                        refresh_token: "synthetic-refresh".into(),
                    },
                    chrono::Utc::now().timestamp() + 3600,
                )
            })
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = Upstream::new(
            db,
            [2; 32],
            crate::upstream::Config::new(base.clone(), base, true).unwrap(),
        )
        .unwrap();
        let account = upstream.account(id).await.unwrap();
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            // A compressed >16 MiB request must fit below this frame bound.
            // Declining the extension instead tests ordinary 1 MiB fragments.
            let mut config = WebSocketConfig::default()
                .max_message_size(None)
                .max_frame_size(Some(if negotiate { 256 * 1024 } else { 1024 * 1024 }));
            config.extensions.permessage_deflate = negotiate.then(DeflateConfig::default);
            codex_websocket::accept_hdr_async_with_config(
                stream,
                |request: &Request, response: Response| {
                    assert!(request.headers()["sec-websocket-extensions"]
                        .to_str()
                        .unwrap()
                        .contains("permessage-deflate"));
                    Ok(response)
                },
                Some(config),
            )
            .await
            .unwrap()
        };
        let body = json!({"model":"synthetic-model"});
        let (server, client) = tokio::join!(
            server,
            upstream.websocket(
                &account,
                ("synthetic-session", "synthetic-thread"),
                false,
                &body,
                false
            )
        );
        let (client, headers) = client.ok().expect("synthetic compression handshake");
        assert_eq!(client.compressed, negotiate);
        assert_eq!(headers.contains_key("sec-websocket-extensions"), negotiate);
        (client, server)
    }

    #[tokio::test]
    async fn traffic_counts_negotiated_compression_at_the_socket() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("traffic.sqlite"))
            .await
            .unwrap();
        db.call(|conn| {
            let user = crate::create_user(conn, "fixture")?;
            let token = crate::create_token(conn, &[1; 32], user, "fixture", 1)?;
            conn.execute("INSERT INTO usage_events(at_utc,user_id,token_id,api_surface,model,status,request_id,client_transport,upstream_transport) VALUES(unixepoch(),?1,?2,'responses','fixture','completed','fixture','websocket','websocket')",rusqlite::params![user,token.token.id])?;
            Ok(())
        }).await.unwrap();
        let (mut client, mut server) = compression_pair(true).await;
        let meter = traffic::Meter::new(db.clone(), "other", None);
        meter.start("fixture", "full", "none", false);
        let payload = "compressible".repeat(4096);
        let len = payload.len();
        ACTIVE
            .scope(
                meter,
                send_upstream(&mut client, UpstreamMessage::Text(payload.into())),
            )
            .await
            .unwrap();
        drop(client);
        // Read below the peer decoder, including the frame header and mask.
        let mut wire = Vec::new();
        tokio::time::timeout(
            Duration::from_secs(3),
            server.get_mut().read_to_end(&mut wire),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(wire.len() < len);
        let report = db
            .call(|conn| traffic::report(conn, None, "1h", "compression"))
            .await
            .unwrap();
        let row = &report["rows"][0];
        assert_eq!(row["group"], "deflate");
        assert_eq!(row["upstream_out"], len);
        assert_eq!(row["ws_tcp_out"], wire.len());
    }

    #[tokio::test]
    async fn upstream_compression_preserves_large_utf8_messages_and_context_takeover() {
        for negotiated in [true, false] {
            let (mut client, mut server) = compression_pair(negotiated).await;
            for text in [
                "synthetic-compressed-history 🌍 ".repeat(600_000),
                "next turn 🌍".into(),
            ] {
                let expected = text.clone();
                let (sent, received) = tokio::join!(
                    send_upstream(&mut client, UpstreamMessage::Text(text.into())),
                    server.next(),
                );
                sent.unwrap();
                assert_eq!(received.unwrap().unwrap().into_text().unwrap(), expected);
                let reply = "synthetic response 🌍";
                let (sent, received) = tokio::join!(
                    server.send(UpstreamMessage::Text(reply.into())),
                    client.next(),
                );
                sent.unwrap();
                assert_eq!(received.unwrap().unwrap().into_text().unwrap(), reply);
            }
            let (sent, received) = tokio::join!(
                send_upstream(
                    &mut client,
                    UpstreamMessage::Ping(Bytes::from_static(b"synthetic"))
                ),
                server.next(),
            );
            sent.unwrap();
            assert!(matches!(
                received.unwrap().unwrap(),
                UpstreamMessage::Ping(_)
            ));
        }
    }

    #[tokio::test]
    async fn compressed_upstream_events_still_enforce_the_decoded_output_bound() {
        let (client, mut server) = compression_pair(true).await;
        let mut source = Source::WebSocket(Box::new(client));
        let mut decoder = SseDecoder::default();
        let text = "x".repeat(crate::payload::UPSTREAM_WS_MESSAGE_BYTES + 1);
        let (sent, received) = tokio::join!(
            server.send(UpstreamMessage::Text(text.into())),
            source.next(&mut decoder),
        );
        sent.unwrap();
        let err = received.err().unwrap();
        let failure = err.downcast_ref::<WsInterruption>().unwrap();
        assert_eq!(failure.reason, "upstream_read_error");
        assert_eq!(failure.transport_error_kind, Some("capacity"));
    }

    #[tokio::test]
    async fn http_adapter_preserves_ws_protocol_and_close_diagnostics() {
        use codex_tungstenite::protocol::{frame::coding::CloseCode, CloseFrame};
        for (message, reason, code) in [
            (
                UpstreamMessage::Text("private invalid JSON".into()),
                "upstream_invalid_event",
                None,
            ),
            (
                UpstreamMessage::Close(Some(CloseFrame {
                    code: CloseCode::Error,
                    reason: "private close reason".into(),
                })),
                "upstream_close",
                Some(1011),
            ),
        ] {
            let (client, mut server) = compression_pair(false).await;
            server.send(message).await.unwrap();
            let err = Source::WebSocket(Box::new(client))
                .next(&mut SseDecoder::default())
                .await
                .err()
                .unwrap();
            let failure = err.downcast_ref::<WsInterruption>().unwrap();
            assert_eq!((failure.reason, failure.close_code), (reason, code));
            assert!(!format!("{failure:?}").contains("private"));
        }
    }

    #[test]
    fn websocket_liveness_distinguishes_silence_from_live_slow_generation() {
        let start = Instant::now();
        let mut live = WsLiveness::new(start);
        assert_eq!(live.deadline(), start + Duration::from_secs(90));
        live.received(start + Duration::from_secs(80), true);
        assert!(!live.response_started);
        assert_eq!(live.pongs, 1);
        assert_eq!(live.deadline(), start + Duration::from_secs(170));
        live.response_started = true;
        assert_eq!(live.deadline(), start + Duration::from_secs(980));
        live.pings += 1;
        assert_eq!(live.deadline(), start + Duration::from_secs(980));
    }

    #[test]
    fn upstream_retirement_uses_idle_time_and_never_renews_total_age() {
        let start = Instant::now();
        assert_eq!(
            ws_retirement_deadline(start, start),
            start + Duration::from_secs(30)
        );
        assert_eq!(
            ws_retirement_deadline(start, start + Duration::from_secs(290)),
            start + Duration::from_secs(300)
        );
        assert!(
            ws_retirement_deadline(start, start + Duration::from_secs(400))
                < start + Duration::from_secs(400)
        );
    }

    #[test]
    fn websocket_transport_diagnostics_discard_error_payloads() {
        use codex_websocket::tungstenite::{error::ProtocolError, Error};
        let private = "synthetic-private-error-content";
        for (error, expected) in [
            (
                Error::Io(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    private,
                )),
                "connection_reset",
            ),
            (
                Error::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    rustls::Error::General(private.into()),
                )),
                "tls",
            ),
            (Error::Utf8(private.into()), "utf8"),
            (
                Error::WriteBufferFull(Box::new(UpstreamMessage::Text(private.into()))),
                "write_buffer_full",
            ),
            (
                Error::Protocol(ProtocolError::ResetWithoutClosingHandshake),
                "reset_without_close_handshake",
            ),
        ] {
            let diagnostic = WsInterruption::transport("upstream_read_error", &error);
            assert_eq!(diagnostic.transport_error_kind, Some(expected));
            assert!(!format!("{diagnostic:?}").contains(private));
            assert_eq!(diagnostic.to_string(), "upstream_read_error");
        }
    }

    #[test]
    fn websocket_interruption_error_preserves_code_and_generated_correlation() {
        let id = RequestId::new();
        for (reason, side) in [
            ("upstream_close", "upstream"),
            ("upstream_read_error", "upstream"),
            ("read_timeout", "upstream"),
            ("pre_response_silence_timeout", "upstream"),
            ("client_close", "client"),
            ("client_write_timeout", "client"),
            ("request_storage_failed", "router"),
            ("service_stopping", "router"),
        ] {
            let failure = WsInterruption::new(reason).at("request_write");
            assert_eq!(failure.failure_side(), side);
            let event: Value = serde_json::from_str(&failure.client_error(&id)).unwrap();
            assert_eq!(event["type"], "error");
            assert_eq!(event["error"]["code"], "upstream_interrupted");
            let message = event["error"]["message"].as_str().unwrap();
            assert!(message.contains(reason));
            assert!(message.contains(&id.0));
            assert!(message.contains("stage=request_write"));
            assert!(!message.contains("close_code="));
        }
        let failure = WsInterruption {
            close_code: Some(1000),
            ..WsInterruption::new("upstream_close")
        };
        assert!(failure.client_error(&id).contains("close_code=1000"));
    }

    #[test]
    fn response_progress_is_independent_of_control_frames_and_transport_liveness() {
        let start = Instant::now();
        let mut event = LastUpstreamEvent::default();
        let mut live = WsLiveness::new(start);
        assert_eq!(observed_age_ms(event.response_event, start), None);
        assert_eq!(observed_age_ms(event.output_event, start), None);
        assert_eq!(observed_age_ms(live.last_peer_frame, start), None);
        event.observe("response.created", 1000, start);
        assert_eq!(observed_age_ms(event.output_event, start), None);
        event.observe(
            "response.output_item.done",
            2000,
            start + Duration::from_secs(1),
        );
        for kind in [
            "codex.rate_limits",
            "response.metadata",
            "ping",
            "private-event-type",
        ] {
            event.observe(kind, 9000, start + Duration::from_secs(9));
        }
        live.received(start + Duration::from_secs(10), true);
        let now = start + Duration::from_secs(13);
        assert_eq!(observed_age_ms(event.response_event, now), Some(12000));
        assert_eq!(observed_age_ms(event.output_event, now), Some(12000));
        assert_eq!(observed_age_ms(live.last_peer_frame, now), Some(3000));
        assert_eq!(observed_age_ms(live.last_pong, now), Some(3000));
        assert!(!event.terminal_event_seen);
        assert!(!event.response_completed_seen);
        event.observe("response.completed", 14000, start + Duration::from_secs(14));
        assert!(event.terminal_event_seen);
        assert!(event.response_completed_seen);
        assert_eq!(
            observed_age_ms(event.output_event, start + Duration::from_secs(14)),
            Some(13000)
        );
        for kind in ["response.failed", "response.incomplete", "error"] {
            let mut terminal = LastUpstreamEvent::default();
            terminal.observe(kind, 1000, start);
            assert!(terminal.terminal_event_seen);
            assert!(!terminal.response_completed_seen);
        }
    }

    #[test]
    fn last_event_uses_fixed_names_and_monotonic_age() {
        let start = Instant::now();
        let mut event = LastUpstreamEvent::default();
        assert_eq!(event.fields(start), ("none", None, None));
        event.observe("response.function_call_arguments.delta", 2000, start);
        assert_eq!(
            event.fields(start + Duration::from_secs(13)),
            (
                "response.function_call_arguments.delta",
                Some(2000),
                Some(13000)
            )
        );
        for kind in [
            "response.custom_tool_call_input.delta",
            "response.custom_tool_call_input.done",
            "codex.response.metadata",
            "codex.rate_limits",
            "responsesapi.websocket_timing",
        ] {
            event.observe(kind, 2000, start);
            assert_eq!(event.fields(start).0, kind);
        }
        // Neither an arbitrary event type nor upstream-supplied timestamps are retained.
        event.observe(
            "private-content-marker",
            1000,
            start + Duration::from_secs(14),
        );
        assert_eq!(
            event.fields(start + Duration::from_secs(16)),
            ("other", Some(1000), Some(2000))
        );
    }

    #[test]
    fn interruption_has_a_codex_terminal_failure_without_success() {
        let wire = sse_error(
            "upstream_interrupted",
            "stream interrupted; do not retry blindly",
        );
        let mut decoder = SseDecoder::default();
        let frames = decoder.push(wire.as_bytes()).unwrap();
        assert_eq!(frames.len(), 2);
        let failed = frames[1].event.as_ref().unwrap();
        assert_eq!(failed["type"], "response.failed");
        assert_eq!(failed["response"]["status"], "failed");
        assert_eq!(failed["response"]["error"]["code"], "upstream_interrupted");
        assert!(!wire.contains("response.completed"));
    }

    #[tokio::test]
    async fn heartbeat_preserves_chunks_and_stops_when_producer_closes() {
        let (send, mut receive) = mpsc::channel(1);
        let interval = Duration::from_millis(10);
        let heartbeat = next_sse_chunk(&mut receive, interval).await.unwrap();
        assert_eq!(heartbeat, "event: ping\ndata: {\"type\":\"ping\"}\n\n");
        let terminal = Bytes::from_static(b"event: response.completed\ndata: {}\n\n");
        send.send(terminal.clone()).await.unwrap();
        drop(send);
        assert_eq!(next_sse_chunk(&mut receive, interval).await, Some(terminal));
        assert_eq!(next_sse_chunk(&mut receive, interval).await, None);
    }
}
