//! Only the query revision varies. Both trials and regular account discovery
//! use the same authenticated endpoint, field allowlist and health fences.
use super::{
    account_enabled, account_headers, retry_at, store_model_catalog, Account, Model, Upstream,
    CODEX_CLIENT_VERSION,
};
use crate::{
    catalog,
    discovery::Registry,
    health::{self, Scope},
    oauth, Result,
};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json::Value;
use std::{collections::BTreeSet, time::Duration};

fn parse(bytes: &[u8], upgraded: bool) -> Result<Vec<Model>> {
    let value: Value = serde_json::from_slice(bytes)?;
    let rows = value["models"].as_array().ok_or("invalid model catalog")?;
    let mut ids = BTreeSet::new();
    let mut models = Vec::new();
    for row in rows {
        if row["visibility"] != "list" {
            continue;
        }
        let model = Model::parse(row)?;
        if !ids.insert(model.id.clone()) {
            return Err("duplicate visible model".into());
        }
        models.push(model);
    }
    // Preserve the pinned revision's historical list behavior. An upgrade
    // must supply enough metadata for both supported client projections.
    if upgraded {
        if models.is_empty() {
            return Err("no visible model for this catalog revision".into());
        }
        catalog::codex(&models)?;
        catalog::opencode_v2(&models)?;
    }
    Ok(models)
}

fn eligible(conn: &Connection, id: i64, generation: i64, now: i64) -> Result<bool> {
    Ok(account_enabled(conn, id)?
        && health::paused(conn, id, now)?.is_none()
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM oauth_accounts WHERE id=?1 AND generation=?2
            AND state='active' AND expires_at>?3)",
            params![id, generation, now + oauth::MIN_ACCESS_VALIDITY_SECONDS],
            |r| r.get::<_, bool>(0),
        )?)
}

fn discovery_paused(conn: &Connection, id: i64, generation: i64, now: i64) -> Result<bool> {
    Ok(health::catalog_retry(conn, id, generation)?.is_some_and(|until| until > now))
}

impl Upstream {
    /// A trial never leases/rotates credentials, invalidates a live account
    /// catalog, or holds the inference catalog lock across network I/O.
    pub(crate) async fn check_catalog_revision(&self) -> Result<()> {
        let vault = self.vault.clone();
        let Some((account, revision, order)) = self
            .db
            .call(move |conn| {
                let now = Utc::now().timestamp();
                let Some(revision) = Registry::candidate(conn, now)? else {
                    return Ok(None);
                };
                for info in oauth::list(conn)? {
                    if eligible(conn, info.id, info.generation, now)?
                        && !discovery_paused(conn, info.id, info.generation, now)?
                    {
                        let account = oauth::load(conn, &vault, info.id)?;
                        return Ok(Some((account, revision, health::next(conn)?)));
                    }
                }
                Ok(None)
            })
            .await?
        else {
            return Ok(());
        };
        let compatible = self
            .fetch_catalog(&account, &revision, order, true)
            .await?
            .is_some();
        let (id, generation) = (account.info.id, account.info.generation);
        self.db
            .call(move |conn| {
                let now = Utc::now().timestamp();
                if eligible(conn, id, generation, now)?
                    && !discovery_paused(conn, id, generation, now)?
                {
                    Registry::trial(conn, &revision, compatible, now)?;
                }
                Ok(())
            })
            .await
    }

    pub(super) async fn refresh_catalog(&self, account: &Account) -> Result<Vec<Model>> {
        let (id, generation) = (account.info.id, account.info.generation);
        let (revision, order) = self
            .db
            .call(move |conn| {
                if discovery_paused(conn, id, generation, Utc::now().timestamp())? {
                    return Err("model discovery is in backoff".into());
                }
                Ok((Registry::read(conn)?.codex, health::next(conn)?))
            })
            .await?;
        let mut models = self
            .fetch_catalog(account, &revision.working, order, false)
            .await?;
        let mut rollback = false;
        if models.is_none() {
            if let Some(previous) = revision.fallback() {
                if !self
                    .db
                    .call(move |conn| eligible(conn, id, generation, Utc::now().timestamp()))
                    .await?
                {
                    return Err("account changed during model discovery".into());
                }
                models = self.fetch_catalog(account, previous, order, false).await?;
                rollback = models.as_ref().is_some_and(|entries| !entries.is_empty());
            }
        }
        let Some(models) = models else {
            self.failure(account, Scope::Catalog, order, "catalog", None)
                .await?;
            return Err("invalid model discovery reply".into());
        };
        self.success(account, Scope::Catalog, order).await?;
        let cache = models.clone();
        self.db
            .call(move |conn| {
                let now = Utc::now().timestamp();
                store_model_catalog(conn, id, generation, cache, now)?;
                if rollback {
                    Registry::rollback(conn, &revision, now)?;
                }
                Ok(())
            })
            .await?;
        Ok(models)
    }

    /// `Ok(None)` is limited to format/version incompatibility. Authentication,
    /// transport, quota and operational errors never cause a version retry.
    async fn fetch_catalog(
        &self,
        account: &Account,
        revision: &str,
        order: i64,
        trial: bool,
    ) -> Result<Option<Vec<Model>>> {
        let response = self
            .client
            .get(format!("{}/models", self.config.base_url))
            .query(&[("client_version", revision)])
            .headers(account_headers(account)?)
            .timeout(Duration::from_secs(20))
            .send()
            .await;
        let mut retry = None;
        let mut transient = response
            .as_ref()
            .is_err_and(|error| error.is_timeout() || error.is_connect());
        if let Ok(response) = response {
            retry = retry_at(response.headers());
            let retry_hint = response.headers().contains_key("retry-after");
            transient = !retry_hint && matches!(response.status().as_u16(), 502..=504);
            match response.status().as_u16() {
                200 => {
                    if let Ok(bytes) = oauth::read_bounded(response, 1_048_576).await {
                        let models = parse(&bytes, revision != CODEX_CLIENT_VERSION).ok();
                        if models.is_some() || !retry_hint {
                            return Ok(models);
                        }
                    }
                }
                400 | 422 | 426 if !retry_hint => return Ok(None),
                401 => {
                    self.unauthorized(account, Scope::Catalog, order).await?;
                    return Err("model discovery rejected".into());
                }
                _ => {}
            }
        }
        if !(trial && transient) {
            let reason = if transient {
                "catalog_transient"
            } else {
                "catalog"
            };
            self.failure(account, Scope::Catalog, order, reason, retry)
                .await?;
        }
        Err("model discovery unavailable".into())
    }
}
