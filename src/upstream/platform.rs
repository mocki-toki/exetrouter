//! Same-model Platform fallback is a quota exception, not an authentication or
//! operational-backoff bypass. Native tools continue using Codex-only selection.
use super::*;
use crate::platform::routes;

#[derive(PartialEq)]
enum Recovery {
    Ready(i64),
    NeedsQuota(i64),
}

impl Upstream {
    /// An owned Platform route does not authorize spending on a new model.
    /// Use a fresh, complete native inventory just as for linked transfers.
    pub(crate) async fn check_owned_platform_model(
        &self,
        model: &str,
    ) -> std::result::Result<(), SelectError> {
        let model = model.to_owned();
        let eligible = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                routes::linked_platform_eligible(&tx, &model, Utc::now().timestamp(), false)
            })
            .await
            .map_err(|_| SelectError::UpstreamUnavailable)?;
        if eligible {
            Ok(())
        } else {
            Err(SelectError::ModelUnavailable)
        }
    }

    pub(crate) async fn replay_replacement(&self, model: &str, owner: i64) -> Option<Selection> {
        self.select_replay(model, owner)
            .await
            .ok()
            .filter(|account| account.info.id != owner)
    }

    /// A client replay ticket preserves the original pair, even if another
    /// account ranks higher. It never authorizes spending or opaque context.
    pub(crate) async fn select_replay(
        &self,
        model: &str,
        owner: i64,
    ) -> std::result::Result<Selection, SelectError> {
        if owner < 0 {
            return self.select_continuation(model, None, Some(owner)).await;
        }
        if !self.routing_policy().await?.codex() {
            return self.linked_platform(model, owner).await;
        }
        let pinned = self.select_pinned(model, owner).await;
        if matches!(pinned, Err(SelectError::ModelUnavailable)) {
            return self
                .linked_platform_model_switch(model, owner)
                .await
                .or(pinned);
        }
        if matches!(pinned, Ok(_) | Err(SelectError::Cooldown(_)))
            && self.quota_exhausted(owner).await?
        {
            if let Ok(project) = self.linked_platform(model, owner).await {
                return Ok(project);
            }
        }
        pinned
    }

    #[cfg(test)]
    pub(crate) async fn select_after_quota_refusal(
        &self,
        model: &str,
        previous: i64,
        excluded: &[i64],
        same_pair: bool,
    ) -> std::result::Result<Selection, SelectError> {
        self.select_after_quota_excluding(model, previous, excluded, same_pair, &[])
            .await
    }

    // Guard exclusions are not quota attempts and must not affect pair history.
    pub(crate) async fn select_after_quota_excluding(
        &self,
        model: &str,
        previous: i64,
        excluded: &[i64],
        same_pair: bool,
        avoid: &[i64],
    ) -> std::result::Result<Selection, SelectError> {
        self.check_migration_source(previous).await?;
        let alternate = if previous < 0 {
            self.recovered_codex(model, previous)
                .await
                .ok_or(SelectError::UpstreamUnavailable)?
        } else if excluded.iter().any(|&id| id < 0) {
            // This retry chain already attempted Platform and returned to Codex.
            return Err(SelectError::UpstreamUnavailable);
        } else if same_pair {
            self.linked_platform(model, previous).await?
        } else {
            let alternate = self
                .select_excluding(model, None, &[excluded, avoid].concat())
                .await?;
            if alternate.info.id < 0 {
                self.linked_platform(model, previous).await?
            } else {
                alternate
            }
        };
        self.check_migration_source(previous).await?;
        if excluded.contains(&alternate.info.id) || avoid.contains(&alternate.info.id) {
            Err(SelectError::UpstreamUnavailable)
        } else {
            Ok(alternate)
        }
    }

    pub(super) async fn linked_platform_model_switch(
        &self,
        model: &str,
        parent: i64,
    ) -> std::result::Result<Selection, SelectError> {
        self.policy_for_model(model, false).await?;
        self.select_linked_platform(model, parent, true).await
    }

    pub(crate) async fn linked_platform(
        &self,
        model: &str,
        parent: i64,
    ) -> std::result::Result<Selection, SelectError> {
        self.select_linked_platform(model, parent, false).await
    }

    async fn select_linked_platform(
        &self,
        model: &str,
        parent: i64,
        platform_only: bool,
    ) -> std::result::Result<Selection, SelectError> {
        let route = match self
            .linked_platform_route(model, parent, platform_only, None)
            .await?
        {
            Some(route) => route,
            None => {
                self.refresh_stale_codex_catalogs().await;
                self.linked_platform_route(model, parent, platform_only, None)
                    .await?
                    .ok_or(SelectError::ModelUnavailable)?
            }
        };
        let selection = self.select_pinned(model, route).await?;
        let selected = Some((route, selection.info.generation));
        if self
            .linked_platform_route(model, parent, platform_only, selected)
            .await?
            != Some(route)
        {
            return Err(SelectError::ModelUnavailable);
        }
        Ok(selection)
    }

    async fn linked_platform_route(
        &self,
        model: &str,
        parent: i64,
        platform_only: bool,
        selected: Option<(i64, i64)>,
    ) -> std::result::Result<Option<i64>, SelectError> {
        let requested = model.to_owned();
        let vault = self.vault.clone();
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let now = Utc::now().timestamp();
                let Some(route) = routes::linked_project(&tx, parent)? else {
                    return Ok(Err(SelectError::ModelUnavailable));
                };
                if let Err(error) = migration_source(&tx, &vault, parent, now)? {
                    return Ok(Err(error));
                }
                if !routes::linked_platform_eligible(&tx, &requested, now, platform_only)? {
                    return Ok(Ok(None));
                }
                if let Some((id, generation)) = selected {
                    let current = routes::account(&tx, &vault, route, now)?;
                    if route != id || current.info.generation != generation {
                        return Ok(Err(SelectError::UpstreamUnavailable));
                    }
                    if let Some(error) =
                        owned_pause(current.info.cooldown_until, current.info.health_until)
                    {
                        return Ok(Err(error));
                    }
                    if !routes::models(&tx, route, now)?
                        .iter()
                        .any(|entry| entry.id == requested)
                    {
                        return Ok(Err(SelectError::ModelUnavailable));
                    }
                }
                Ok(Ok(Some(route)))
            })
            .await
            .map_err(|_| SelectError::UpstreamUnavailable)?
    }

    async fn refresh_stale_codex_catalogs(&self) {
        // Share discovery's lock and concurrency bound. This deadline can drop
        // catalog reads, so use only existing access credentials. Starting an
        // OAuth rotation here could lose a rotated token before it is saved.
        let _ = tokio::time::timeout(Duration::from_secs(30), async {
            if !self
                .db
                .call(|conn| stale_codex_catalogs(conn, Utc::now().timestamp()))
                .await
                .is_ok_and(|ids| !ids.is_empty())
            {
                return;
            }
            let _guard = self.catalog_lock.lock().await;
            let Ok(ids) = self
                .db
                .call(|conn| stale_codex_catalogs(conn, Utc::now().timestamp()))
                .await
            else {
                return;
            };
            futures_util::stream::iter(ids)
                .map(|id| self.refresh_codex_catalog_with_current_access(id))
                .buffer_unordered(4)
                .for_each(|_| async {})
                .await;
        })
        .await;
    }

    async fn refresh_codex_catalog_with_current_access(&self, id: i64) -> Result<()> {
        let vault = self.vault.clone();
        let account = self
            .db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let now = Utc::now().timestamp();
                if !account_enabled(&tx, id)? || crate::health::paused(&tx, id, now)?.is_some() {
                    return Ok(None);
                }
                let account = oauth::load(&tx, &vault, id)?;
                let usable = account.info.state == "active"
                    && account.info.expires_at > now + oauth::MIN_ACCESS_VALIDITY_SECONDS;
                Ok(usable.then_some(account))
            })
            .await?;
        if let Some(account) = account {
            self.codex_account_models(account).await?;
        }
        Ok(())
    }

    pub(crate) async fn recovered_codex(&self, model: &str, project: i64) -> Option<Selection> {
        let recovery = self.codex_recovery(project).await?;
        let parent = match recovery {
            Recovery::Ready(id) | Recovery::NeedsQuota(id) => id,
        };
        // Check the model before probing usage: a Platform-only request cannot return.
        let selection = self.select_pinned(model, parent).await.ok()?;
        if matches!(recovery, Recovery::NeedsQuota(_)) {
            // Coalesce concurrent returns without growing a per-session lock map.
            let lock = &self.recovery_locks[parent as usize % self.recovery_locks.len()];
            let _guard = tokio::time::timeout(Duration::from_secs(3), lock.lock())
                .await
                .ok()?;
            if self.codex_recovery(project).await? == recovery {
                self.refresh_recovery_quota(&selection).await.ok()?;
            }
        }
        self.check_cooldown(&selection).await.ok()?;
        (self.codex_recovery(project).await == Some(Recovery::Ready(parent))).then_some(selection)
    }

    async fn codex_recovery(&self, project: i64) -> Option<Recovery> {
        let vault = self.vault.clone();
        self.db
            .call(move |conn| {
                let tx = conn.transaction()?;
                let policy = crate::platform::Policy::read(&tx)?;
                let now = Utc::now().timestamp();
                if !policy.codex() || migration_source(&tx, &vault, project, now)?.is_err() {
                    return Ok(None);
                }
                let parent = routes::parent(&tx, project)?;
                if !account_enabled(&tx, parent)?
                    || routes::linked_project(&tx, parent)? != Some(project)
                {
                    return Ok(None);
                }
                let quota = crate::quota::summary(&tx, parent, now)?;
                let ready = !policy.platform()
                    || (quota.status == "observed"
                        && (quota.windows.iter().all(|w| w.remaining_percent > 0.)
                            || (quota.included_exhausted(now) && quota.has_usable_credits(now))));
                if ready {
                    return Ok(Some(Recovery::Ready(parent)));
                }
                if matches!(quota.status.as_str(), "unknown" | "stale")
                    && migration_source(&tx, &vault, parent, now)?.is_ok()
                {
                    return Ok(Some(Recovery::NeedsQuota(parent)));
                }
                Ok(None)
            })
            .await
            .ok()
            .flatten()
    }

    pub(crate) async fn linked_resources(&self, first: i64, second: i64) -> crate::Result<bool> {
        if (first < 0) == (second < 0) {
            return Ok(false);
        }
        let (project, parent) = (first.min(second), first.max(second));
        self.db
            .call(move |conn| Ok(routes::linked_project(conn, parent)? == Some(project)))
            .await
    }

    pub(super) async fn routing_policy(
        &self,
    ) -> std::result::Result<crate::platform::Policy, SelectError> {
        self.db
            .call(|conn| crate::platform::Policy::read(conn))
            .await
            .map_err(|_| SelectError::UpstreamUnavailable)
    }

    async fn policy_for_model(
        &self,
        model: &str,
        embedding: bool,
    ) -> std::result::Result<crate::platform::Policy, SelectError> {
        let id = model.to_owned();
        let (policy, is_embedding) = self
            .db
            .call(move |conn| {
                Ok((
                    crate::platform::Policy::read(conn)?,
                    crate::discovery::embedding(conn, &id)?,
                ))
            })
            .await
            .map_err(|_| SelectError::UpstreamUnavailable)?;
        if is_embedding != embedding {
            return Err(SelectError::ModelUnavailable);
        }
        Ok(policy)
    }

    pub(crate) async fn select_excluding(
        &self,
        model: &str,
        affinity: Option<&str>,
        excluded: &[i64],
    ) -> std::result::Result<Selection, SelectError> {
        let policy = self.policy_for_model(model, false).await?;
        if !policy.codex() {
            return self
                .select_platform_discover(model, affinity, excluded, false)
                .await;
        }
        let native = self.select_codex_excluding(model, affinity, excluded).await;
        if !policy.platform() || matches!(&native, Err(SelectError::Backoff(_))) {
            return native;
        }
        if let Ok(account) = &native {
            if !self.quota_exhausted(account.info.id).await? {
                return native;
            }
        }
        let requested = model.to_owned();
        let eligible = self
            .db
            .call(move |conn| routes::fallback_eligible(conn, &requested, Utc::now().timestamp()))
            .await
            .map_err(|_| SelectError::UpstreamUnavailable)?;
        if !eligible {
            return native;
        }
        self.select_platform_discover(model, affinity, excluded, false)
            .await
            .or(native)
    }

    pub(crate) async fn select_embedding(
        &self,
        model: &str,
    ) -> std::result::Result<Selection, SelectError> {
        if !self.policy_for_model(model, true).await?.platform() {
            return Err(SelectError::ModelUnavailable);
        }
        self.select_platform_discover(model, None, &[], true).await
    }

    async fn select_platform_discover(
        &self,
        model: &str,
        affinity: Option<&str>,
        excluded: &[i64],
        embedding: bool,
    ) -> std::result::Result<Selection, SelectError> {
        match self
            .select_platform(model, affinity, excluded, embedding)
            .await
        {
            Err(SelectError::ModelUnavailable) => {
                {
                    let _guard = self.catalog_lock.lock().await;
                    crate::platform::route_catalog(
                        &self.db,
                        &self.vault,
                        &self.config.platform_base,
                    )
                    .await
                    .map_err(|_| SelectError::UpstreamUnavailable)?;
                }
                self.select_platform(model, affinity, excluded, embedding)
                    .await
            }
            result => result,
        }
    }

    async fn select_platform(
        &self,
        model: &str,
        affinity: Option<&str>,
        excluded: &[i64],
        embedding: bool,
    ) -> std::result::Result<Selection, SelectError> {
        let vault = self.vault.clone();
        let requested = model.to_owned();
        let excluded = excluded.to_vec();
        let (mut candidates, wait) = self
            .db
            .call(move |conn| {
                let now = Utc::now().timestamp();
                let mut candidates = Vec::new();
                let mut wait = None;
                if !crate::platform::Policy::read(conn)?.platform_model(conn, &requested, now)? {
                    return Ok((candidates, wait));
                }
                for id in routes::owners(conn)? {
                    if excluded.contains(&id) {
                        continue;
                    }
                    let Ok(account) = routes::account(conn, &vault, id, now) else {
                        continue;
                    };
                    if routes::models(conn, id, now).is_ok_and(|models| {
                        models
                            .iter()
                            .any(|m| m.id == requested && m.is_embedding() == embedding)
                    }) {
                        if let Some((until, quota)) = account
                            .info
                            .cooldown_until
                            .map(|t| (t, true))
                            .into_iter()
                            .chain(account.info.health_until.map(|t| (t, false)))
                            .max()
                        {
                            if wait.is_none_or(|(old, _)| until < old) {
                                wait = Some((until, quota));
                            }
                            continue;
                        }
                        candidates.push(crate::pool::Candidate {
                            id,
                            quota: None,
                            routing: Default::default(),
                        });
                    }
                }
                Ok((candidates, wait))
            })
            .await
            .map_err(|_| SelectError::UpstreamUnavailable)?;
        while let Some(reservation) = self.pool.reserve_affinity(&candidates, affinity) {
            let id = reservation.id;
            candidates.retain(|c| c.id != id);
            if let Ok(account) = self.account(id).await {
                if self
                    .validate_model(&account, model, embedding)
                    .await
                    .is_ok()
                {
                    return Ok(Selection {
                        account,
                        _reservation: reservation,
                    });
                }
            }
        }
        Err(if wait.is_some() {
            wait_error(wait)
        } else {
            SelectError::ModelUnavailable
        })
    }
}

fn stale_codex_catalogs(conn: &rusqlite::Connection, now: i64) -> Result<Vec<i64>> {
    let policy = crate::platform::Policy::read(conn)?;
    if !policy.codex() || !policy.platform() {
        return Ok(Vec::new());
    }
    Ok(routes::incomplete_codex_catalogs(conn, now)?
        .into_iter()
        .filter_map(|(id, has_current_access)| has_current_access.then_some(id))
        .collect())
}
