//! Admission for opt-in tokens. Only synthetic requests reach the detector.
use super::*;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock, Weak},
};
use tokio_util::sync::CancellationToken;

use crate::server_config::{ModelGuard, ModelRule};
type SessionId = [u8; 32];
const MODEL_FALLBACK_DETECTED: &str = "model_fallback_detected";
type Flight = Arc<tokio::sync::Mutex<Option<Sample>>>;

#[derive(Default)]
pub(in crate::server) struct Registry {
    policy: ModelGuard,
    sessions: Mutex<HashMap<SessionId, Weak<CancellationToken>>>,
    routes: Mutex<HashMap<Route, Flight>>,
}

#[derive(Hash, PartialEq, Eq, Clone)]
struct Route {
    model: String,
    resource: i64,
    generation: i64,
    tier: Option<String>,
    effort: Option<String>,
    lite: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Verified,
    Downgrade,
    Unknown,
}

struct Sample {
    at: Instant,
    verdict: Verdict,
    uses: u8,
    buffering_seen: bool,
}
impl Sample {
    fn take(&mut self) -> Option<Verdict> {
        let ttl = if self.verdict == Verdict::Unknown {
            30
        } else {
            300
        };
        if self.at.elapsed() >= Duration::from_secs(ttl) || self.uses >= 25 {
            return None;
        }
        if self.verdict == Verdict::Verified {
            self.uses += 1;
        }
        Some(self.verdict)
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
            let oldest = routes
                .iter()
                .filter(|(_, v)| Arc::strong_count(v) == 1)
                .min_by_key(|(_, v)| v.try_lock().ok().and_then(|s| s.as_ref().map(|s| s.at)))?
                .0
                .clone();
            routes.remove(&oldest);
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
    Downgrade,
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
            Self::Downgrade => (
                MODEL_FALLBACK_DETECTED,
                "Model downgrade detected. Session terminated. Start a new session.",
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
        .call(move |conn| {
            Ok(conn.query_row(
                "SELECT coalesce(model_guard,?3) FROM access_tokens WHERE user_id=?1 AND id=?2
             AND disabled=0 AND revoked_at IS NULL AND expires_at>unixepoch()",
                rusqlite::params![user, token, default],
                |row| row.get(0),
            )?)
        })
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
    id: Option<SessionId>,
    signal: Arc<CancellationToken>,
    observed: Option<(Flight, Instant)>,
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
            .call(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM terminated_sessions WHERE digest=?1)",
                    [id],
                    |r| r.get(0),
                )?)
            })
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
            observed: None,
        })
    }
    pub(super) async fn cancelled(&self) {
        self.signal.cancelled().await
    }
    pub(super) fn dead(&self) -> bool {
        self.signal.is_cancelled()
    }

    async fn decide(&self, db: &Database, verdict: Verdict) -> std::result::Result<(), Failure> {
        if self.dead() {
            return Err(Failure::Terminated);
        }
        match verdict {
            Verdict::Verified => Ok(()),
            Verdict::Unknown => Err(Failure::Unknown),
            Verdict::Downgrade => {
                let id = self.id.expect("guarded session");
                self.signal.cancel();
                db.call(move |conn| {
                    conn.execute(
                        "INSERT INTO terminated_sessions(digest,reason,terminated_at) VALUES(?1,?2,unixepoch())
                         ON CONFLICT(digest) DO NOTHING",
                        rusqlite::params![id, MODEL_FALLBACK_DETECTED],
                    )?;
                    Ok(())
                })
                .await
                .map_err(|_| Failure::Unknown)?;
                Err(Failure::Downgrade)
            }
        }
    }
    // This undocumented HTTP hint can only expire a positive sample. Never
    // infer identity from it or invalidate a newer check for a delayed reply.
    pub(super) fn observe_http(&self, headers: &HeaderMap) {
        let Some((flight, at)) = &self.observed else {
            return;
        };
        let Ok(mut entry) = flight.try_lock() else {
            return;
        };
        let Some(sample) = entry
            .as_mut()
            .filter(|s| s.at == *at && s.verdict == Verdict::Verified)
        else {
            return;
        };
        if headers
            .get("x-codex-safety-buffering-enabled")
            .is_some_and(|v| v == "true")
        {
            sample.buffering_seen = true;
        } else if sample.buffering_seen {
            *entry = None;
        }
    }
    pub(super) async fn verify(
        &mut self,
        state: &AppState,
        identity: &Identity,
        account: &Account,
        payload: &Value,
        platform: PlatformAdmission,
    ) -> std::result::Result<(), Failure> {
        if self.id.is_none() {
            return Ok(());
        }
        let option = |value: &Value| match value {
            Value::Null => Ok(None),
            Value::String(s)
                if s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                Ok(Some(s.clone()))
            }
            _ => Err(Failure::Unknown),
        };
        let model = payload["model"]
            .as_str()
            .ok_or(Failure::Unknown)?
            .to_owned();
        let route = Route {
            model,
            resource: account.info.id,
            generation: account.info.generation,
            tier: option(&payload["service_tier"])?,
            effort: option(&payload["reasoning"]["effort"])?,
            lite: lite_mode(identity).map_err(|_| Failure::Unknown)?,
        };
        let flight = state.guard.flight(route.clone()).ok_or(Failure::Unknown)?;
        let mut entry = tokio::select! { _=self.cancelled()=>return Err(Failure::Terminated),entry=flight.lock()=>entry };
        if self.dead() {
            return Err(Failure::Terminated);
        }
        let verdict = if let Some(v) = entry.as_mut().and_then(Sample::take) {
            v
        } else {
            // A disconnected leader drops the future and releases the lock. Avoid
            // immediately repeating already submitted probes for queued callers.
            *entry = Some(Sample {
                at: Instant::now(),
                verdict: Verdict::Unknown,
                uses: 0,
                buffering_seen: false,
            });
            let verdict = tokio::select! {
                _=self.cancelled()=>return Err(Failure::Terminated),
                _=wait_for_stop(state.stopped.clone())=>return Err(Failure::Unknown),
                outcome=round(state, identity, account, &route, platform)=>outcome.unwrap_or(Verdict::Unknown),
            };
            *entry = Some(Sample {
                at: Instant::now(),
                verdict,
                uses: 1,
                buffering_seen: false,
            });
            verdict
        };
        self.observed = entry.as_ref().map(|s| (flight.clone(), s.at));
        drop(entry);
        if verdict == Verdict::Verified && !token_is_active(state, identity).await {
            return Err(Failure::Unknown);
        }
        self.decide(&state.db, verdict).await
    }
}

fn detector() -> Option<&'static lmfpd::Detector> {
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

async fn round(
    state: &AppState,
    identity: &Identity,
    account: &Account,
    route: &Route,
    platform: PlatformAdmission,
) -> Option<Verdict> {
    let rule = state.guard.policy.models.get(&route.model)?;
    let detector = tokio::task::spawn_blocking(detector).await.ok()??;
    let challenges = lmfpd::generate_challenges(3).ok()?;
    // Reuse the caller's slot; parallelism must not exceed the normal admission limit.
    let permits: Vec<_> = (0..2)
        .map_while(|_| state.generation_slots.acquire(identity.user_id).ok())
        .collect();
    let replies = futures_util::stream::iter(challenges)
        .map(|challenge| probe(state, identity, account, route, platform, challenge))
        .buffered(1 + permits.len())
        .collect::<Vec<_>>()
        .await;
    let outputs = replies.into_iter().collect::<Option<Vec<_>>>()?;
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
    if !analysis.results.iter().any(|r| r.model == route.model) {
        return None;
    }
    Some(classify(
        &route.model,
        rule,
        &analysis.prediction,
        analysis.probability?,
    ))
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
    identity: &Identity,
    account: &Account,
    route: &Route,
    platform: PlatformAdmission,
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
        identity.user_id,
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
            Some((&scope.identity_session, &scope.thread)),
            crate::upstream::InferenceHeaders {
                turn_state: None,
                responses_lite: route.lite,
            },
        )
        .ok()?;
    let request = upstream.encode_post(account, request).await;
    if !token_is_active(state, identity).await {
        return None;
    }
    let id = RequestId::new();
    let mut pending = PendingProbe {
        state,
        id: Some(id.clone()),
    };
    let mut log = RequestLog::begin(
        state,
        record(
            identity,
            &id,
            account,
            &route.model,
            "model_guard",
            "internal",
        ),
        "http_sse",
        account,
        &[],
        platform,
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

    #[test]
    fn loss_of_buffering_header_expires_only_the_matching_verified_sample() {
        let at = Instant::now();
        let flight: Flight = Default::default();
        *flight.try_lock().unwrap() = Some(Sample {
            at,
            verdict: Verdict::Verified,
            uses: 1,
            buffering_seen: false,
        });
        let session = Session {
            observed: Some((flight.clone(), at)),
            ..Default::default()
        };
        session.observe_http(&HeaderMap::new());
        assert!(flight.try_lock().unwrap().is_some());
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-codex-safety-buffering-enabled",
            HeaderValue::from_static("true"),
        );
        session.observe_http(&headers);
        session.observe_http(&HeaderMap::new());
        assert!(flight.try_lock().unwrap().is_none());
        assert!(!session.dead());
    }

    #[test]
    fn verified_results_expire_by_use_or_age_and_failures_back_off() {
        let mut sample = Sample {
            buffering_seen: false,
            at: Instant::now(),
            verdict: Verdict::Verified,
            uses: 0,
        };
        for _ in 0..25 {
            assert_eq!(sample.take(), Some(Verdict::Verified));
        }
        assert_eq!(sample.take(), None);
        sample.uses = 0;
        sample.at -= Duration::from_secs(31);
        sample.verdict = Verdict::Unknown;
        assert_eq!(sample.take(), None);
        sample.verdict = Verdict::Downgrade;
        assert_eq!(sample.take(), Some(Verdict::Downgrade));
        sample.at -= Duration::from_secs(270);
        assert_eq!(sample.take(), None);
        sample.verdict = Verdict::Verified;
        assert_eq!(sample.take(), None);
    }

    #[tokio::test]
    async fn cancellation_is_isolated_and_persisted_only_for_downgrades() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("guard.sqlite"))
            .await
            .unwrap();
        let registry = Registry::default();
        let id = digest(&[1; 32], 1, "chat");
        let session = Session {
            id: Some(id),
            signal: registry.signal(id),
            observed: None,
        };
        let sibling = registry.signal(id);
        let other = registry.signal(digest(&[1; 32], 2, "chat"));
        assert_eq!(
            session.decide(&db, Verdict::Unknown).await,
            Err(Failure::Unknown)
        );
        assert!(!sibling.is_cancelled());
        assert_eq!(
            session.decide(&db, Verdict::Downgrade).await,
            Err(Failure::Downgrade)
        );
        assert!(sibling.is_cancelled());
        assert!(!other.is_cancelled());
        assert_eq!(
            session.decide(&db, Verdict::Verified).await,
            Err(Failure::Terminated)
        );
        assert_eq!(
            db.call(move |conn| Ok(conn.query_row(
                "SELECT reason FROM terminated_sessions WHERE digest=?1",
                [id],
                |r| r.get::<_, String>(0)
            )?))
            .await
            .unwrap(),
            "model_fallback_detected"
        );
    }
}
