//! All inference in this module targets a literal-loopback synthetic provider.
use super::*;
use crate::{
    affinity, catalog,
    upstream::{Config, SelectError, Upstream},
};
use std::time::Duration;

async fn fixture() -> (
    tempfile::TempDir,
    crate::store::Database,
    Mock,
    Arc<Upstream>,
) {
    let (dir, db, vault) = database().await;
    let mock = Mock::open().await;
    mock.state.lock().unwrap().response_models = vec![
        "gpt-6.1-sol".into(),
        "gpt-6-astra".into(),
        "unknown-do-not-route".into(),
    ];
    client::refresh(
        &db,
        vault,
        &client::Client::new(&mock.base, true).unwrap(),
        1,
        true,
    )
    .await
    .unwrap();
    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        let mut native = routes::models(conn, -1, now)?
            .into_iter()
            .find(|m| m.id == "gpt-6.1-sol")
            .unwrap();
        native.source = "codex".into();
        native.metadata.as_mut().unwrap()["context_window"] = json!(500000);
        conn.execute(
            "INSERT INTO oauth_models(account_id,model,display_name,metadata) VALUES(1,?1,?2,?3)",
            params![
                native.id,
                native.display_name,
                native.metadata.unwrap().to_string()
            ],
        )?;
        conn.execute(
            "UPDATE oauth_accounts SET catalog_updated_at=?1 WHERE id=1",
            [now],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let config = Config::new(mock.base.clone(), mock.base.clone(), true)
        .unwrap()
        .mock_platform(&mock.base)
        .unwrap();
    let upstream = Arc::new(Upstream::new(db.clone(), [7; 32], config).unwrap());
    (dir, db, mock, upstream)
}

#[tokio::test]
async fn additive_route_reupgrade_retains_identity_health_secrets_and_never_uses_allowance_as_admission(
) {
    let (_dir, db, _mock, upstream) = fixture().await;
    db.call(|conn| {
        conn.execute("INSERT INTO account_subscriptions(account_id,plan_usd,api_budget_cents) VALUES(1,200,0)",[])?;
        let now=chrono::Utc::now().timestamp();
        routes::quota(conn,-1,1,10,now+100)?;
        conn.execute_batch(crate::store::DROP_GUARD_COLUMNS)?;
        conn.pragma_update(None,"user_version",18)?;
        crate::store::init(conn)?;
        assert_eq!(conn.query_row("PRAGMA user_version",[],|r|r.get::<_,usize>(0))?,crate::store::SCHEMA_VERSION);
        assert_eq!(routes::parent(conn,-1)?,1);
        assert_eq!(routes::paused(conn,-1,1,now)?.0,Some(now+100));
        verify_credentials(conn,&Vault::new([7;32]))?;
        conn.execute("DELETE FROM platform_route_health",[])?;
        Ok(())
    }).await.unwrap();
    assert!(
        upstream.select("gpt-6-astra").await.unwrap().info.id < 0,
        "zero display allowance is not an API spending cap"
    );
    exhausted(&db).await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    assert!(upstream.select("gpt-6.1-sol").await.unwrap().info.id < 0);
}

#[tokio::test]
async fn every_eligible_native_subscription_must_be_exhausted_and_owned_platform_catalogs_refresh_without_inference(
) {
    let (_dir, db, mock, upstream) = fixture().await;
    db.call(|conn| {
        let vault=Vault::new([7;32]);
        crate::oauth::save(conn,&vault,"second-synthetic-account",&crate::oauth::Credentials {access_token:"synthetic-access".into(),refresh_token:"synthetic-refresh".into()},9999999999)?;
        conn.execute("INSERT INTO oauth_models(account_id,model,display_name,metadata) SELECT 2,model,display_name,metadata FROM oauth_models WHERE account_id=1",[])?;
        conn.execute("UPDATE oauth_accounts SET catalog_updated_at=?1 WHERE id=2",[chrono::Utc::now().timestamp()])?;
        apply_legacy_fallback(conn,true)
    }).await.unwrap();
    exhausted(&db).await;
    assert_eq!(
        upstream.select("gpt-6.1-sol").await.unwrap().info.id,
        2,
        "unknown remaining capacity is not exhausted"
    );
    db.call(|conn| {
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) SELECT 2,kind,used_percent,window_minutes,reset_at,observed_at,request_order FROM oauth_quota_windows WHERE account_id=1",[])?;
        conn.execute("UPDATE platform_routes SET observed_at=observed_at-901",[])?;
        Ok(())
    }).await.unwrap();
    assert!(
        upstream.select_pinned("gpt-6-astra", -1).await.is_ok(),
        "project-owned continuations refresh stale availability without changing identity"
    );
    let api = upstream.select("gpt-6.1-sol").await.unwrap();
    assert!(api.info.id < 0);
    db.call(|conn| apply_legacy_fallback(conn, false))
        .await
        .unwrap();
    assert!(
        upstream.validate(&api, "gpt-6.1-sol").await.is_err(),
        "disabling Codex API spending also applies to owned routes"
    );
    assert!(upstream.select_pinned("gpt-6-astra", -1).await.is_ok());
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 0);
}

#[tokio::test]
async fn passive_diagnostics_include_platform_readiness_and_catalog_when_native_accounts_are_paused(
) {
    let (_dir, db, mock, _upstream) = fixture().await;
    db.call(|conn| {
        let now=chrono::Utc::now().timestamp();
        conn.execute("UPDATE oauth_accounts SET cooldown_until=?1,cooldown_source='local_backoff' WHERE id=1",[now+60])?;
        let limits=||crate::doctor::LimitsReport {generations:crate::server::LimitSnapshot {global_limit:64,per_user_limit:8,active_for_user:0},websockets:crate::server::LimitSnapshot {global_limit:64,per_user_limit:8,active_for_user:0}};
        let report=crate::doctor::snapshot(conn,&Default::default(),true,limits(),now)?;
        assert_eq!(report.configuration_status,"configured");
        assert_eq!(report.catalog.models,2);
        assert_eq!(report.pool.as_ref().unwrap().configured_accounts,0,"OAuth pool metrics remain native, not fabricated API subscriptions");
        let report=serde_json::to_value(report)?;
        assert_eq!(report["quota_accounts"][0]["platform"]["inference_enabled"],true);
        assert!(!report.to_string().contains("sk-"));
        conn.execute("UPDATE platform_working_keys SET state='inactive'",[])?;
        let unavailable=crate::doctor::snapshot(conn,&Default::default(),true,limits(),now)?;
        assert_eq!(unavailable.configuration_status,"needs_attention");
        assert_eq!(unavailable.catalog.models,1);
        Ok(())
    }).await.unwrap();
    assert!(mock.state.lock().unwrap().inferences.is_empty());
}

async fn exhausted(db: &crate::store::Database) {
    db.call(|conn| {
        let now=chrono::Utc::now().timestamp();
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',100,10080,?1,?2,1)",params![now+86400,now])?;
        Ok(())
    }).await.unwrap();
}

async fn observe_chatgpt_credits(db: &crate::store::Database, id: i64, balance: f64) {
    db.call(move |conn| {
        let now = chrono::Utc::now().timestamp();
        let order = crate::health::next(conn)?;
        let event = json!({
            "type":"codex.rate_limits",
            "rate_limits":{"secondary":{"used_percent":100,"window_minutes":10080,"reset_at":now+86400}},
            "credits":{"has_credits":balance>0.0,"unlimited":false,"balance":balance.to_string()}
        });
        crate::quota::save(conn,id,0,order,crate::quota::event(&event,now),now)
    }).await.unwrap();
}

#[tokio::test]
async fn chatgpt_credits_follow_the_last_included_window_and_precede_shared_platform() {
    let (_dir, db, mock, upstream) = fixture().await;
    let model = "gpt-6.1-sol";
    db.call(|conn| {
        crate::oauth::save(conn,&Vault::new([7;32]),"second-synthetic-account",&crate::oauth::Credentials {access_token:"synthetic-access".into(),refresh_token:"synthetic-refresh".into()},9999999999)?;
        conn.execute("INSERT INTO oauth_models(account_id,model,display_name,metadata) SELECT 2,model,display_name,metadata FROM oauth_models WHERE account_id=1",[])?;
        let now = chrono::Utc::now().timestamp();
        conn.execute("UPDATE oauth_accounts SET catalog_updated_at=?1 WHERE id=2",[now])?;
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(2,'secondary',99,10080,?1,?2,1)",params![now+86400,now])?;
        Resources::Both.set(conn)
    }).await.unwrap();
    observe_chatgpt_credits(&db, 1, 25.5).await;
    assert_eq!(upstream.select(model).await.unwrap().info.id, 2);
    assert_eq!(
        upstream
            .select_continuation(model, None, Some(1))
            .await
            .unwrap()
            .info
            .id,
        2
    );
    observe_chatgpt_credits(&db, 2, 0.).await;
    assert_eq!(upstream.select(model).await.unwrap().info.id, 1);
    assert_eq!(
        upstream
            .select_continuation(model, None, Some(2))
            .await
            .unwrap()
            .info
            .id,
        1
    );
    assert_eq!(upstream.select_replay(model, 1).await.unwrap().info.id, 1);
    assert!(upstream.linked_platform(model, 1).await.is_err());
    assert_eq!(upstream.select("gpt-6-astra").await.unwrap().info.id, -1);
    observe_chatgpt_credits(&db, 2, 3.).await;
    assert_eq!(
        upstream
            .select_continuation(model, None, Some(2))
            .await
            .unwrap()
            .info
            .id,
        2
    );
    observe_chatgpt_credits(&db, 2, 0.).await;
    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_chatgpt_credits SET observed_at=observed_at-60 WHERE account_id=1",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(upstream.select(model).await.unwrap().info.id, -1);
    observe_chatgpt_credits(&db, 1, 0.).await;
    assert_eq!(upstream.select(model).await.unwrap().info.id, -1);
    assert!(mock.state.lock().unwrap().inferences.is_empty());
}

#[tokio::test]
async fn chatgpt_credits_live_recovery_and_exhaustion_preserve_the_websocket() {
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    mock.state.lock().unwrap().native_success = true;
    exhausted(&db).await;
    let api = Api::open(&dir, &db, upstream).await;
    let mut socket = response_socket(&api, &[]).await;
    let mut frame = json!({"type":"response.create","model":"gpt-6.1-sol","input":[{"role":"user","content":"start"}]});
    send_response_frame(&mut socket, &frame).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_1"
    );
    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_quota_windows SET observed_at=observed_at-61",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    mock.state.lock().unwrap().codex_usage = Some(json!({
        "rate_limit":{"allowed":true,"primary_window":null,
            "secondary_window":{"used_percent":100,"limit_window_seconds":604800,"reset_at":chrono::Utc::now().timestamp()+86400}},
        "credits":{"has_credits":true,"unlimited":false,"balance":"8.5"}
    }));
    for (prev, next) in [
        ("resp_platform_1", "resp_native_1"),
        ("resp_native_1", "resp_native_2"),
        ("resp_native_2", "resp_platform_2"),
    ] {
        if prev == "resp_native_2" {
            observe_chatgpt_credits(&db, 1, 0.).await;
        }
        frame["previous_response_id"] = json!(prev);
        frame["input"][0]["content"] = json!("continue");
        send_response_frame(&mut socket, &frame).await;
        let reply = response_terminal(&mut socket).await;
        assert_eq!(reply["response"]["id"], next, "{reply}");
    }
    let state = mock.state.lock().unwrap();
    assert_eq!(state.usage_reads, 1);
    assert_eq!(state.native_inputs.len(), 2);
    assert_eq!(state.inferences.len(), 2);
}

#[tokio::test]
async fn chatgpt_credits_cannot_override_a_confirmed_codex_quota_refusal() {
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    observe_chatgpt_credits(&db, 1, 20.).await;
    let api = Api::open(&dir, &db, upstream).await;
    let body = json!({"model":"gpt-6.1-sol","input":"synthetic quota refusal"});
    for _ in 0..2 {
        let response = api.post("responses", &body).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-exetrouter-resource"], "platform");
    }
    let state = mock.state.lock().unwrap();
    assert_eq!(state.native_inferences, 1);
    assert_eq!(state.inferences.len(), 2);
}

#[tokio::test]
async fn platform_catalog_is_observed_source_ordered_and_fallback_is_only_for_all_codex_quota() {
    let (_dir, db, mock, upstream) = fixture().await;
    let models = upstream.models().await.unwrap();
    assert_eq!(
        models
            .iter()
            .map(|m| (m.id.as_str(), m.source.as_str()))
            .collect::<Vec<_>>(),
        vec![("gpt-6.1-sol", "codex"), ("gpt-6-astra", "platform")]
    );
    assert_eq!(
        models[0].metadata.as_ref().unwrap()["context_window"],
        500000
    );
    assert_eq!(
        models[1].metadata.as_ref().unwrap()["context_window"],
        1050000
    );
    assert!(models[1].capabilities.contains(&"tools".into()));
    assert!(serde_json::to_value(&models[0])
        .unwrap()
        .get("platform_fallback")
        .is_none());
    catalog::codex(&models).unwrap();
    catalog::opencode_v1(&models).unwrap();
    catalog::opencode_v2(&models).unwrap();
    assert!(upstream.select("gpt-6-astra").await.unwrap().info.id < 0);
    assert_eq!(upstream.select("gpt-6.1-sol").await.unwrap().info.id, 1);
    exhausted(&db).await;
    assert_eq!(
        upstream.select("gpt-6.1-sol").await.unwrap().info.id,
        1,
        "default policy preserves credit-backed Codex"
    );
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let models = upstream.models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].source, "codex");
    assert_eq!(
        models[0].metadata.as_ref().unwrap()["context_window"],
        500000
    );
    assert_eq!(
        serde_json::to_value(&models[0]).unwrap()["platform_fallback"],
        true
    );
    assert!(!models[1].platform_fallback);
    assert!(upstream.select("gpt-6.1-sol").await.unwrap().info.id < 0);
    db.call(|conn| {
        crate::health::failure(
            conn,
            (1, 0),
            crate::health::Scope::Responses,
            10,
            "transport",
            None,
            chrono::Utc::now().timestamp(),
        )
    })
    .await
    .unwrap();
    assert!(
        matches!(
            upstream.select("gpt-6.1-sol").await,
            Err(SelectError::Backoff(_))
        ),
        "API must not bypass native operational failure"
    );
    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_accounts SET state='reauth_required' WHERE id=1",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(upstream.select("gpt-6.1-sol").await.is_err());
    assert_eq!(
        mock.state.lock().unwrap().inferences.len(),
        0,
        "catalog and selection never submit inference"
    );
}

#[tokio::test]
async fn newly_supported_platform_models_are_callable_only_when_observed() {
    let (dir, db, mock, upstream) = fixture().await;
    let ids = [
        "gpt-6.3-astra",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
        "gpt-5.4",
        "gpt-5.4-pro",
        "gpt-5.4-mini",
        "gpt-5.2",
        "gpt-5.2-pro",
        "chat-latest",
    ];
    assert!(!upstream
        .models()
        .await
        .unwrap()
        .iter()
        .any(|m| ids.contains(&m.id.as_str())));
    mock.state
        .lock()
        .unwrap()
        .response_models
        .extend(ids.map(str::to_owned));
    inventory::read(
        &db,
        Vault::new([7; 32]),
        &client::Client::new(&mock.base, true).unwrap(),
        1,
    )
    .await
    .unwrap();
    let api = Api::open(&dir, &db, upstream.clone()).await;
    let models = upstream.models().await.unwrap();
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 0);
    assert!(!models.iter().any(|m| m.id == "unknown-do-not-route"));
    for id in ids {
        assert!(models.iter().any(|m| m.id == id && m.source == "platform"));
        let response = api
            .post(
                "responses",
                &json!({"model":id,"input":"synthetic Platform fixture"}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{id}");
    }
    assert_eq!(mock.state.lock().unwrap().inferences.len(), ids.len());
}

#[tokio::test]
async fn platform_persistent_preserves_deadlines_and_clock_items_across_responses() {
    let (dir, db, mock, upstream) = fixture().await;
    mock.state
        .lock()
        .unwrap()
        .response_models
        .push(catalog::PERSISTENT_MODEL.into());
    inventory::read(
        &db,
        Vault::new([7; 32]),
        &client::Client::new(&mock.base, true).unwrap(),
        1,
    )
    .await
    .unwrap();
    db.call(|conn| Resources::Platform.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let model = catalog::PERSISTENT_MODEL;
    let catalog = api.get("models/opencode-v2").await;
    let variants = catalog["providers"]["exetrouter"]["models"][model]["variants"]
        .as_array()
        .unwrap();
    assert!(variants.iter().any(|variant| variant["id"] == "persistent"));

    let mut body = json!({
        "model": model, "input": "Synthetic long-running task", "store": false,
        "tools": [{"type":"clock"}],
        "reasoning": {"experimental":{"persistent":{"deadline":"24h"}}}
    });
    for rejected in [
        json!({"model":model,"input":"Synthetic subscription turn","reasoning":{"effort":"disabled"}}),
        json!({"model":model,"input":[{"type":"configuration_update","reasoning":{"effort":"disabled"}},{"role":"user","content":"Synthetic continuation"}],"reasoning":body["reasoning"]}),
        json!({"model":model,"input":"Synthetic detached job","background":true,"reasoning":body["reasoning"]}),
    ] {
        assert!(!transfer_safe(&rejected));
        assert!(!replay_safe(&rejected));
        let response = api.post("responses", &rejected).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["type"],
            "unsupported_parameter"
        );
    }

    let mut socket = response_socket(&api, &[]).await;
    body["type"] = json!("response.create");
    body["input"] = json!([{"role":"user","content":"Synthetic long-running task"}]);
    send_response_frame(&mut socket, &body).await;
    let completed = response_terminal(&mut socket).await;
    assert_eq!(completed["type"], "response.completed");
    let timing = completed["response"]["output"].as_array().unwrap()[..4].to_vec();
    assert_eq!(
        timing
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "reasoning_deadline",
            "current_time_reminder",
            "clock_call",
            "clock_call_output"
        ]
    );
    body["input"] = json!([{"role":"user","content":"Synthetic continuation"}]);
    body["previous_response_id"] = completed["response"]["id"].clone();
    send_response_frame(&mut socket, &body).await;
    assert_eq!(
        response_terminal(&mut socket).await["type"],
        "response.completed"
    );
    socket.close(None).await.unwrap();
    let seen = mock.state.lock().unwrap();
    assert_eq!(seen.native_inferences, 0);
    assert_eq!(seen.inferences.len(), 2);
    assert_eq!(
        seen.inferences[1]["input"].as_array().unwrap()[1..5],
        timing
    );
    assert_eq!(seen.inferences[1]["reasoning"], body["reasoning"]);
    assert_eq!(seen.inferences[1]["tools"], body["tools"]);
    assert_eq!(seen.inferences[1]["store"], false);
    assert!(seen.inferences[1].get("previous_response_id").is_none());
}

#[tokio::test]
async fn runtime_contracts_require_key_visibility_and_bind_the_endpoint_even_after_withdrawal() {
    use crate::discovery::{Contract, Registry};
    let (dir, db, mock, upstream) = fixture().await;
    let api = Api::open(&dir, &db, upstream.clone()).await;
    let inventory = client::Client::new(&mock.base, true).unwrap();
    // These are not names in the release bundle. Neither a known price nor
    // an unrecognized working-key ID constitutes an endpoint contract.
    mock.state.lock().unwrap().response_models = ["future-text", "vector-next", "gpt-5.5"]
        .map(str::to_owned)
        .into();
    db.call(|conn| {
        let mut registry = Registry::read(conn)?;
        registry.models.remove("gpt-5.5");
        registry.install(conn, true)
    })
    .await
    .unwrap();
    inventory::read(&db, Vault::new([7; 32]), &inventory, 1)
        .await
        .unwrap();
    assert_eq!(upstream.models().await.unwrap().len(), 1);
    db.call(|conn| {
        let mut registry = Registry::read(conn)?;
        let text = Contract::Responses {
            context: 100000,
            input: 90000,
            output: 10000,
            image: true,
            efforts: vec![],
            default_effort: None,
            verbosity: false,
        };
        registry.models.insert("future-text".into(), text.clone());
        registry.models.insert("docs-only".into(), text);
        registry
            .models
            .insert("vector-next".into(), Contract::Embeddings);
        registry.install(conn, true)?;
        conn.execute("UPDATE platform_routes SET observed_at=0", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let list = api.get("models").await;
    let models = list["data"].as_array().unwrap();
    assert_eq!(models.len(), 3);
    assert!(models
        .iter()
        .any(|m| m["id"] == "vector-next" && m["capabilities"] == json!(["embeddings"])));
    let codex = api.get("models/codex").await;
    let rows = codex["models"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .any(|m| m["slug"] == "future-text" && m["context_window"] == 100000));
    for (route, key) in [
        ("models/opencode-v1", "provider"),
        ("models/opencode-v2", "providers"),
    ] {
        let export = api.get(route).await;
        let models = &export[key]["exetrouter"]["models"];
        assert_eq!(models["future-text"]["limit"]["input"], 90000);
        assert!(models.get("vector-next").is_none());
    }
    for (path, model) in [
        ("embeddings", "future-text"),
        ("responses", "vector-next"),
        ("responses", "gpt-5.5"),
        ("responses", "docs-only"),
    ] {
        assert_eq!(
            api.post(path, &json!({"model":model,"input":"fixture"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    assert!(mock.state.lock().unwrap().inferences.is_empty());
    for (path, model) in [("responses", "future-text"), ("embeddings", "vector-next")] {
        assert_eq!(
            api.post(path, &json!({"model":model,"input":"fixture"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    db.call(|conn| {
        assert!(snapshot(conn, 1)?.unwrap().inference_enabled);
        let mut registry = Registry::read(conn)?;
        registry.models.remove("future-text");
        registry.models.remove("vector-next");
        registry.install(conn, true)?;
        assert!(!snapshot(conn, 1)?.unwrap().inference_enabled);
        assert!(!routes::supports(
            conn,
            -1,
            "future-text",
            false,
            chrono::Utc::now().timestamp()
        )?);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(upstream.models().await.unwrap().len(), 1);
    assert!(upstream.select("future-text").await.is_err());
    assert!(upstream.select_embedding("vector-next").await.is_err());
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 2);
}

#[tokio::test]
async fn reviewed_platform_routes_publish_and_serve_without_client_metadata() {
    let (dir, db, mock, upstream) = fixture().await;
    let model = "gpt-5.4";
    let shared = "gpt-6.1-sol";
    let unreviewed = "gpt-5.4-unreviewed";
    assert!(upstream.select(model).await.is_err());
    mock.state.lock().unwrap().response_models =
        [model, shared, unreviewed].map(str::to_owned).into();
    let key = db
        .call(|conn| {
            keys::working_secret(
                conn,
                &Vault::new([7; 32]),
                1,
                chrono::Utc::now().timestamp(),
            )
        })
        .await
        .unwrap();
    let ids = client::Client::new(&mock.base, true)
        .unwrap()
        .models(&key.secret)
        .await
        .unwrap()
        .into_iter()
        .map(|model| model.id)
        .collect::<Vec<_>>();
    assert!(ids.iter().any(|id| id == unreviewed));
    db.call(move |conn| {
        Resources::Both.set(conn)?;
        assert!(routes::publish_with_metadata(
            conn,
            1,
            &key.identity,
            &ids,
            chrono::Utc::now().timestamp(),
            // Supply no client descriptors, without changing production metadata.
            |_, _| None,
        )?);
        Ok(())
    })
    .await
    .unwrap();

    assert!(upstream.select(unreviewed).await.is_err());
    assert_eq!(upstream.select(shared).await.unwrap().info.id, 1);
    let api = Api::open(&dir, &db, upstream).await;
    let ordinary = api.get("models").await;
    let entries = ordinary["data"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["id"], shared);
    assert_eq!(entries[0]["source"], "codex");
    assert_eq!(entries[0]["platform_fallback"], true);
    assert_eq!(entries[0]["exetrouter"]["context_window"], 500000);
    assert_eq!(entries[1]["id"], model);
    assert_eq!(entries[1]["source"], "platform");
    assert_eq!(entries[1]["capabilities"], json!([]));
    assert!(entries[1].get("exetrouter").is_none());

    let codex = api.get("models/codex").await;
    let entries = codex["models"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["slug"], shared);
    for (route, provider) in [
        ("models/opencode-v1", "provider"),
        ("models/opencode-v2", "providers"),
    ] {
        let open = api.get(route).await;
        let entries = open[provider]["exetrouter"]["models"].as_object().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[shared]["limit"]["context"], 500000);
    }

    let response = api
        .post(
            "responses",
            &json!({"model":model,"input":"synthetic request"}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let state = mock.state.lock().unwrap();
    assert_eq!(state.native_inferences, 0);
    assert_eq!(state.inferences.len(), 1);
    assert_eq!(state.inferences[0]["model"], model);
}

#[tokio::test]
async fn project_identity_survives_key_rotation_and_rejects_old_credentials_or_cross_backend_receipts(
) {
    let (_dir, db, _mock, upstream) = fixture().await;
    let a = upstream.account(-1).await.unwrap();
    let key = [7; 32];
    let value = affinity::issue("same-opaque", affinity::Kind::Content, &key, 1, -1).unwrap();
    let input = json!([{"type":"reasoning","summary":[],"encrypted_content":value}]);
    let refs = affinity::references(&input, &key, 1).unwrap();
    db.call(move |conn| {
        assert!(matches!(
            affinity::lookup_references(conn, 1, &refs)?,
            affinity::Lookup::Account(-1)
        ));
        assert!(!affinity::can_transfer(&refs, 1));
        assert!(!affinity::can_transfer(&refs, -2));
        let platform_digest = affinity::digests(
            &json!([{"type":"reasoning","encrypted_content":"same-opaque"}]),
            &key,
            1,
        )?;
        let receipt = affinity::transfer_item(&key, 1, 1, &platform_digest)?;
        let mut mixed = input.as_array().unwrap().clone();
        mixed.push(receipt);
        assert!(affinity::references(&json!(mixed), &key, 1).is_err());
        Ok(())
    })
    .await
    .unwrap();
    let vault = Vault::new(key);
    let until = db
        .call(move |conn| {
            let until = chrono::Utc::now().timestamp() + 90;
            routes::quota(conn, -1, 1, 5, until)?;
            conn.execute(
            "UPDATE account_platform_credentials SET generation=generation+1 WHERE account_id=1",
            [],
        )?;
            conn.execute(
                "UPDATE platform_working_keys SET generation=generation+1 WHERE account_id=1",
                [],
            )?;
            let working = keys::working_secret(conn, &vault, 1, chrono::Utc::now().timestamp())?;
            routes::publish(
                conn,
                1,
                &working.identity,
                &["gpt-6-astra".into()],
                chrono::Utc::now().timestamp(),
            )?;
            Ok(until)
        })
        .await
        .unwrap();
    let rotated = upstream.account(-1).await.unwrap();
    assert_eq!(rotated.info.id, a.info.id);
    assert!(rotated.info.generation > a.info.generation);
    assert_eq!(
        rotated.info.cooldown_until,
        Some(until),
        "working-key refresh cannot erase a project quota rejection"
    );
    assert!(matches!(
        upstream.select_pinned("gpt-6-astra", -1).await,
        Err(SelectError::Cooldown(_))
    ));
    db.call(|conn| {
        conn.execute("UPDATE platform_route_health SET quota_until=0", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(upstream.check_cooldown(&a).await.is_err());
    assert!(upstream.select_pinned("gpt-6-astra", -1).await.is_ok());
    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        routes::quota(conn, -1, 2, 9, now + 90)?;
        routes::health(
            conn,
            -1,
            2,
            10,
            Some(crate::health::Rejection::Temporary),
            None,
            now,
        )?;
        routes::health(conn, -1, 2, 8, None, None, now)?;
        assert_eq!(
            routes::paused(conn, -1, 2, now)?,
            (Some(now + 90), Some(now + 5))
        );
        routes::health(conn, -1, 2, 11, None, None, now)?;
        assert_eq!(routes::paused(conn, -1, 2, now)?, (Some(now + 90), None));
        routes::quota(conn, -1, 1, 99, now + 999)?;
        assert_eq!(routes::paused(conn, -1, 2, now)?.0, Some(now + 90));
        assert!(crate::quota::summary(conn, 1, now)?
            .cooldown_until
            .is_none());
        assert!(crate::health::paused(conn, 1, now)?.is_none());
        Ok(())
    })
    .await
    .unwrap();
}

struct Api {
    base: String,
    token: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<crate::Result<()>>,
}
impl Drop for Api {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}
impl Api {
    async fn open(
        dir: &tempfile::TempDir,
        db: &crate::store::Database,
        upstream: Arc<Upstream>,
    ) -> Self {
        let token = db
            .call(|conn| {
                let user = crate::create_user(conn, "synthetic-platform-user")?;
                Ok(crate::create_token(conn, &[7; 32], user, "fixture", 90)?.secret)
            })
            .await
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let listen = listener.local_addr().unwrap();
        drop(listener);
        let config = crate::server::ServeConfig {
            account_maintenance: false,
            gateway_uid: unsafe { libc::geteuid() },
            listen,
            socket: dir.path().join("control.sock"),
            upstream: Some(upstream),
            weekly_capacity: Default::default(),
            generations_per_user: 8,
            websockets_per_user: 8,
            websockets_global: crate::server::DEFAULT_WEBSOCKETS_GLOBAL,
            fast_mode: false,
            model_guard: Default::default(),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let db = db.clone();
        let task = tokio::spawn(crate::server::serve(db, vec![7; 32], config, async {
            let _ = stopped.await;
        }));
        let base = format!("http://{listen}");
        let http = reqwest::Client::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if http.get(format!("{base}/healthz")).send().await.is_ok() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        Self {
            base,
            token,
            stop: Some(stop),
            task,
        }
    }
    async fn get(&self, path: &str) -> Value {
        reqwest::Client::new()
            .get(format!("{}/v1/{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    fn post(&self, path: &str, body: &Value) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{}/v1/{path}", self.base))
            .bearer_auth(&self.token)
            .header("x-exetrouter-observe-account", "true")
            .json(body)
    }
}

#[tokio::test]
async fn live_resource_selection_filters_catalog_and_never_submits_to_the_excluded_backend() {
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let (dir, db, mock, upstream) = fixture().await;
    mock.state
        .lock()
        .unwrap()
        .response_models
        .push("text-embedding-3-small".into());
    inventory::read(
        &db,
        Vault::new([7; 32]),
        &client::Client::new(&mock.base, true).unwrap(),
        1,
    )
    .await
    .unwrap();
    db.call(|conn| {
        conn.execute("INSERT INTO oauth_models(account_id,model,display_name) VALUES(1,'gpt-codex-synthetic','Codex fixture')", [])?;
        Resources::Platform.set(conn)
    }).await.unwrap();
    let api = Api::open(&dir, &db, upstream.clone()).await;
    let models = upstream.models().await.unwrap();
    assert!(models.iter().all(|m| m.source == "platform"));
    assert_eq!(models.len(), 3);
    assert!(models.iter().any(|m| m.id == "gpt-6.1-sol"));
    assert!(upstream.select("gpt-codex-synthetic").await.is_err());
    assert!(upstream
        .select_native(
            crate::upstream::native::Feature::Images,
            "gpt-image-2",
            None,
            None
        )
        .await
        .is_err());
    let body = json!({"model":"gpt-6.1-sol","input":"synthetic resource switch"});
    let response = api.post("responses", &body).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let output: Value = response.json().await.unwrap();
    let codex_proof =
        affinity::issue("synthetic-context", affinity::Kind::Content, &[7; 32], 1, 1).unwrap();
    let opaque = json!({"model":"gpt-6.1-sol","input":[{"type":"reasoning","summary":[],"encrypted_content":codex_proof}]});
    assert!(!api
        .post("responses", &opaque)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());

    let url = api.base.replace("http://", "ws://") + "/v1/responses";
    let mut request = url.as_str().into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", api.token).parse().unwrap(),
    );
    let (mut ws, _) = codex_websocket::connect_async(request).await.unwrap();
    let frame = json!({"type":"response.create","model":"gpt-6.1-sol","input":[{"role":"user","content":"synthetic WS"}]});
    ws.send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
    async fn terminal(
        ws: &mut codex_websocket::WebSocketStream<
            codex_websocket::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    ) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let frame = ws.next().await.unwrap().unwrap();
                if frame.is_text() {
                    let value: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                    if value["type"] == "response.completed" || value["type"] == "error" {
                        return value;
                    }
                }
            }
        })
        .await
        .unwrap()
    }
    assert_eq!(terminal(&mut ws).await["type"], "response.completed");
    db.call(|conn| Resources::Codex.set(conn)).await.unwrap();
    let models = upstream.models().await.unwrap();
    assert_eq!(models.len(), 2);
    assert!(models.iter().all(|m| m.source == "codex"));
    let pinned = json!({"model":"gpt-6.1-sol","input":[output["output"][0]]});
    assert!(!api
        .post("responses", &pinned)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    assert_eq!(
        api.post(
            "embeddings",
            &json!({"model":"text-embedding-3-small","input":"synthetic"})
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    let mut delta = frame;
    delta["previous_response_id"] = json!("resp_platform_2");
    ws.send(Message::Text(delta.to_string().into()))
        .await
        .unwrap();
    assert_eq!(terminal(&mut ws).await["type"], "error");

    // A fresh shared-model request goes to Codex and its refusal cannot use Platform.
    assert_eq!(
        api.post("responses", &body).send().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let observed = mock.state.lock().unwrap();
    assert_eq!(observed.native_inferences, 1);
    assert_eq!(observed.inferences.len(), 2);
}

#[tokio::test]
async fn embeddings_are_discovered_and_charged_only_to_the_observed_project() {
    let (dir, db, mock, upstream) = fixture().await;
    mock.state.lock().unwrap().response_models.extend([
        "text-embedding-3-small".into(),
        "text-embedding-3-large".into(),
    ]);
    inventory::read(
        &db,
        Vault::new([7; 32]),
        &client::Client::new(&mock.base, true).unwrap(),
        1,
    )
    .await
    .unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let models = api.get("models").await;
    let entries: Vec<_> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["capabilities"] == json!(["embeddings"]))
        .collect();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|m| m["source"] == "platform"));
    let body = json!({"model":"text-embedding-3-small","input":[[1,2,3]],"encoding_format":"base64","dimensions":1});
    let result = api.post("embeddings", &body).send().await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert!(result.headers().contains_key("x-exetrouter-account"));
    assert_eq!(result.headers()["x-exetrouter-resource"], "platform");
    assert_eq!(
        result.json::<Value>().await.unwrap()["data"][0]["embedding"],
        "AACAPw=="
    );
    for (path, model) in [
        ("responses", "text-embedding-3-small"),
        ("embeddings", "gpt-6.1-sol"),
        ("embeddings", "text-embedding-ada-002"),
    ] {
        assert_eq!(
            api.post(path, &json!({"model":model,"input":"test"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    db.call(|conn| {let row:(i64,String,i64,i64,i64)=conn.query_row("SELECT account_id,upstream_transport,input_tokens,output_tokens,usd_nanos FROM usage_events JOIN platform_request_costs ON usage_id=usage_events.id WHERE api_surface='embeddings'",[],|r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;assert_eq!(row,(1,"platform_http_json".into(),7,0,140));Ok(())}).await.unwrap();
    let observed = mock.state.lock().unwrap();
    assert_eq!(observed.inferences, vec![body]);
    assert_eq!(observed.native_inferences, 0);
}

#[tokio::test]
async fn shared_api_routes_platform_json_sse_chat_compaction_and_ws_with_parent_usage_and_context()
{
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let (dir, db, mock, upstream) = fixture().await;
    let api = Api::open(&dir, &db, upstream).await;
    let body = json!({"model":"gpt-6-astra","input":"synthetic request","max_output_tokens":32,"client_metadata":{"session_id":"synthetic-session","thread_id":"synthetic-thread"}});
    let response = api.post("responses", &body).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value: Value = response.json().await.unwrap();
    let opaque = value["output"][0]["encrypted_content"].as_str().unwrap();
    assert!(opaque.starts_with("exrctx1"));
    let input = json!([{"role":"user","content":"synthetic prior request"},value["output"][0].clone(),{"role":"user","content":"synthetic continuation"}]);
    let continued: Value = api
        .post("responses", &json!({"model":"gpt-6-astra","input":input}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(continued["status"], "completed");
    assert_eq!(
        mock.state.lock().unwrap().inferences[1]["input"][1]["encrypted_content"],
        "platform-opaque-fixture"
    );
    let sse = api
        .post(
            "responses",
            &json!({"model":"gpt-6-astra","input":"synthetic stream","stream":true}),
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sse.contains("response.completed"));
    let chat = api
        .post(
            "chat/completions",
            &json!({"model":"gpt-6-astra","messages":[{"role":"user","content":"synthetic chat"}],"max_tokens":16,"max_completion_tokens":64}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(chat.status(), StatusCode::OK);
    assert_eq!(
        chat.json::<Value>().await.unwrap()["choices"][0]["message"]["content"],
        "synthetic Platform output"
    );
    {
        let state = mock.state.lock().unwrap();
        assert_eq!(state.inferences[0]["max_output_tokens"], 32);
        assert_eq!(state.inferences[3]["max_output_tokens"], 64);
    }
    let compact = api
        .post(
            "responses/compact",
            &json!({"model":"gpt-6-astra","input":input}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(compact.status(), StatusCode::OK);
    assert_eq!(compact.headers()["x-exetrouter-resource"], "platform");
    let compact: Value = compact.json().await.unwrap();
    assert_eq!(compact["object"], "response.compaction");
    assert_eq!(
        compact["output"].as_array().unwrap().len(),
        2,
        "Platform visible prefix is not discarded"
    );
    let compact_body = mock.state.lock().unwrap().inferences[4].clone();
    assert!(compact_body.get("stream").is_none() && compact_body.get("store").is_none());
    assert!(!compact_body.to_string().contains("compaction_trigger"));
    assert!(compact["output"][1]["encrypted_content"]
        .as_str()
        .unwrap()
        .starts_with("exrctx1"));
    let url = api.base.replace("http://", "ws://") + "/v1/responses";
    let mut request = url.as_str().into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", api.token).parse().unwrap(),
    );
    let (mut socket, _) = codex_websocket::connect_async(request).await.unwrap();
    socket.send(Message::Text(json!({"type":"response.create","model":"gpt-6-astra","input":[{"role":"user","content":"synthetic WS"}],"generate":false}).to_string().into())).await.unwrap();
    let warm: Value =
        serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(warm["error"]["code"], "unsupported_parameter");
    for turn in 0..2 {
        let frame = if turn == 0 {
            json!({"type":"response.create","model":"gpt-6-astra","input":[{"role":"user","content":"synthetic WS"}]})
        } else {
            json!({"type":"response.create","model":"gpt-6-astra","previous_response_id":"resp_platform_6","input":[{"role":"user","content":"synthetic WS delta"}]})
        };
        socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if !frame.is_text() {
                continue;
            }
            let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            assert_ne!(event["type"], "error", "{event}");
            if event["type"] == "response.completed" {
                break;
            }
        }
    }
    socket.close(None).await.unwrap();
    assert_eq!(
        mock.state.lock().unwrap().inferences.len(),
        7,
        "warmup never generates"
    );
    assert!(mock.state.lock().unwrap().inferences[6]
        .get("previous_response_id")
        .is_none());
    db.call(|conn| {
        let rows:i64=conn.query_row("SELECT COUNT(*) FROM usage_events WHERE account_id=1 AND status='completed' AND upstream_transport IN ('platform_http_sse','platform_http_json')",[],|r|r.get(0))?;
        assert_eq!(rows,7);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM usage_events WHERE account_id<0",[],|r|r.get::<_,i64>(0))?,0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM oauth_quota_windows",[],|r|r.get::<_,i64>(0))?,0);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn native_handshake_quota_fallback_keeps_downstream_ws_and_recovers_platform_history() {
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let url = api.base.replace("http://", "ws://") + "/v1/responses";
    let mut request = url.as_str().into_client_request().unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", api.token).parse().unwrap(),
    );
    request
        .headers_mut()
        .insert("x-exetrouter-observe-account", "true".parse().unwrap());
    let (mut ws, _) = codex_websocket::connect_async(request).await.unwrap();
    let parent = crate::account_preferences::observation_key(&[7; 32], 1, 1);
    for turn in 0..3 {
        let mut body = json!({"type":"response.create","model":"gpt-6.1-sol","prompt_cache_key":"accepted-fallback-cache","input":[{"role":"user","content":"synthetic fallback WS context"}]});
        if turn == 0 {
            // The rejected first request must not fix the downstream cache key.
            body["prompt_cache_key"] = json!("rejected-fallback-cache");
            body["input"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"compaction_trigger"}));
        } else if turn == 2 {
            body["previous_response_id"] = json!("resp_platform_1");
        }
        ws.send(Message::Text(body.to_string().into()))
            .await
            .unwrap();
        let mut created = false;
        let mut observed = false;
        loop {
            let frame = tokio::time::timeout(Duration::from_secs(10), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if !frame.is_text() {
                continue;
            }
            let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            if turn == 0 {
                assert_eq!(event["error"]["code"], "unsupported_parameter", "{event}");
                break;
            }
            assert_ne!(event["type"], "error", "{event}");
            if event["type"] == "response.created" {
                created = true;
            }
            if event["type"] == "response.metadata" {
                assert!(created, "account metadata must follow response.created");
                assert_eq!(event["headers"]["x-exetrouter-account"], parent);
                assert_eq!(event["headers"]["x-exetrouter-resource"], "platform");
                observed = true;
            }
            if event["type"] == "response.completed" {
                assert!(observed, "missing Platform observation on turn {turn}");
                break;
            }
        }
        if turn == 0 {
            assert!(mock.state.lock().unwrap().inferences.is_empty());
            let rows = db
                .call(|conn| {
                    Ok(
                        conn.query_row("SELECT COUNT(*) FROM usage_events", [], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    )
                })
                .await
                .unwrap();
            assert_eq!(rows, 0);
        }
    }
    ws.close(None).await.unwrap();
    let state = mock.state.lock().unwrap();
    assert_eq!(
        state.native_inferences, 1,
        "only the refused native handshake"
    );
    assert_eq!(state.inferences.len(), 2);
    assert_eq!(
        state.inferences[1]["input"][1]["encrypted_content"],
        "platform-opaque-fixture"
    );
    assert!(state.inferences[1].get("previous_response_id").is_none());
}

#[tokio::test]
async fn existing_http_chat_can_switch_to_a_platform_model() {
    let (dir, db, mock, upstream) = fixture().await;
    mock.state.lock().unwrap().native_success = true;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let original = json!({"role":"user","content":"original visible text"});
    let reply = api
        .post(
            "responses",
            &json!({"model":"gpt-6.1-sol","input":[original]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let parent = reply.headers()["x-exetrouter-account"].clone();
    let reply = reply.json::<Value>().await.unwrap();
    let mut input = vec![original.clone()];
    input.extend(reply["output"].as_array().unwrap().iter().cloned());
    input.push(json!({"role":"user","content":"continue on Platform"}));
    let body = json!({"model":"gpt-6-astra","input":input});
    let migrated = api.post("responses", &body).send().await.unwrap();
    assert_eq!(migrated.status(), StatusCode::OK);
    assert_eq!(migrated.headers()["x-exetrouter-resource"], "platform");
    assert_eq!(migrated.headers()["x-exetrouter-account"], parent);

    let checkpoint =
        affinity::issue("legacy-checkpoint", affinity::Kind::Content, &[7; 32], 1, 1).unwrap();
    let chat = "a".repeat(64);
    let encrypted = json!({"model":"gpt-6-astra","input":[original,{"type":"compaction","encrypted_content":checkpoint}]});
    let blocked = api.post("responses", &encrypted).send().await.unwrap();
    assert!(!blocked.status().is_success());
    let exchanged = api
        .post(
            "responses/replay",
            &json!({"model":"gpt-6-astra","chat":chat,"checkpoint":checkpoint}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(exchanged.status(), StatusCode::NO_CONTENT);
    let rebuilt = api
        .post(
            "responses",
            &json!({"model":"gpt-6-astra","input":[original]}),
        )
        .header("x-exetrouter-replay-chat", chat)
        .header(
            "x-exetrouter-replay-ticket",
            exchanged.headers()["x-exetrouter-replay-ticket"].clone(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(rebuilt.status(), StatusCode::OK);
    assert_eq!(rebuilt.headers()["x-exetrouter-account"], parent);
    let state = mock.state.lock().unwrap();
    assert_eq!(state.native_inputs.len(), 1);
    assert_eq!(state.inferences.len(), 2);
    let replay = state.inferences[0]["input"].to_string();
    assert!(replay.contains("original visible text") && replay.contains("synthetic Codex output"));
    assert!(!replay.contains("codex-reasoning-fixture"));
}

#[tokio::test]
async fn owned_resource_switches_cannot_bypass_backoff_or_missing_credentials() {
    let (_dir, db, mock, upstream) = fixture().await;
    db.call(|conn| {
        Resources::Both.set(conn)?;
        let now = chrono::Utc::now().timestamp();
        let generation: i64 = conn.query_row(
            "SELECT generation FROM oauth_accounts WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        let order = crate::health::next(conn)?;
        crate::health::failure(
            conn,
            (1, generation),
            crate::health::Scope::Responses,
            order,
            "transport",
            Some(now + 60),
            now,
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(matches!(
        upstream.select_replay("gpt-6-astra", 1).await,
        Err(SelectError::Backoff(_))
    ));
    assert!(matches!(
        upstream
            .select_continuation("gpt-6-astra", None, Some(1))
            .await,
        Err(SelectError::Backoff(_))
    ));
    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        conn.execute("DELETE FROM oauth_health", [])?;
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,1)", params![now + 86400, now])?;
        let generation: i64 = conn.query_row("SELECT generation FROM platform_routes WHERE id=1", [], |row| row.get(0))?;
        routes::health(conn, -1, generation, 1, Some(crate::health::Rejection::Temporary), Some(now + 60), now)?;
        Ok(())
    }).await.unwrap();
    assert!(matches!(
        upstream
            .select_continuation("gpt-6.1-sol", None, Some(-1))
            .await,
        Err(SelectError::Backoff(_))
    ));
    assert!(upstream
        .replay_replacement("gpt-6.1-sol", -1)
        .await
        .is_none());
    db.call(|conn| {
        conn.execute("UPDATE platform_working_keys SET state='inactive'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(upstream
        .select_continuation("gpt-6.1-sol", None, Some(-1))
        .await
        .is_err());
    assert!(mock.state.lock().unwrap().inferences.is_empty());
}

#[tokio::test]
async fn http_platform_return_needs_positive_usage_and_reuses_fresh_evidence() {
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    mock.state.lock().unwrap().native_success = true;
    let api = Api::open(&dir, &db, upstream).await;
    let proof = affinity::issue(
        "project-reasoning",
        affinity::Kind::Content,
        &[7; 32],
        1,
        -1,
    )
    .unwrap();
    let body = json!({"model":"gpt-6.1-sol","input":[
        {"type":"reasoning","encrypted_content":proof,"summary":[]},
        {"role":"user","content":"portable transcript"}
    ]});
    for (allowed, expected) in [
        (false, StatusCode::NOT_FOUND),
        (true, StatusCode::OK),
        (true, StatusCode::OK),
    ] {
        mock.state.lock().unwrap().codex_usage = Some(json!({"rate_limit":{
            "allowed":allowed,"primary_window":null,
            "secondary_window":{"used_percent":30,"limit_window_seconds":604800,"reset_at":chrono::Utc::now().timestamp()+86400}
        }}));
        let response = api.post("responses", &body).send().await.unwrap();
        assert_eq!(response.status(), expected);
        if allowed {
            assert_eq!(response.headers()["x-exetrouter-resource"], "codex");
        }
    }
    let state = mock.state.lock().unwrap();
    assert_eq!(state.usage_reads, 2);
    assert_eq!(state.native_inputs.len(), 2);
    assert!(state.inferences.is_empty());
}

#[tokio::test]
async fn platform_model_round_trip_refreshes_stale_codex_quota_before_admission() {
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    mock.state.lock().unwrap().native_success = true;
    let api = Api::open(&dir, &db, upstream).await;
    let mut socket = response_socket(&api, &[]).await;
    let mut frame = json!({"type":"response.create","model":"gpt-6.1-sol","input":[{"role":"user","content":"start"}]});
    send_response_frame(&mut socket, &frame).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_native_1"
    );
    frame["model"] = json!("gpt-6-astra");
    frame["previous_response_id"] = json!("resp_native_1");
    frame["input"][0]["content"] = json!("switch");
    send_response_frame(&mut socket, &frame).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_1"
    );

    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        conn.execute("INSERT OR REPLACE INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,1)", params![now+86400,now-61])?;
        Ok(())
    }).await.unwrap();
    mock.state.lock().unwrap().codex_usage = Some(json!({"rate_limit":{
        "allowed":true,"primary_window":null,
        "secondary_window":{"used_percent":30,"limit_window_seconds":604800,"reset_at":chrono::Utc::now().timestamp()+86400}
    }}));
    frame["model"] = json!("gpt-6.1-sol");
    frame["previous_response_id"] = json!("resp_platform_1");
    frame["input"][0]["content"] = json!("return");
    send_response_frame(&mut socket, &frame).await;
    let reply = response_terminal(&mut socket).await;
    assert_eq!(reply["response"]["id"], "resp_native_2", "{reply}");
    let state = mock.state.lock().unwrap();
    assert_eq!(state.usage_reads, 1);
    assert_eq!(state.inferences.len(), 1);
    assert_eq!(state.native_inputs.len(), 2);
    let returned = state.native_inputs[1]["input"].to_string();
    assert!(returned.contains("synthetic Platform output"));
    assert!(!returned.contains("platform-opaque-fixture"));
}

#[tokio::test]
async fn existing_chat_uses_its_linked_project_and_returns_to_recovered_codex() {
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let shared = "gpt-6.1-sol";
    for (platform_only, platform_model) in [(false, shared), (true, shared), (false, "gpt-6-astra")]
    {
        let (dir, db, mock, upstream) = fixture().await;
        mock.state.lock().unwrap().native_success = true;
        db.call(|conn| Resources::Both.set(conn)).await.unwrap();
        let api = Api::open(&dir, &db, upstream).await;
        let mut request = (api.base.replace("http://", "ws://") + "/v1/responses")
            .into_client_request()
            .unwrap();
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", api.token).parse().unwrap(),
        );
        let (mut socket, _) = codex_websocket::connect_async(request).await.unwrap();
        let mut full = vec![json!({"role":"user","content":"original visible text"})];
        let mut previous = None;
        for (step, expected) in ["resp_native_1", "resp_platform_1", "resp_native_2"]
            .into_iter()
            .enumerate()
        {
            let input = if step == 0 {
                full.clone()
            } else {
                vec![json!({"role":"user","content":format!("follow-up {step}")})]
            };
            if step != 0 {
                full.extend(input.clone());
            }
            let model = if step == 1 { platform_model } else { shared };
            let body = json!({"type":"response.create","model":model,"store":false,"input":input,"previous_response_id":previous});
            socket
                .send(Message::Text(body.to_string().into()))
                .await
                .unwrap();
            let response = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let message = socket.next().await.unwrap().unwrap();
                    if let Ok(text) = message.to_text() {
                        let event: Value = serde_json::from_str(text).unwrap();
                        assert_ne!(event["type"], "error", "{event}");
                        if event["type"] == "response.completed" {
                            break event["response"].clone();
                        }
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(response["id"], expected);
            previous = Some(expected);
            if step < 2 {
                full.extend(response["output"].as_array().unwrap().iter().cloned());
            }
            if step == 0 {
                if platform_only {
                    db.call(|conn| Resources::Platform.set(conn)).await.unwrap();
                } else if platform_model == shared {
                    exhausted(&db).await;
                }
            }
            if step == 1 {
                db.call(|conn| {
                    Resources::Both.set(conn)?;
                    let now = chrono::Utc::now().timestamp();
                    conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,2) ON CONFLICT(account_id,kind) DO UPDATE SET used_percent=25,observed_at=?2,request_order=2", params![now+86400,now])?;
                    Ok(())
                }).await.unwrap();
            }
        }
        socket.close(None).await.unwrap();
        // A full resend after reconnect may still carry reasoning from both resources.
        let reply = api
            .post("responses", &json!({"model":shared,"input":full}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(reply.json::<Value>().await.unwrap()["id"], "resp_native_3");
        let state = mock.state.lock().unwrap();
        assert_eq!(state.inferences.len(), 1);
        assert_eq!(state.native_inputs.len(), 3);
        let platform = state.inferences[0].to_string();
        let returned = state.native_inputs[1].to_string();
        assert!(
            platform.contains("original visible text")
                && platform.contains("synthetic Codex output")
        );
        assert!(
            returned.contains("original visible text")
                && returned.contains("synthetic Platform output")
        );
        assert!(!platform.contains("codex-reasoning-fixture"));
        assert!(!returned.contains("platform-opaque-fixture"));
    }
}

#[tokio::test]
async fn replay_ticket_preserves_parent_and_cache_key_on_http_and_ws() {
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let (dir, db, mock, upstream) = fixture().await;
    mock.state.lock().unwrap().native_success = true;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let model = "gpt-6.1-sol";
    let chat = "a".repeat(64);
    let checkpoint =
        affinity::issue("legacy-checkpoint", affinity::Kind::Content, &[7; 32], 1, 1).unwrap();
    let scope = json!({"chat":chat,"model":model,"checkpoint":checkpoint});
    let body = json!({"model":model,"store":false,"prompt_cache_key":"stable-open-code-cache","input":[{"role":"user","content":"saved user message"},{"type":"function_call","call_id":"call_1","name":"echo","arguments":"{}"},{"type":"function_call_output","call_id":"call_1","output":"saved result"}]});
    let initial = api.post("responses", &body).send().await.unwrap();
    assert_eq!(initial.status(), StatusCode::OK);
    let parent = initial.headers()["x-exetrouter-account"].clone();
    assert_eq!(
        initial.json::<Value>().await.unwrap()["id"],
        "resp_native_1"
    );
    let healthy = api.post("responses/replay", &scope).send().await.unwrap();
    assert_eq!(healthy.status(), StatusCode::NO_CONTENT);
    assert!(!healthy.headers().contains_key("x-exetrouter-replay-ticket"));
    let rebuild = api
        .post("responses/replay", &scope)
        .header("x-exetrouter-replay-mode", "rebuild")
        .send()
        .await
        .unwrap();
    assert_eq!(rebuild.status(), StatusCode::NO_CONTENT);
    assert!(rebuild.headers().contains_key("x-exetrouter-replay-ticket"));
    assert_eq!(mock.state.lock().unwrap().native_inputs.len(), 1);
    db.call(|conn| Resources::Platform.set(conn)).await.unwrap();
    let switched = api.post("responses/replay", &scope).send().await.unwrap();
    assert_eq!(switched.status(), StatusCode::NO_CONTENT);
    let ticket = switched.headers()["x-exetrouter-replay-ticket"].clone();
    let replay = api
        .post("responses", &body)
        .header("x-exetrouter-replay-chat", &chat)
        .header("x-exetrouter-replay-ticket", ticket)
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    assert_eq!(replay.headers()["x-exetrouter-resource"], "platform");
    assert_eq!(replay.headers()["x-exetrouter-account"], parent);
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    exhausted(&db).await;
    let foreign = affinity::issue(
        "foreign-checkpoint",
        affinity::Kind::Content,
        &[7; 32],
        2,
        1,
    )
    .unwrap();
    let mut invalid = scope.clone();
    invalid["checkpoint"] = json!(foreign);
    assert_eq!(
        api.post("responses/replay", &invalid)
            .header("x-exetrouter-replay-mode", "rebuild")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let reply = api.post("responses/replay", &scope).send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::NO_CONTENT);
    let ticket = reply.headers()["x-exetrouter-replay-ticket"].clone();
    assert!(!ticket.to_str().unwrap().contains("legacy-checkpoint"));
    let response = api
        .post("responses", &body)
        .header("x-exetrouter-replay-chat", "b".repeat(64))
        .header("x-exetrouter-replay-ticket", ticket.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 1);

    let mut request = (api.base.replace("http://", "ws://") + "/v1/responses")
        .into_client_request()
        .unwrap();
    for (name, value) in [
        ("authorization", format!("Bearer {}", api.token)),
        ("x-exetrouter-replay-chat", chat.clone()),
        (
            "x-exetrouter-replay-ticket",
            ticket.to_str().unwrap().to_owned(),
        ),
        ("x-exetrouter-observe-account", "true".into()),
    ] {
        request.headers_mut().insert(name, value.parse().unwrap());
    }
    let (mut socket, _) = codex_websocket::connect_async(request).await.unwrap();
    for resource in ["platform", "platform", "codex"] {
        if resource == "codex" {
            db.call(|conn| {
                conn.execute("UPDATE oauth_quota_windows SET used_percent=25,observed_at=?1 WHERE account_id=1", [chrono::Utc::now().timestamp()])?;
                Ok(())
            }).await.unwrap();
        }
        let mut frame = body.clone();
        frame["type"] = json!("response.create");
        socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
        let observed = tokio::time::timeout(Duration::from_secs(10), async {
            let mut observed = None;
            loop {
                let event = socket.next().await.unwrap().unwrap();
                if let Ok(text) = event.to_text() {
                    let event: Value = serde_json::from_str(text).unwrap();
                    assert_ne!(event["type"], "error", "{event}");
                    if event["type"] == "response.metadata" {
                        observed = Some(event["headers"].clone());
                    }
                    if event["type"] == "response.completed" {
                        break observed.unwrap();
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(observed["x-exetrouter-resource"], resource);
        assert_eq!(observed["x-exetrouter-account"], parent.to_str().unwrap());
    }
    socket.close(None).await.unwrap();
    // After a portable summary and a reconnect the ticket is sufficient, even without opaque output items.
    let mut summary = body;
    summary["input"] = json!([{"role":"user","content":"portable summary"}]);
    let reply = api
        .post("responses", &summary)
        .header("x-exetrouter-replay-chat", chat)
        .header("x-exetrouter-replay-ticket", ticket)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()["x-exetrouter-account"], parent);
    assert_eq!(reply.json::<Value>().await.unwrap()["id"], "resp_native_3");
    let state = mock.state.lock().unwrap();
    assert_eq!(state.inferences.len(), 3);
    assert_eq!(state.native_inputs.len(), 3);
    let original = &state.native_inputs[0]["prompt_cache_key"];
    assert!(original.as_str().is_some());
    for input in state.inferences.iter().chain(&state.native_inputs) {
        assert_eq!(&input["prompt_cache_key"], original);
        assert_eq!(input["model"], model);
    }
    assert_eq!(state.inferences[0]["input"][2]["output"], "saved result");
}

#[tokio::test]
async fn unsupported_platform_trigger_is_rejected_before_inference_on_http_and_ws() {
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let (dir, db, mock, upstream) = fixture().await;
    let api = Api::open(&dir, &db, upstream).await;
    let mut body = json!({"model":"gpt-6-astra","stream":true,"input":[{"role":"user","content":"synthetic"},{"type":"compaction_trigger"}]});
    let reply = api.post("responses", &body).send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        reply.json::<Value>().await.unwrap()["error"]["type"],
        "unsupported_parameter"
    );
    let mut request = (api.base.replace("http://", "ws://") + "/v1/responses")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", api.token).parse().unwrap(),
    );
    let (mut socket, _) = codex_websocket::connect_async(request).await.unwrap();
    body["type"] = json!("response.create");
    socket
        .send(Message::Text(body.to_string().into()))
        .await
        .unwrap();
    let error: Value =
        serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    assert_eq!(error["error"]["code"], "unsupported_parameter");
    socket.close(None).await.unwrap();
    assert!(mock.state.lock().unwrap().inferences.is_empty());
    assert_eq!(
        db.call(|conn| Ok(
            conn.query_row("SELECT COUNT(*) FROM usage_events", [], |r| r
                .get::<_, i64>(0))?
        ))
        .await
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn unsupported_platform_trigger_keeps_existing_native_websocket_binding() {
    use codex_websocket::tungstenite::{client::IntoClientRequest, Message};
    use futures_util::{SinkExt, StreamExt};
    let (dir, db, mock, upstream) = fixture().await;
    mock.state.lock().unwrap().native_success = true;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let mut request = (api.base.replace("http://", "ws://") + "/v1/responses")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", api.token).parse().unwrap(),
    );
    let (mut socket, _) = codex_websocket::connect_async(request).await.unwrap();
    let codex = json!({"type":"response.create","model":"gpt-6.1-sol","input":[{"role":"user","content":"synthetic continuation"}]});
    let mut platform = codex.clone();
    platform["model"] = json!("gpt-6-astra");
    platform["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"compaction_trigger"}));
    let mut continuation = codex.clone();
    continuation["previous_response_id"] = json!("resp_native_1");
    platform["previous_response_id"] = continuation["previous_response_id"].clone();
    for (body, expected) in [
        (codex, "resp_native_1"),
        (platform, "unsupported_parameter"),
        (continuation, "resp_native_2"),
    ] {
        socket
            .send(Message::Text(body.to_string().into()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let message = socket.next().await.unwrap().unwrap();
                if let Ok(text) = message.to_text() {
                    let event: Value = serde_json::from_str(text).unwrap();
                    match event["type"].as_str() {
                        Some("response.completed") => {
                            assert_eq!(event["response"]["id"], expected);
                            break;
                        }
                        Some("error") => {
                            assert_eq!(event["error"]["code"], expected);
                            break;
                        }
                        _ => {}
                    }
                }
            }
        })
        .await
        .unwrap();
    }
    socket.close(None).await.unwrap();
    let rows = db
        .call(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM usage_events", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(rows, 2);
    let observed = mock.state.lock().unwrap();
    assert!(observed.inferences.is_empty());
    assert_eq!(
        observed.native_inferences, 1,
        "the original native socket stayed open"
    );
    assert_eq!(observed.native_inputs.len(), 2);
    assert_eq!(
        observed.native_inputs[1]["previous_response_id"],
        "resp_native_1"
    );
}

#[tokio::test]
async fn owned_platform_model_switch_requires_exhaustion_across_the_codex_pool() {
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| {
        crate::oauth::save(conn, &Vault::new([7; 32]), "second-synthetic-account", &crate::oauth::Credentials {
            access_token: "synthetic-access".into(), refresh_token: "synthetic-refresh".into(),
        }, 9999999999)?;
        let now = chrono::Utc::now().timestamp();
        conn.execute("INSERT INTO oauth_models(account_id,model,display_name,metadata) SELECT 2,model,display_name,metadata FROM oauth_models WHERE account_id=1", [])?;
        conn.execute("UPDATE oauth_accounts SET catalog_updated_at=?1 WHERE id=2", [now])?;
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(2,'secondary',25,10080,?1,?2,1)", params![now + 86400, now])?;
        Resources::Both.set(conn)
    }).await.unwrap();
    exhausted(&db).await;
    let api = Api::open(&dir, &db, upstream).await;
    let mut socket = response_socket(&api, &[]).await;
    let platform_only = json!({"type":"response.create","model":"gpt-6-astra","input":[{"role":"user","content":"Platform-only fixture"}]});
    send_response_frame(&mut socket, &platform_only).await;
    let initial = response_terminal(&mut socket).await;
    assert_eq!(initial["response"]["id"], "resp_platform_1");

    let mut shared = platform_only.clone();
    shared["model"] = json!("gpt-6.1-sol");
    for stale in [false, true] {
        if stale {
            // Even recorded exhaustion cannot substitute for a fresh catalog.
            db.call(|conn| {
                conn.execute(
                    "UPDATE oauth_quota_windows SET used_percent=100 WHERE account_id=2",
                    [],
                )?;
                conn.execute(
                    "UPDATE oauth_accounts SET catalog_updated_at=0 WHERE id=2",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        }
        send_response_frame(&mut socket, &shared).await;
        assert_eq!(
            response_terminal(&mut socket).await["error"]["code"],
            "model_not_found"
        );
    }
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 1);

    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_accounts SET catalog_updated_at=?1 WHERE id=2",
            [chrono::Utc::now().timestamp()],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let chat = "b".repeat(64);
    let checkpoint = &initial["response"]["output"][0]["encrypted_content"];
    let reply = api
        .post(
            "responses/replay",
            &json!({"chat":chat,"model":shared["model"],"checkpoint":checkpoint}),
        )
        .header("x-exetrouter-replay-mode", "rebuild")
        .send()
        .await
        .unwrap();
    let ticket = reply.headers()["x-exetrouter-replay-ticket"]
        .to_str()
        .unwrap();
    send_response_frame(&mut socket, &shared).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_2"
    );

    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_quota_windows SET used_percent=25 WHERE account_id=2",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let mut owned = shared.clone();
    owned["input"][0] = initial["response"]["output"][0].clone();
    owned.as_object_mut().unwrap().remove("type");
    assert_eq!(
        api.post("responses", &owned).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let mut replay = response_socket(
        &api,
        &[
            ("x-exetrouter-replay-chat", &chat),
            ("x-exetrouter-replay-ticket", ticket),
        ],
    )
    .await;
    send_response_frame(&mut replay, &shared).await;
    assert_eq!(
        response_terminal(&mut replay).await["error"]["code"],
        "model_not_found"
    );

    // The existing Platform binding has a known model, and may continue it.
    shared["previous_response_id"] = json!("resp_platform_2");
    send_response_frame(&mut socket, &shared).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_3"
    );
    db.call(|conn| {
        let rows: i64 =
            conn.query_row("SELECT COUNT(*) FROM usage_events", [], |row| row.get(0))?;
        assert_eq!(rows, 3);
        Ok(())
    })
    .await
    .unwrap();
    let observed = mock.state.lock().unwrap();
    assert_eq!(observed.inferences.len(), 3);
    assert_eq!(observed.native_inferences, 0);
}

#[tokio::test]
async fn final_replacement_backoff_keeps_the_original_platform_socket_binding() {
    let (dir, db, mock, upstream) = fixture().await;
    mock.state.lock().unwrap().native_success = true;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let mut socket = response_socket(&api, &[]).await;
    let mut original = json!({"type":"response.create","model":"gpt-6-astra","input":[{"role":"user","content":"Original binding fixture"}]});
    send_response_frame(&mut socket, &original).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_1"
    );
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    mock.state.lock().unwrap().pause_native_handshake = Some((entered.clone(), release.clone()));
    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,1)", params![now + 86400, now])?;
        Ok(())
    }).await.unwrap();
    let mut candidate = original.clone();
    candidate["model"] = json!("gpt-6.1-sol");
    send_response_frame(&mut socket, &candidate).await;
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        conn.execute("INSERT INTO oauth_health(account_id,scope,generation,failures,retry_at,reason,last_order) SELECT id,'responses',generation,1,?1,'transport',99 FROM oauth_accounts WHERE id=1", [now + 120])?;
        Ok(())
    }).await.unwrap();
    release.notify_one();
    assert_eq!(
        response_terminal(&mut socket).await["error"]["code"],
        "upstream_backoff"
    );

    original["previous_response_id"] = json!("resp_platform_1");
    send_response_frame(&mut socket, &original).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_2"
    );
    db.call(|conn| {
        let rows: i64 =
            conn.query_row("SELECT COUNT(*) FROM usage_events", [], |row| row.get(0))?;
        assert_eq!(rows, 2);
        Ok(())
    })
    .await
    .unwrap();
    let observed = mock.state.lock().unwrap();
    assert_eq!(observed.native_inferences, 1);
    assert!(observed.native_inputs.is_empty());
    assert_eq!(observed.inferences.len(), 2);
}

type TestWebSocket =
    codex_websocket::WebSocketStream<codex_websocket::MaybeTlsStream<tokio::net::TcpStream>>;

async fn response_socket(api: &Api, headers: &[(&str, &str)]) -> TestWebSocket {
    use codex_websocket::tungstenite::client::IntoClientRequest;
    let mut request = (api.base.replace("http://", "ws://") + "/v1/responses")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", api.token).parse().unwrap(),
    );
    for &(name, value) in headers {
        request.headers_mut().insert(
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
    }
    codex_websocket::connect_async(request).await.unwrap().0
}

async fn send_response_frame(socket: &mut TestWebSocket, value: &Value) {
    use futures_util::SinkExt;
    socket
        .send(codex_websocket::tungstenite::Message::Text(
            value.to_string().into(),
        ))
        .await
        .unwrap();
}

async fn response_terminal(socket: &mut TestWebSocket) -> Value {
    use futures_util::StreamExt;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let frame = socket.next().await.unwrap().unwrap();
            if let Ok(text) = frame.to_text() {
                let event: Value = serde_json::from_str(text).unwrap();
                if matches!(event["type"].as_str(), Some("response.completed" | "error")) {
                    return event;
                }
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn quota_refusal_falls_back_same_model_only_when_enabled_and_keeps_each_attempt_durable() {
    let (dir, db, mock, upstream) = fixture().await;
    let api = Api::open(&dir, &db, upstream.clone()).await;
    let body = json!({"model":"gpt-6.1-sol","input":"synthetic native quota refusal","max_output_tokens":32});
    let refused = api.post("responses", &body).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(mock.state.lock().unwrap().inferences.is_empty());
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    upstream.check_available().await.unwrap();
    let response = api.post("responses", &body).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.json::<Value>().await.unwrap()["status"],
        "completed"
    );
    assert_eq!(mock.state.lock().unwrap().native_inferences, 1);
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 1);
    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_accounts SET cooldown_until=NULL,cooldown_source=NULL WHERE id=1",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    // This request starts on native Codex, gets a definitive 429, then uses API
    // in the same downstream request with a separate durable attempt.
    let fallback = api.post("responses", &body).send().await.unwrap();
    assert_eq!(fallback.status(), StatusCode::OK);
    assert_eq!(
        fallback.json::<Value>().await.unwrap()["status"],
        "completed"
    );
    assert_eq!(mock.state.lock().unwrap().native_inferences, 2);
    assert_eq!(mock.state.lock().unwrap().inferences.len(), 2);
    assert_eq!(
        mock.state.lock().unwrap().inferences[1]["max_output_tokens"],
        32
    );
    let proof = affinity::issue(
        "synthetic-codex-checkpoint",
        affinity::Kind::Content,
        &[7; 32],
        1,
        1,
    )
    .unwrap();
    let blocked=api.post("responses",&json!({"model":"gpt-6.1-sol","input":[{"type":"reasoning","summary":[],"encrypted_content":proof}]})).send().await.unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        mock.state.lock().unwrap().inferences.len(),
        2,
        "opaque Codex context must not reach Platform"
    );
    db.call(|conn| {
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM usage_events WHERE status='upstream_rejected' AND account_id=1 AND input_tokens IS NULL",[],|r|r.get::<_,i64>(0))?,2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM usage_events WHERE status='completed' AND account_id=1 AND upstream_transport='platform_http_sse' AND input_tokens=11",[],|r|r.get::<_,i64>(0))?,2);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn codex_validation_refusal_never_uses_platform_even_with_an_output_limit() {
    let (dir, db, mock, upstream) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    mock.state.lock().unwrap().native_inference_bad_request = true;
    let api = Api::open(&dir, &db, upstream).await;
    let reply = api
        .post(
            "responses",
            &json!({"model":"gpt-6.1-sol","input":"synthetic invalid request","max_output_tokens":32}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    assert!(!reply
        .text()
        .await
        .unwrap()
        .contains("synthetic invalid field"));
    let state = mock.state.lock().unwrap();
    assert_eq!(state.native_inferences, 1);
    assert!(state.inferences.is_empty());
}

#[tokio::test]
async fn platform_authentication_and_interruption_never_refresh_oauth_or_replay_inference() {
    for interrupted in [false, true] {
        let (dir, db, mock, upstream) = fixture().await;
        let api = Api::open(&dir, &db, upstream.clone()).await;
        {
            let mut state = mock.state.lock().unwrap();
            if interrupted {
                state.interrupt_inference = true;
            } else {
                state.inference_status = Some(StatusCode::UNAUTHORIZED);
            }
        }
        let response = api
            .post(
                "responses",
                &json!({"model":"gpt-6-astra","input":"synthetic failed request"}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert!(!response
            .text()
            .await
            .unwrap()
            .contains("platform-private-payload"));
        assert_eq!(mock.state.lock().unwrap().inferences.len(), 1);
        assert!(matches!(
            upstream.select_pinned("gpt-6-astra", -1).await,
            Err(SelectError::Backoff(_))
        ));
        let blocked = api
            .post(
                "responses",
                &json!({"model":"gpt-6-astra","input":"synthetic separate blocked request"}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(blocked.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(mock.state.lock().unwrap().inferences.len(), 1);
        db.call(|conn| {
            let state:(String,i64,i64)=conn.query_row("SELECT state,generation,expires_at FROM oauth_accounts WHERE id=1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            assert_eq!(state,("active".into(),0,9999999999));
            assert!(crate::health::paused(conn,1,chrono::Utc::now().timestamp())?.is_none());
            assert!(crate::quota::summary(conn,1,chrono::Utc::now().timestamp())?.cooldown_until.is_none());
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM usage_events WHERE account_id=1 AND input_tokens IS NULL AND output_tokens IS NULL",[],|r|r.get::<_,i64>(0))?,1);
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM usage_events WHERE status IN ('accepted','sent')",[],|r|r.get::<_,i64>(0))?,0);
            Ok(())
        }).await.unwrap();
    }
}

#[tokio::test]
async fn project_changes_and_route_deletion_never_reassign_an_issued_context_owner() {
    let (_dir, db, _mock, upstream) = fixture().await;
    let old = upstream.account(-1).await.unwrap();
    let new_owner=db.call(|conn| {
        let vault=Vault::new([7;32]);
        let encrypted=vault.seal_secret(b"exetrouter:platform-working:v1:1:proj_second:key_second",WORKING.as_bytes())?;
        conn.execute("UPDATE platform_settings SET project_id='proj_second' WHERE account_id=1",[])?;
        conn.execute("UPDATE platform_working_keys SET project_id='proj_second',key_id='key_second',encrypted_key=?1 WHERE account_id=1",[encrypted])?;
        let working=keys::working_secret(conn,&vault,1,chrono::Utc::now().timestamp())?;
        routes::publish(conn,1,&working.identity,&["gpt-6-astra".into()],chrono::Utc::now().timestamp())?;
        let owner=routes::owners(conn)?[0];
        assert_ne!(owner,-1);
        assert_eq!(routes::parent(conn,owner)?,1);
        conn.execute("DELETE FROM platform_routes WHERE id=?1",[routes::route_id(owner)?])?;
        routes::publish(conn,1,&working.identity,&["gpt-6-astra".into()],chrono::Utc::now().timestamp())?;
        let replacement=routes::owners(conn)?[0];
        assert!(replacement<owner,"route IDs are never reused");
        Ok(replacement)
    }).await.unwrap();
    assert!(upstream.check_cooldown(&old).await.is_err());
    assert!(upstream.select_pinned("gpt-6-astra", -1).await.is_err());
    assert!(upstream
        .select_pinned("gpt-6-astra", new_owner)
        .await
        .is_ok());
}

#[test]
fn platform_adaptation_never_drops_context_and_cross_backend_checks_ignore_tool_schemas() {
    let body = json!({"model":"gpt-6-astra","type":"response.create","generate":true,"stream":true,"store":false,"input":[{"role":"user","content":"synthetic input"},{"type":"function_call","name":"sample","call_id":"c1","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"synthetic result","encrypted_function_args":[]}],"tools":[{"type":"function","name":"sample","parameters":{"type":"object","properties":{"file_id":{"type":"string"}}}}],"client_metadata":{"session_id":"scoped-session","x-codex-turn-state":"native-state"}});
    assert!(transfer_safe(&body));
    let adapted = inference_payload(&body, false).unwrap();
    assert_eq!(adapted["input"], body["input"]);
    assert_eq!(adapted["tools"], body["tools"]);
    assert!(adapted.get("client_metadata").is_none());
    for item in [
        json!({"type":"reasoning","encrypted_content":"opaque"}),
        json!({"type":"input_image","file_id":"file_fixture"}),
        json!({"type":"item_reference","id":"item_fixture"}),
    ] {
        let payload = json!({"input":[item]});
        assert!(!transfer_safe(&payload));
    }
    for tool in [
        json!({"type":"file_search","vector_store_ids":["vs_fixture"]}),
        json!({"type":"code_interpreter","container":"cntr_fixture"}),
        json!({"type":"code_interpreter","container":{"type":"auto","file_ids":["file_fixture"]}}),
    ] {
        let mut payload = body.clone();
        payload["tools"] = json!([tool]);
        assert!(!transfer_safe(&payload));
        assert!(!replay_safe(&payload));
    }
    assert!(inference_payload(&json!({"input":[],"generate":false}), false).is_err());
}

#[tokio::test]
async fn owned_cooldown_does_not_hide_backoff_on_either_resource() {
    let (_dir, db, mock, upstream) = fixture().await;
    let model = "gpt-6.1-sol";
    let deadline = db.call(|conn| {
        Resources::Both.set(conn)?;
        crate::oauth::save(conn, &Vault::new([7; 32]), "healthy-synthetic-alternative",
            &crate::oauth::Credentials { access_token: "synthetic-access".into(), refresh_token: "synthetic-refresh".into() }, 9999999999)?;
        conn.execute("INSERT INTO oauth_models(account_id,model,display_name,metadata) SELECT 2,model,display_name,metadata FROM oauth_models WHERE account_id=1", [])?;
        let now = chrono::Utc::now().timestamp();
        conn.execute("UPDATE oauth_accounts SET catalog_updated_at=?1", [now])?;
        conn.execute("UPDATE oauth_accounts SET cooldown_until=?1 WHERE id=1", [now + 120])?;
        let order = crate::health::next(conn)?;
        crate::health::failure(conn, (1, 0), crate::health::Scope::Responses, order, "transport", Some(now + 60), now)?;
        Ok(now + 120)
    }).await.unwrap();
    assert_eq!(upstream.select(model).await.unwrap().info.id, 2);
    for result in [
        upstream.select_continuation(model, None, Some(1)).await,
        upstream.select_replay(model, 1).await,
        upstream
            .select_after_quota_refusal(model, 1, &[1], false)
            .await,
        upstream
            .select_after_quota_refusal(model, 1, &[1], true)
            .await,
    ] {
        assert!(matches!(result, Err(SelectError::Backoff(until)) if until == deadline));
    }
    assert!(upstream.replay_replacement(model, 1).await.is_none());

    db.call(|conn| Resources::Platform.set(conn)).await.unwrap();
    assert_eq!(upstream.select_replay(model, 1).await.unwrap().info.id, -1);
    let platform = upstream.account(-1).await.unwrap();
    let generation = platform.info.generation;
    let deadline = db.call(move |conn| {
        Resources::Both.set(conn)?;
        conn.execute("DELETE FROM oauth_health", [])?;
        conn.execute("UPDATE oauth_accounts SET cooldown_until=NULL WHERE id=1", [])?;
        let now = chrono::Utc::now().timestamp();
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,1)", params![now + 86400, now])?;
        routes::quota(conn, -1, generation, 1, now + 120)?;
        routes::health(conn, -1, generation, 2, Some(crate::health::Rejection::Temporary), Some(now + 60), now)?;
        Ok(now + 120)
    }).await.unwrap();
    assert!(
        matches!(upstream.check_cooldown(&platform).await, Err(SelectError::Backoff(until)) if until == deadline)
    );
    for result in [
        upstream.select_continuation(model, None, Some(-1)).await,
        upstream.select_replay(model, -1).await,
        upstream
            .select_after_quota_refusal(model, -1, &[-1], false)
            .await,
        upstream
            .select_after_quota_refusal(model, -1, &[-1], true)
            .await,
    ] {
        assert!(matches!(result, Err(SelectError::Backoff(until)) if until == deadline));
    }
    assert!(upstream.replay_replacement(model, -1).await.is_none());
    db.call(|conn| Resources::Codex.set(conn)).await.unwrap();
    assert_eq!(upstream.select_replay(model, -1).await.unwrap().info.id, 1);
    let state = mock.state.lock().unwrap();
    assert!(state.inferences.is_empty());
    assert_eq!(state.native_inferences, 0);
}

#[tokio::test]
async fn replay_exchange_refreshes_stale_catalogs_without_rotating_oauth() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (dir, db, mock, _) = fixture().await;
    let model = "gpt-6-astra";
    let descriptor = db
        .call(move |conn| {
            Resources::Both.set(conn)?;
            crate::oauth::save(
                conn,
                &Vault::new([7; 32]),
                "stale-synthetic-competitor",
                &crate::oauth::Credentials {
                    access_token: "synthetic-competitor".into(),
                    refresh_token: "synthetic-refresh".into(),
                },
                9999999999,
            )?;
            let model = routes::models(conn, -1, chrono::Utc::now().timestamp())?
                .into_iter()
                .find(|entry| entry.id == model)
                .unwrap();
            Ok(model.metadata.unwrap())
        })
        .await
        .unwrap();
    // Missing/stale evidence, a newly proven competitor, then a proven absence.
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from([
        (StatusCode::UNAUTHORIZED, json!({})),
        (StatusCode::OK, json!({"models": [descriptor]})),
        (StatusCode::OK, json!({"models": []})),
    ])));
    let pending = replies.clone();
    let rotations = Arc::new(AtomicUsize::new(0));
    let token_requests = rotations.clone();
    let router = axum::Router::new()
        .route(
            "/models",
            axum::routing::get(move |headers: HeaderMap| {
                let pending = pending.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer synthetic-competitor");
                    let (status, reply) = pending.lock().unwrap().pop_front().unwrap();
                    (status, Json(reply))
                }
            }),
        )
        .route(
            "/oauth/token",
            axum::routing::post(move || {
                let token_requests = token_requests.clone();
                async move {
                    token_requests.fetch_add(1, Ordering::Relaxed);
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error":"invalid_grant"})),
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let config = Config::new(base.clone(), base, true)
        .unwrap()
        .mock_platform(&mock.base)
        .unwrap();
    let upstream = Arc::new(Upstream::new(db.clone(), [7; 32], config).unwrap());
    let api = Api::open(&dir, &db, upstream.clone()).await;
    let checkpoint = affinity::issue(
        "synthetic-checkpoint",
        affinity::Kind::Content,
        &[7; 32],
        1,
        1,
    )
    .unwrap();
    let request = json!({"model":model,"chat":"a".repeat(64),"checkpoint":checkpoint});
    let now = chrono::Utc::now().timestamp();
    for (expires_at, remaining, enabled, eligible) in [
        // Expired or too close to expiry: neither /models nor /oauth/token.
        (now - 60, 3, true, false),
        (now + 30, 3, true, false),
        (9999999999, 2, true, false),
        (9999999999, 1, true, false),
        (9999999999, 1, false, true),
        (9999999999, 0, true, true),
    ] {
        db.call(move |conn| {
            conn.execute("DELETE FROM oauth_health WHERE account_id=2", [])?;
            conn.execute("DELETE FROM oauth_auth_rejections WHERE account_id=2", [])?;
            conn.execute(
                "UPDATE oauth_accounts SET catalog_updated_at=NULL, expires_at=?1 WHERE id=2",
                [expires_at],
            )?;
            crate::account_preferences::set_policy(conn, 2, Some(enabled), None, None)?;
            Ok(())
        })
        .await
        .unwrap();
        let reply = api.post("responses/replay", &request).send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            reply.headers().contains_key("x-exetrouter-replay-ticket"),
            eligible
        );
        assert_eq!(replies.lock().unwrap().len(), remaining);
        assert_eq!(rotations.load(Ordering::Relaxed), 0);
    }
    assert_eq!(
        upstream
            .select_continuation(model, None, Some(1))
            .await
            .unwrap()
            .info
            .id,
        -1
    );
    server.abort();
    let state = mock.state.lock().unwrap();
    assert_eq!(state.native_inferences, 0);
    assert!(state.inferences.is_empty());
}

#[tokio::test]
async fn owned_platform_cooldown_and_quota_retry_require_the_linked_codex_parent() {
    let (_dir, db, mock, upstream) = fixture().await;
    let deadline = db.call(|conn| {
        Resources::Both.set(conn)?;
        crate::oauth::save(conn, &Vault::new([7; 32]), "unrelated-synthetic-account",
            &crate::oauth::Credentials { access_token: "synthetic-access".into(), refresh_token: "synthetic-refresh".into() }, 9999999999)?;
        conn.execute("INSERT INTO oauth_models(account_id,model,display_name,metadata) SELECT 2,model,display_name,metadata FROM oauth_models WHERE account_id=1", [])?;
        let now = chrono::Utc::now().timestamp();
        conn.execute("UPDATE oauth_accounts SET catalog_updated_at=?1", [now])?;
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(2,'secondary',25,10080,?1,?2,1)", params![now + 86400, now])?;
        routes::quota(conn, -1, 1, 1, now + 120)?;
        Ok(now + 120)
    }).await.unwrap();
    let model = "gpt-6.1-sol";
    for stale in [false, true] {
        if stale {
            db.call(|conn| {
                let now = chrono::Utc::now().timestamp();
                conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,1)", params![now + 86400, now - 60])?;
                Ok(())
            }).await.unwrap();
        }
        assert!(matches!(
            upstream.select_continuation(model, None, Some(-1)).await,
            Err(SelectError::Cooldown(until)) if until == deadline
        ));
        assert!(upstream
            .select_after_quota_refusal(model, -1, &[-1], false)
            .await
            .is_err());
    }

    db.call(|conn| {
        conn.execute(
            "UPDATE oauth_quota_windows SET observed_at=?1 WHERE account_id=1",
            [chrono::Utc::now().timestamp()],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    for result in [
        upstream.select_continuation(model, None, Some(-1)).await,
        upstream
            .select_after_quota_refusal(model, -1, &[-1], false)
            .await,
    ] {
        assert_eq!(result.unwrap().info.id, 1);
    }
    assert!(upstream
        .select_after_quota_refusal(model, 1, &[-1, 1], false)
        .await
        .is_err());

    db.call(|conn| {
        conn.execute("DELETE FROM oauth_quota_windows WHERE account_id=1", [])?;
        Resources::Codex.set(conn)
    })
    .await
    .unwrap();
    assert_eq!(
        upstream
            .select_continuation(model, None, Some(-1))
            .await
            .unwrap()
            .info
            .id,
        1
    );
    db.call(|conn| crate::account_preferences::set_policy(conn, 1, Some(false), None, None))
        .await
        .unwrap();
    assert!(matches!(
        upstream.select_continuation(model, None, Some(-1)).await,
        Err(SelectError::UpstreamUnavailable)
    ));
    let state = mock.state.lock().unwrap();
    assert!(state.inferences.is_empty());
    assert_eq!(state.native_inferences, 0);
}

#[tokio::test]
async fn platform_rebuild_ticket_requires_current_pool_evidence_without_inference() {
    let (dir, db, mock, upstream) = fixture().await;
    let model = "gpt-6.1-sol";
    let checkpoint = affinity::issue(
        "project-checkpoint",
        affinity::Kind::Content,
        &[7; 32],
        1,
        -1,
    )
    .unwrap();
    let request = json!({"chat":"a".repeat(64), "model":model, "checkpoint":checkpoint});
    let api = Api::open(&dir, &db, upstream).await;
    exhausted(&db).await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    for (catalog_stale, quota_exhausted, eligible) in [
        (true, true, false),
        (false, false, false),
        (false, true, true),
    ] {
        db.call(move |conn| {
            let now = chrono::Utc::now().timestamp();
            conn.execute(
                "UPDATE oauth_accounts SET catalog_updated_at=?1 WHERE id=1",
                [if catalog_stale { 0 } else { now }],
            )?;
            // Stale positive quota cannot authorize returning to the parent or staying on Platform.
            conn.execute(
                "UPDATE oauth_quota_windows SET used_percent=?1, observed_at=?2 WHERE account_id=1",
                params![
                    if quota_exhausted { 100 } else { 25 },
                    if quota_exhausted { now } else { now - 60 }
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let response = api
            .post("responses/replay", &request)
            .header("x-exetrouter-replay-mode", "rebuild")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            response
                .headers()
                .contains_key("x-exetrouter-replay-ticket"),
            eligible
        );
    }
    let state = mock.state.lock().unwrap();
    assert!(state.inferences.is_empty());
    assert_eq!(state.native_inferences, 0);
}

#[tokio::test]
async fn confirmed_platform_quota_refusal_is_preserved_when_parent_quota_becomes_unknown() {
    let (dir, db, mock, _) = fixture().await;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    exhausted(&db).await;
    let router = Router::new()
        .route(
            "/responses",
            axum::routing::post(
                |HttpState(db): HttpState<crate::store::Database>| async move {
                    // Evidence available at admission can change before retry selection.
                    db.call(|conn| {
                        conn.execute("DELETE FROM oauth_quota_windows WHERE account_id=1", [])?;
                        Ok(())
                    })
                    .await
                    .unwrap();
                    (
                        StatusCode::TOO_MANY_REQUESTS,
                        [("retry-after", "39")],
                        Json(json!({"error":{"code":"rate_limit_exceeded"}})),
                    )
                },
            ),
        )
        .with_state(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let platform = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let config = Config::new(mock.base.clone(), mock.base.clone(), true)
        .unwrap()
        .mock_platform(&platform)
        .unwrap();
    let upstream = Arc::new(Upstream::new(db.clone(), [7; 32], config).unwrap());
    let api = Api::open(&dir, &db, upstream).await;
    let proof =
        affinity::issue("project-context", affinity::Kind::Content, &[7; 32], 1, -1).unwrap();
    let input = json!([
        {"type":"reasoning", "summary":[], "encrypted_content":proof},
        {"role":"user", "content":"synthetic continuation"},
    ]);
    let response = api
        .post("responses", &json!({"model":"gpt-6.1-sol", "input":input}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["retry-after"], "39");
    assert_eq!(mock.state.lock().unwrap().native_inferences, 0);
    task.abort();
}

#[tokio::test]
async fn failed_sent_write_keeps_the_original_platform_socket_binding() {
    let (dir, db, mock, upstream) = fixture().await;
    mock.state.lock().unwrap().native_success = true;
    db.call(|conn| Resources::Both.set(conn)).await.unwrap();
    let api = Api::open(&dir, &db, upstream).await;
    let mut socket = response_socket(&api, &[]).await;
    let mut original = json!({"type":"response.create","model":"gpt-6-astra","input":[{"role":"user","content":"original binding fixture"}]});
    send_response_frame(&mut socket, &original).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_1"
    );

    db.call(|conn| {
        let now = chrono::Utc::now().timestamp();
        conn.execute("INSERT INTO oauth_quota_windows(account_id,kind,used_percent,window_minutes,reset_at,observed_at,request_order) VALUES(1,'secondary',25,10080,?1,?2,1)", params![now + 86400, now])?;
        conn.execute_batch("CREATE TEMP TRIGGER fail_candidate_sent BEFORE UPDATE OF status ON usage_events
            WHEN NEW.status='sent' AND NEW.model='gpt-6.1-sol'
            BEGIN SELECT RAISE(ABORT, 'synthetic sent write failure'); END;")?;
        Ok(())
    }).await.unwrap();
    let mut candidate = original.clone();
    candidate["model"] = json!("gpt-6.1-sol");
    send_response_frame(&mut socket, &candidate).await;
    assert_eq!(
        response_terminal(&mut socket).await["error"]["code"],
        "storage_unavailable"
    );

    original["previous_response_id"] = json!("resp_platform_1");
    send_response_frame(&mut socket, &original).await;
    assert_eq!(
        response_terminal(&mut socket).await["response"]["id"],
        "resp_platform_2"
    );
    db.call(|conn| {
        let row: (String, Option<i64>, Option<i64>) = conn.query_row(
            "SELECT status,input_tokens,output_tokens FROM usage_events WHERE model='gpt-6.1-sol'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(row, ("storage_error".into(), None, None));
        Ok(())
    })
    .await
    .unwrap();
    let observed = mock.state.lock().unwrap();
    assert_eq!(observed.native_inferences, 1, "candidate handshake only");
    assert!(observed.native_inputs.is_empty());
    assert_eq!(observed.inferences.len(), 2);
}
