//! Demand-driven account monitoring. The route lock covers registration and
//! transitions only; neither foreground admission nor cancellation waits for probes.
use super::*;
use observations::{Admission, Demand};

pub(super) type Flight = Arc<tokio::sync::Mutex<Watch>>;
#[derive(Default)]
pub(super) struct Watch {
    retries: Option<Arc<Semaphore>>,
    active: Vec<Weak<Member>>,
    checking: Option<i64>,
    exposed: HashMap<SessionId, Arc<Member>>,
}

// Never retain a bearer, request body, raw cache key or upstream credential.
pub(super) struct Member {
    pub(super) options: ProbeOptions,
    pub(super) demand: Demand,
    pub(super) user: i64,
    pub(super) token: String,
    pub(super) upstream_session: String,
    pub(super) platform: PlatformAdmission,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl Session {
    pub(in crate::server::transport) async fn exclusions(
        &self,
        state: &Arc<AppState>,
        identity: &Identity,
        payload: &Value,
        preference: Option<&str>,
    ) -> std::result::Result<Vec<i64>, Failure> {
        let Some(id) = self.id else { return Ok(vec![]) };
        if !self.warmup && !observations::available().await {
            return Err(Failure::Unknown);
        }
        let mut route = Route::new(payload, 0, 0)?;
        let model = route.model.clone();
        let routes = state
            .db
            .call(move |conn| observations::exclusions(conn, &model, id, now()))
            .await
            .map_err(|_| Failure::Unknown)?;
        if !self.warmup && !routes.due.is_empty() {
            let upstream = state.upstream.as_ref().ok_or(Failure::Unknown)?;
            if let Ok(selected) = upstream.select_cached(&route.model, preference).await {
                if routes.due.contains(&selected.info.id) {
                    route.resource = selected.info.id;
                    route.generation = selected.info.generation;
                    let member = Arc::new(Member {
                        options: ProbeOptions::new(identity, payload)?,
                        demand: Demand::Recovery,
                        user: identity.user_id,
                        token: identity.token_id.clone(),
                        upstream_session: String::new(),
                        platform: PlatformAdmission::Ordinary,
                    });
                    let _ = schedule(state, route, member).await;
                }
            }
        }
        Ok(routes.avoid)
    }

    pub(in crate::server::transport) async fn verify(
        &mut self,
        state: &Arc<AppState>,
        identity: &Identity,
        account: &Account,
        payload: &Value,
        platform: PlatformAdmission,
        upstream_session: &str,
    ) -> std::result::Result<(), Failure> {
        // A non-generating WS warmup is never demand for monitoring,
        // verification or a session investigation. Recheck on the next frame.
        if self.warmup {
            return Ok(());
        }
        let policy = &state.guard.policy;
        if self.id.is_none()
            && !(policy.monitor_unguarded
                && payload["model"]
                    .as_str()
                    .is_some_and(|m| policy.models.contains_key(m)))
        {
            return Ok(());
        }
        let route = Route::new(payload, account.info.id, account.info.generation)?;
        let options = match ProbeOptions::new(identity, payload) {
            Err(_) if self.id.is_none() => return Ok(()),
            other => other?,
        };
        let member = Arc::new(Member {
            options,
            demand: self.id.map_or(Demand::Unguarded, Demand::Guarded),
            user: identity.user_id,
            token: identity.token_id.clone(),
            upstream_session: if self.id.is_some() {
                upstream_session.into()
            } else {
                String::new()
            },
            platform,
        });
        if self.id.is_none() {
            // No foreground wait, conversation membership or enforcement for passive demand.
            let app = state.clone();
            state.jobs.spawn(async move {
                if observations::available().await {
                    let _ = schedule(&app, route, member).await;
                }
            });
            return Ok(());
        };
        let result = schedule(state, route, member.clone()).await;
        if self.dead() {
            return Err(Failure::Terminated);
        }
        let flight = result?;
        self.membership = Some((flight, member));
        if !token_is_active(state, identity).await {
            return Err(Failure::Unknown);
        }
        Ok(())
    }
}

async fn schedule(
    state: &Arc<AppState>,
    route: Route,
    member: Arc<Member>,
) -> std::result::Result<Flight, Failure> {
    let demand = member.demand;
    let flight = state.guard.flight(route.clone()).ok_or(Failure::Unknown)?;
    let mut watch = flight.lock().await;
    watch.active.retain(|w| w.strong_count() > 0);
    if watch.checking.is_some() {
        let Some(id) = member.demand.session() else {
            return Err(Failure::Unknown);
        };
        if watch.exposed.len() >= 1024 && !watch.exposed.contains_key(&id) {
            return Err(Failure::Unknown);
        }
        watch.exposed.insert(id, member.clone());
    } else {
        let key = route.clone();
        let app = state.clone();
        let admission = state
            .db
            .call(move |conn| {
                observations::admit(
                    conn,
                    &app.weekly_capacity,
                    &key,
                    demand,
                    &app.guard.policy,
                    now(),
                )
            })
            .await
            .map_err(|_| Failure::Unknown)?;
        match admission {
            Admission::Blocked => return Err(Failure::Unknown),
            Admission::Allow(_) => {}
            Admission::Investigate(incident) => {
                let id = member.demand.session().ok_or(Failure::Unknown)?;
                let permit = watch
                    .retries
                    .get_or_insert_with(|| Arc::new(Semaphore::new(2)))
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| Failure::Unknown)?;
                let app = state.clone();
                let ticket = state
                    .db
                    .call(move |conn| {
                        observations::claim(
                            conn,
                            &app.weekly_capacity,
                            incident,
                            id,
                            &app.guard.policy,
                            now(),
                        )
                    })
                    .await
                    .map_err(|_| Failure::Unknown)?;
                if let Some(ticket) = ticket {
                    let app = state.clone();
                    state.jobs.spawn(async move {
                        let _permit = permit;
                        investigate(app, route, member, ticket).await;
                    });
                }
                return Err(Failure::Unknown);
            }
            Admission::Monitor(order) | Admission::Recover(order) => {
                let recovering = matches!(admission, Admission::Recover(_));
                if !recovering {
                    watch.checking = Some(order);
                    watch.exposed = watch
                        .active
                        .iter()
                        .filter_map(Weak::upgrade)
                        .filter_map(|m| Some((m.demand.session()?, m)))
                        .collect();
                    if let Some(id) = member.demand.session() {
                        watch.exposed.insert(id, member.clone());
                    }
                }
                state.jobs.spawn(monitor(
                    state.clone(),
                    flight.clone(),
                    route,
                    member.clone(),
                    order,
                ));
                if recovering {
                    return Err(Failure::Unknown);
                }
            }
        }
    }
    if member.demand.session().is_some() {
        watch.active.push(Arc::downgrade(&member));
    }
    drop(watch);
    Ok(flight)
}

async fn check(
    state: &AppState,
    route: &Route,
    member: &Member,
    session: bool,
    check_id: i64,
) -> Score {
    let run = async {
        let account = state
            .upstream
            .as_ref()?
            .select_pinned(&route.model, route.resource)
            .await
            .ok()?;
        if account.info.generation != route.generation {
            return None;
        }
        round(state, member, &account, route, session, check_id).await
    };
    tokio::select! {
        _=wait_for_stop(state.stopped.clone())=>Verdict::Unknown.into(),
        v=tokio::time::timeout(Duration::from_secs((observations::LEASE-10) as u64),run)=>v.ok().flatten().unwrap_or_else(||Verdict::Unknown.into()),
    }
}

async fn monitor(
    state: Arc<AppState>,
    flight: Flight,
    route: Route,
    member: Arc<Member>,
    order: i64,
) {
    let verdict = check(&state, &route, &member, false, order).await;
    let mut watch = flight.lock().await;
    let members = if watch.checking == Some(order) {
        watch.checking = None;
        std::mem::take(&mut watch.exposed)
    } else {
        HashMap::new()
    };
    let ids = members.keys().copied().collect::<Vec<_>>();
    let app = state.clone();
    let key = route.clone();
    let incident = state
        .db
        .call(move |conn| {
            observations::finish(conn, &key, order, verdict, &ids, &app.guard.policy, now())
        })
        .await;
    drop(watch);
    match incident {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) => {
            tracing::warn!(event = "model_guard_observation_failed");
            return;
        }
    }
    // Bound incident fan-out and claim each investigation just before dispatch.
    futures_util::stream::iter(members)
        .for_each_concurrent(2, |(id, member)| {
            let state = state.clone();
            let route = route.clone();
            async move {
                if *state.stopped.borrow() {
                    return;
                }
                let app = state.clone();
                if let Ok(Some(ticket)) = state
                    .db
                    .call(move |conn| {
                        observations::claim(
                            conn,
                            &app.weekly_capacity,
                            order,
                            id,
                            &app.guard.policy,
                            now(),
                        )
                    })
                    .await
                {
                    investigate(state, route, member, ticket).await;
                }
            }
        })
        .await;
}

async fn investigate(state: Arc<AppState>, route: Route, member: Arc<Member>, ticket: i64) {
    let verdict = check(&state, &route, &member, true, ticket).await;
    let app = state.clone();
    let Some(id) = member.demand.session() else {
        return;
    };
    if state
        .db
        .call(move |conn| {
            if observations::resolve(conn, ticket, id, verdict, &app.guard.policy, now())? {
                app.guard.signal(id).cancel();
            }
            Ok(())
        })
        .await
        .is_err()
    {
        tracing::warn!(event = "model_guard_investigation_failed");
    }
}
