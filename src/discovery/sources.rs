//! Public discovery is independent of OAuth/key refresh. These GETs never
//! carry a bearer, account ID, private inventory, user query or client headers.
use super::{cards, pricing, version, Contract, Rates, Registry};
use crate::{store::Database, upstream::Upstream, Result};
use futures_util::StreamExt;
use serde::Deserialize;
use std::{collections::BTreeMap, time::Duration};
use tokio::{sync::watch, time};

const DOCS: &str = "https://developers.openai.com/api/docs";
const CODEX: &str = "https://registry.npmjs.org/@openai%2fcodex/latest";
pub(super) const VERSION_TTL: i64 = 3600;
pub(super) const DOCS_TTL: i64 = 6 * 3600;

struct Sources<'a> {
    client: &'a reqwest::Client,
    docs: &'a str,
    codex: &'a str,
}

impl Sources<'_> {
    async fn get(&self, url: &str, limit: usize) -> Result<String> {
        let response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .map_err(|_| "public metadata unavailable")?;
        if response.status() != reqwest::StatusCode::OK {
            return Err("public metadata rejected".into());
        }
        let bytes = crate::oauth::read_bounded(response, limit).await?;
        Ok(String::from_utf8(bytes)
            .map_err(|_| "invalid public metadata encoding")?
            .replace("\r\n", "\n"))
    }

    async fn latest(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Release {
            name: String,
            version: String,
        }
        let data = self.get(self.codex, 64 * 1024).await?;
        let release: Release = serde_json::from_str(&data).map_err(|_| "invalid Codex release")?;
        if release.name != "@openai/codex" || version(&release.version).is_none() {
            return Err("invalid Codex release".into());
        }
        Ok(release.version)
    }

    async fn prices(&self) -> Result<BTreeMap<String, Rates>> {
        pricing::parse(
            &self
                .get(&format!("{}/pricing.md", self.docs), 256 * 1024)
                .await?,
        )
    }

    async fn models(&self, old: &Registry) -> Result<(BTreeMap<String, Contract>, bool)> {
        let index = self
            .get(&format!("{}/models.md", self.docs), 128 * 1024)
            .await?;
        let ids = cards::index(&index)?;
        let mut results = futures_util::stream::iter(ids.clone())
            .map(|id| async move {
                let card = self
                    .get(&format!("{}/models/{id}.md", self.docs), 64 * 1024)
                    .await
                    .and_then(|text| cards::card(&id, &text, old.models.get(&id)));
                (id, card)
            })
            .buffer_unordered(4);
        let mut models = old.models.clone();
        let mut complete = true;
        let mut accepted = 0;
        while let Some((id, card)) = results.next().await {
            match card {
                Ok(Some(contract)) => {
                    models.insert(id, contract);
                    accepted += 1;
                }
                Ok(None) => {
                    models.remove(&id);
                }
                Err(_) => complete = false, // Keep the last known contract for just this card.
            }
        }
        // Only a full pass can retire links missing from the index. Explicit
        // withdrawals still apply if a different card is unavailable.
        if complete {
            models.retain(|id, _| ids.contains(id));
        }
        if accepted == 0 || models.len() * 2 < old.models.len() || models.len() > super::MAX_MODELS
        {
            return Err("incomplete public model catalog".into());
        }
        Ok((models, complete))
    }

    async fn refresh(&self, db: &Database) -> Result<()> {
        let Some((prior, codex, platform)) = db
            .call(|conn| {
                let (active, configured): (bool, bool) = conn.query_row(
                    "SELECT COUNT(*)>0, COUNT(c.account_id)>0 FROM oauth_accounts a
                 LEFT JOIN account_policy p ON p.account_id=a.id
                 LEFT JOIN account_platform_credentials c ON c.account_id=a.id
                 WHERE a.state='active' AND COALESCE(p.enabled,1)=1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if !active {
                    return Ok(None);
                }
                let policy = crate::platform::Policy::read(conn)?;
                Ok(Some((
                    Registry::read(conn)?,
                    policy.codex(),
                    policy.platform() && configured,
                )))
            })
            .await?
        else {
            return Ok(());
        };
        let now = chrono::Utc::now().timestamp();
        let due = |at: Option<i64>, ttl| at.is_none_or(|t| t > now || now - t >= ttl);
        let (latest, prices, models) = tokio::join!(
            fetch_if(
                codex && due(prior.codex.checked_at, VERSION_TTL),
                self.latest()
            ),
            fetch_if(
                (codex || platform) && due(prior.prices_at, DOCS_TTL),
                self.prices()
            ),
            fetch_if(
                platform && due(prior.models_at, DOCS_TTL) && due(prior.models_partial_at, 3600),
                self.models(&prior)
            )
        );
        if latest.is_none() && prices.is_none() && models.is_none() {
            return Ok(());
        }
        db.call(move |conn| {
            // Account discovery may have promoted a revision during the reads.
            let mut next = Registry::read(conn)?;
            if let Some(latest) = latest.filter(|v| version(v) >= version(&next.codex.working)) {
                if next.codex.latest.as_ref() != Some(&latest) {
                    next.codex.retry_at = None;
                }
                next.codex.latest = Some(latest);
                next.codex.checked_at = Some(now);
            }
            if let Some(prices) = prices {
                let mut merged = next.prices.clone();
                merged.extend(prices);
                if merged.len() <= super::MAX_PRICES {
                    next.prices = merged;
                    next.prices_at = Some(now);
                } else {
                    tracing::warn!(event = "public_price_catalog_too_large");
                }
            }
            if let Some((models, complete)) = models {
                next.models = models;
                next.models_partial_at = (!complete).then_some(now);
                if complete {
                    next.models_at = Some(now);
                } else {
                    tracing::warn!(event = "public_model_cards_incomplete");
                }
            }
            next.install(conn, true)
        })
        .await
    }
}

async fn fetch_if<T>(due: bool, fetch: impl std::future::Future<Output = Result<T>>) -> Option<T> {
    if !due {
        return None;
    }
    match time::timeout(Duration::from_secs(90), fetch).await {
        Ok(Ok(value)) => Some(value),
        _ => {
            tracing::warn!(event = "public_model_metadata_unavailable");
            None
        }
    }
}

pub(crate) async fn worker(upstream: &Upstream, mut stop: watch::Receiver<bool>) {
    if !upstream.config.production() || std::env::var_os("EXR_NO_UPDATE_CHECK").is_some() {
        return;
    }
    let sources = Sources {
        client: &upstream.client,
        docs: DOCS,
        codex: CODEX,
    };
    let mut tick = time::interval(Duration::from_secs(15 * 60));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    while !*stop.borrow() {
        tokio::select! { biased; _ = stop.changed() => break, _ = tick.tick() => {} }
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = async {
                if sources.refresh(&upstream.db).await.is_err() {
                    tracing::warn!(event="model_registry_refresh_failed");
                }
                if upstream.check_catalog_revision().await.is_err() {
                    tracing::warn!(event="codex_catalog_revision_check_failed");
                }
            } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{HeaderMap, StatusCode, Uri},
        routing::get,
        Router,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Feed {
        hits: usize,
        broken: bool,
    }

    async fn serve(
        State(state): State<Arc<Mutex<Feed>>>,
        uri: Uri,
        headers: HeaderMap,
    ) -> (StatusCode, &'static str) {
        for name in [
            "authorization",
            "chatgpt-account-id",
            "cookie",
            "openai-organization",
            "openai-project",
        ] {
            assert!(!headers.contains_key(name));
        }
        let mut feed = state.lock().unwrap();
        feed.hits += 1;
        if feed.broken {
            return match uri.path() {
                "/latest" => (StatusCode::OK, r#"{"name":"@openai/codex","version":"9.0.0-beta.1"}"#),
                "/pricing.md" => (StatusCode::OK, "Prices per 1M tokens.\nStandard\n### Standard pricing data\n| Model | Input | Output | Cached input |\n| --- |\n| next | $3 | $11 | $0.02 |\n"),
                "/models.md" => (StatusCode::OK, "# Models\n- [Next](/api/docs/models/next.md)\n"),
                _ => (StatusCode::SERVICE_UNAVAILABLE, "private-error-canary"),
            };
        }
        let body = match uri.path() {
            "/latest" => r#"{"name":"@openai/codex","version":"0.200.0","extra":"untrusted-canary"}"#,
            "/pricing.md" => "Prices per 1M tokens.\nStandard\n### Standard pricing data\n| Model | Input | Output | Cached input |\n| --- |\n| next | $2 | $10 | $0.01 |\n| price-only | $1 | $2 | $0.20 |\n",
            "/models.md" => "# Models\n- [Next](/api/docs/models/next.md)\n- [Vector](/api/docs/models/vector.md)\n",
            "/models/next.md" => "Model ID: `next`\nignored-canary\n## Model details\n- Input modalities: text\n- Output modalities: text\n- 64,000 context window\n- 8,000 max output tokens\n## Endpoints\n| Responses | `v1/responses` | Supported |\n## Supported features\n- streaming\n- function_calling\n",
            "/models/vector.md" => "Model ID: `vector`\n## Model details\n- Input modalities: text\n## Endpoints\n| Responses | `v1/responses` | Not supported |\n| Embeddings | `v1/embeddings` | Supported |\n",
            _ => panic!("unexpected discovery path"),
        };
        (StatusCode::OK, body)
    }

    #[tokio::test]
    async fn refresh_is_bounded_cached_and_keeps_good_sources_independent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.sqlite");
        let db = Database::open(path.clone()).await.unwrap();
        let state = Arc::new(Mutex::new(Feed::default()));
        let server = Router::new().fallback(get(serve)).with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(socket, server).await.unwrap() });
        let client = crate::upstream::http_client().unwrap();
        let source = Sources {
            client: &client,
            docs: &base,
            codex: &format!("{base}/latest"),
        };
        source.refresh(&db).await.unwrap();
        assert_eq!(
            state.lock().unwrap().hits,
            0,
            "empty pools make no public requests"
        );
        db.call(|conn| {
            conn.execute_batch("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('private-account-canary','active',X'00',9999999999,0);
                INSERT INTO account_platform_credentials(account_id,encrypted_admin_key,generation,configured_at) VALUES(1,X'00',1,1);")?;
            let mut r = Registry::bundled();
            r.models.retain(|id,_| id == "chat-latest");
            r.install(conn,false)
        }).await.unwrap();
        source.refresh(&db).await.unwrap();
        source.refresh(&db).await.unwrap();
        assert_eq!(state.lock().unwrap().hits, 5);
        let initial = db.call(|conn| Registry::read(conn)).await.unwrap();
        assert_eq!(initial.models.len(), 2);
        let report = initial.report(chrono::Utc::now().timestamp());
        assert_eq!(report.platform_status, "current");
        assert_eq!(report.prices_status, "current");
        assert_eq!(report.platform_contracts, 2);
        assert_eq!(report.codex_latest.as_deref(), Some("0.200.0"));
        assert_eq!(
            initial
                .report(report.prices_updated_at.unwrap() + DOCS_TTL)
                .prices_status,
            "stale"
        );
        assert_eq!(initial.models["vector"], Contract::Embeddings);
        assert_eq!(initial.prices["next"], [2000, 10000, 10, 2000, 10000, 10]);
        assert!(!initial.models.contains_key("price-only"));
        assert_eq!(initial.codex.latest.as_deref(), Some("0.200.0"));
        assert_eq!(initial.codex.working, crate::upstream::CODEX_CLIENT_VERSION);
        assert!(
            !std::fs::read_to_string(path.with_extension("sqlite.catalog.json"))
                .unwrap()
                .contains("canary")
        );
        state.lock().unwrap().broken = true;
        db.call(|conn| {
            let mut r = Registry::read(conn)?;
            r.models_at = None;
            r.prices_at = None;
            r.codex.checked_at = None;
            r.install(conn, false)
        })
        .await
        .unwrap();
        source.refresh(&db).await.unwrap();
        task.abort();
        let reopened = Database::open_existing(path).await.unwrap();
        let latest = reopened.call(|conn| Registry::read(conn)).await.unwrap();
        assert_eq!(latest.models, initial.models);
        assert_eq!(latest.codex.latest, initial.codex.latest);
        assert!(latest.codex.checked_at.is_none());
        assert!(latest.models_at.is_none());
        assert_eq!(latest.prices["next"], [3000, 11000, 20, 3000, 11000, 20]);
    }
}
