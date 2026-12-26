//! Admission for opt-in tokens. Only synthetic requests reach the detector.
use super::*;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Mutex, Weak},
};
use tokio_util::sync::CancellationToken;

use crate::server_config::ModelGuard;
type SessionId = [u8; 32];

mod monitor;
use crate::model_guard::{self as observations, Route, Score, Verdict};
use monitor::{Flight, Member};

#[derive(Default)]
pub(in crate::server) struct Registry {
    policy: ModelGuard,
    sessions: Mutex<HashMap<SessionId, Weak<CancellationToken>>>,
    routes: Mutex<HashMap<Route, Flight>>,
}

impl Route {
    fn new(
        identity: &Identity,
        payload: &Value,
        resource: i64,
        generation: i64,
    ) -> std::result::Result<Self, Failure> {
        let option = |value: &Value| match value {
            Value::Null => Ok(None),
            Value::String(s)
                if s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                Ok(Some(s.clone()))
            }
            _ => Err(Failure::Unknown),
        };
        Ok(Self {
            model: payload["model"]
                .as_str()
                .ok_or(Failure::Unknown)?
                .to_owned(),
            resource,
            generation,
            tier: option(&payload["service_tier"])?,
            effort: option(&payload["reasoning"]["effort"])?,
            lite: lite_mode(identity).map_err(|_| Failure::Unknown)?,
        })
    }
    fn profile(&self, policy: &ModelGuard) -> std::result::Result<[u8; 32], Failure> {
        let rule = policy.models.get(&self.model).ok_or(Failure::Unsupported)?;
        // Change the version when changing detector data or classification thresholds.
        let bytes = serde_json::to_vec(&(
            "dubias-v1",
            &self.model,
            rule,
            &self.tier,
            &self.effort,
            self.lite,
        ))
        .map_err(|_| Failure::Unknown)?;
        Ok(Sha256::digest(bytes).into())
    }
}

impl Registry {
    pub(in crate::server) fn new(policy: ModelGuard) -> Self {
        Self {
            policy,
            ..Default::default()
        }
    }
    fn flight(&self, key: Route) -> Option<Flight> {
        let mut routes = self.routes.lock().ok()?;
        if routes.len() >= 256 && !routes.contains_key(&key) {
            routes.retain(|_, flight| Arc::strong_count(flight) > 1);
            if routes.len() >= 256 {
                return None;
            }
        }
        Some(routes.entry(key).or_default().clone())
    }
    fn signal(&self, id: SessionId) -> Arc<CancellationToken> {
        let mut sessions = self.sessions.lock().expect("session registry");
        sessions.retain(|_, s| s.strong_count() > 0);
        if let Some(s) = sessions.get(&id).and_then(Weak::upgrade) {
            return s;
        }
        let signal = Arc::new(CancellationToken::new());
        sessions.insert(id, Arc::downgrade(&signal));
        signal
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Failure {
    Missing,
    Unsupported,
    Unknown,
    Terminated,
}
impl Failure {
    pub(super) fn error(self) -> Value {
        let (code, message) = match self {
            Self::Missing => (
                "model_guard_session_required",
                "A stable session identifier is required for model verification.",
            ),
            Self::Unsupported => (
                "model_verification_unavailable",
                "Model verification is unavailable for this request.",
            ),
            Self::Unknown => (
                "model_verification_failed",
                "The requested model could not be verified.",
            ),
            Self::Terminated => (
                "session_terminated",
                "Model guard terminated this session. Start a new session.",
            ),
        };
        json!({"type":"model_integrity_error","code":code,"message":message,"retryable":false})
    }
    pub(in crate::server) fn response(self) -> Response {
        (
            StatusCode::FORBIDDEN,
            [("x-should-retry", "false")],
            Json(json!({"error":self.error()})),
        )
            .into_response()
    }
    pub(super) async fn close(self, client: &mut WebSocket) {
        let _ = send_client(
            client,
            json!({"type":"error","status":403,"error":self.error()}).to_string(),
        )
        .await;
        let _ = send_client_message(
            client,
            Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1008,
                reason: "model integrity policy".into(),
            })),
        )
        .await;
    }
    pub(super) fn stream(self, chat: bool) -> Bytes {
        let error = self.error();
        let event = if chat {
            json!({"error":error})
        } else {
            json!({"type":"response.failed","response":{"status":"failed","error":error}})
        };
        let prefix = if chat { "" } else { "event: response.failed\n" };
        Bytes::from(format!("{prefix}data: {event}\n\n"))
    }
}

pub(in crate::server) async fn enabled(state: &AppState, user: i64, token: &str) -> Result<bool> {
    let token = token.to_owned();
    let default = state.guard.policy.default;
    state
        .db
        .call(move |conn| observations::enabled(conn, user, &token, default))
        .await
}

fn digest(key: &[u8], user: i64, hint: &str) -> SessionId {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC key");
    mac.update(b"exetrouter-session-v1\0");
    mac.update(&user.to_be_bytes());
    mac.update(hint.as_bytes());
    mac.finalize().into_bytes().into()
}

#[derive(Clone, Default)]
pub(super) struct Session {
    pub(super) id: Option<SessionId>,
    signal: Arc<CancellationToken>,
    membership: Option<(Flight, Arc<Member>)>,
    pub(super) affinity: Option<String>,
}

impl Session {
    pub(super) async fn open(
        state: &AppState,
        identity: &Identity,
        body: &Value,
        model: &str,
        previous: Option<&Self>,
    ) -> std::result::Result<Self, Failure> {
        let user = identity.user_id;
        if !enabled(state, user, &identity.token_id)
            .await
            .map_err(|_| Failure::Unknown)?
        {
            return Ok(Self::default());
        }
        let hint = identity
            .guard_hint
            .as_deref()
            .or_else(|| {
                body.pointer("/client_metadata/thread_id")
                    .and_then(Value::as_str)
            })
            .or(identity.thread_hint.as_deref())
            .or_else(|| {
                body.pointer("/client_metadata/session_id")
                    .and_then(Value::as_str)
            })
            .or(identity.cache_hint.as_deref())
            .or_else(|| body.get("prompt_cache_key").and_then(Value::as_str));
        let bound = previous.and_then(|s| s.id);
        let id = match hint {
            Some(h)
                if !h.trim().is_empty() && h.len() <= 256 && !h.chars().any(char::is_control) =>
            {
                digest(&state.key, user, h)
            }
            None => bound.ok_or(Failure::Missing)?,
            _ => return Err(Failure::Missing),
        };
        if bound.is_some_and(|b| b != id) {
            return Err(Failure::Missing);
        }
        let signal = state.guard.signal(id);
        let dead: bool = state
            .db
            .call(move |conn| observations::terminated(conn, id))
            .await
            .map_err(|_| Failure::Unknown)?;
        if dead || signal.is_cancelled() {
            return Err(Failure::Terminated);
        }
        if !state.guard.policy.models.contains_key(model) {
            return Err(Failure::Unsupported);
        }
        Ok(Self {
            id: Some(id),
            signal,
            ..Default::default()
        })
    }
    pub(super) async fn cancelled(&self) {
        self.signal.cancelled().await
    }
    pub(super) fn dead(&self) -> bool {
        self.signal.is_cancelled()
    }
}

async fn round(
    state: &AppState,
    member: &Member,
    account: &Account,
    route: &Route,
    investigate: bool,
    check_id: i64,
) -> Option<Score> {
    let rule = state.guard.policy.models.get(&route.model)?;
    let detector = tokio::task::spawn_blocking(observations::detector)
        .await
        .ok()??;
    let challenges = lmfpd::generate_challenges(3).ok()?;
    // Background work owns its slots; never borrow the foreground request's permit.
    let _first = loop {
        if let Some(permit) = state.generation_slots.background(member.user) {
            break permit;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let permits: Vec<_> = (0..2)
        .map_while(|_| state.generation_slots.background(member.user))
        .collect();
    let replies = futures_util::stream::iter(challenges)
        .map(|challenge| {
            probe(
                state,
                member,
                account,
                route,
                investigate,
                check_id,
                challenge,
            )
        })
        .buffered(1 + permits.len())
        .collect::<Vec<_>>()
        .await;
    let outputs = replies.into_iter().collect::<Option<Vec<_>>>()?;
    observations::score(detector, outputs, &route.model, rule).await
}

// RequestLog::begin can commit even when the requesting socket closes while
// awaiting the database worker. Queue cleanup after the insert in that case.
struct PendingProbe<'a> {
    state: &'a AppState,
    id: Option<RequestId>,
}
impl Drop for PendingProbe<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let db = self.state.db.clone();
            self.state.jobs.spawn(async move {
                let _=db.call(move|conn|{
                    conn.execute("UPDATE usage_events SET status='aborted_unknown' WHERE request_id=?1 AND status IN ('accepted','sent')",[id.0])?;
                    Ok(())
                }).await;
            });
        }
    }
}

async fn probe(
    state: &AppState,
    member: &Member,
    account: &Account,
    route: &Route,
    investigate: bool,
    check_id: i64,
    challenge: lmfpd::Challenge,
) -> Option<lmfpd::Output> {
    let upstream = state.upstream.as_ref()?;
    let mut body = json!({"model":route.model,"instructions":"","input":[{"role":"user","content":[{"type":"input_text","text":challenge.prompt}]}],"store":false,"stream":true});
    if let Some(tier) = &route.tier {
        body["service_tier"] = json!(tier);
    }
    if let Some(effort) = &route.effort {
        body["reasoning"] = json!({"effort":effort});
    }
    let random = RequestId::new();
    let scope = crate::cache::prepare(
        &state.key,
        member.user,
        &mut body,
        Some(&random.0),
        None,
        None,
    )
    .ok()?;
    let request = upstream
        .prepare_post(
            account,
            "responses",
            &body,
            Some((
                if investigate {
                    &member.upstream_session
                } else {
                    &scope.identity_session
                },
                &scope.thread,
            )),
            crate::upstream::InferenceHeaders {
                turn_state: None,
                responses_lite: route.lite,
            },
        )
        .ok()?;
    let request = upstream.encode_post(account, request).await;
    if !enabled(state, member.user, &member.token).await.ok()? {
        return None;
    }
    let id = RequestId::new();
    let mut pending = PendingProbe {
        state,
        id: Some(id.clone()),
    };
    let mut log = RequestLog::begin(
        state,
        RequestRecord {
            session_digest: investigate.then_some(member.id),
            model_guard_check_id: Some(check_id),
            request_id: id.0.clone(),
            user_id: member.user,
            token_id: member.token.clone(),
            account_id: account.info.id,
            surface: "model_guard",
            model: route.model.clone(),
            client_transport: "internal",
        },
        "http_sse",
        account,
        &[],
        member.platform,
        [None, None],
    )
    .await
    .ok()?;
    if log.sent().await.is_err() {
        let _ = log.finish("local_rejected", Counters::default()).await;
        return None;
    }
    let read = async {
        let response = upstream
            .submit_post(account, request, log.health_order)
            .await
            .ok()?;
        log.buffering.headers(response.headers());
        let now = chrono::Utc::now().timestamp();
        let observation =
            crate::quota::headers(response.headers(), response.status().as_u16(), now);
        if account.info.id > 0 {
            log.quota(observation, now).await.ok()?;
        }
        if !response.status().is_success() {
            return None;
        }
        let mut stream = response.bytes_stream();
        let mut decoder = SseDecoder::default();
        let mut remaining = 4usize * 1024 * 1024;
        let mut text = String::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.ok()?;
            remaining = remaining.checked_sub(chunk.len())?;
            for frame in decoder.push(&chunk).ok()? {
                let Some(mut event) = frame.event else {
                    continue;
                };
                if event["type"] == "response.output_text.delta" {
                    text.push_str(event["delta"].as_str()?);
                }
                if log.observe(&mut event).await.ok()? {
                    if event["type"] != "response.completed" {
                        return None;
                    }
                    if text.is_empty() {
                        text = event
                            .pointer("/response/output/0/content/0/text")?
                            .as_str()?
                            .into();
                    }
                    return Some(lmfpd::Output {
                        text,
                        expected_count: challenge.expected_count,
                    });
                }
            }
        }
        None
    };
    let result = tokio::time::timeout(Duration::from_secs(60), read)
        .await
        .ok()
        .flatten();
    if !log.finalized {
        let _ = log.finish("interrupted", Counters::default()).await;
    }
    pending.id = None;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_is_isolated_by_user_and_conversation() {
        let registry = Registry::default();
        let id = digest(&[1; 32], 1, "chat");
        let sibling = registry.signal(id);
        let other = registry.signal(digest(&[1; 32], 2, "chat"));
        let fork = registry.signal(digest(&[1; 32], 1, "fork"));
        registry.signal(id).cancel();
        assert!(sibling.is_cancelled());
        assert!(!other.is_cancelled());
        assert!(!fork.is_cancelled());
    }
}
