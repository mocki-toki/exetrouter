use serde_json::Value;

pub(super) fn subscription_plan(account: &Value) -> Option<String> {
    let price = account["subscription"]["plan_usd"]
        .as_u64()
        .filter(|n| *n > 0)?;
    Some(match price {
        20 => "Plus $20".into(),
        100 | 200 => format!("Pro {}", crate::money::usd(price as f64)),
        _ => format!("{}/month", crate::money::usd(price as f64)),
    })
}

pub(super) fn safe(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
fn guard_label(token: &Value) -> &'static str {
    match token.get("model_guard") {
        Some(Value::Bool(true)) => "on",
        Some(Value::Bool(false)) => "off",
        Some(Value::Null) => "inherit",
        _ => "unavailable",
    }
}

fn field(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) => safe(s),
        Value::Null => "—".into(),
        other => other.to_string(),
    }
}
pub(super) fn date(v: &Value) -> String {
    v.as_i64()
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
        .map(|d| {
            use chrono::Datelike;
            let local = d.with_timezone(&chrono::Local);
            let format = if local.year() == chrono::Local::now().year() {
                "%A, %b %-d · %H:%M"
            } else {
                "%A, %b %-d, %Y · %H:%M"
            };
            local.format(format).to_string()
        })
        .unwrap_or_else(|| "—".into())
}
pub(super) fn short_date(v: &Value) -> String {
    v.as_i64()
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
        .map(|d| {
            use chrono::Datelike;
            let local = d.with_timezone(&chrono::Local);
            local
                .format(if local.year() == chrono::Local::now().year() {
                    "%b %-d"
                } else {
                    "%b %-d, %Y"
                })
                .to_string()
        })
        .unwrap_or_else(|| "Unknown".into())
}
pub(super) fn token_dates(v: &Value) -> String {
    let used = v["last_used_at"]
        .as_i64()
        .map(|at| {
            let age = chrono::Utc::now().timestamp() - at;
            match age {
                0..=59 => "now".into(),
                60..=3599 => format!("{}m ago", age / 60),
                3600..=86399 => format!("{}h ago", age / 3600),
                _ => short_date(&v["last_used_at"]),
            }
        })
        .unwrap_or_else(|| "Never".into());
    format!(
        "Created {} · Expires {} · Used {used}",
        short_date(&v["created_at"]),
        short_date(&v["expires_at"])
    )
}
pub(super) fn overview_summary(v: &Value) -> String {
    format!(
        "{}\nPer-user limit: Generations {} / {} • WebSockets {} / {}",
        routing(v),
        field(&v["limits"]["generations"], "active_for_user"),
        field(&v["limits"]["generations"], "per_user_limit"),
        field(&v["limits"]["websockets"], "active_for_user"),
        field(&v["limits"]["websockets"], "per_user_limit")
    )
}
pub(super) fn system_timezone() -> String {
    std::env::var("TZ")
        .ok()
        .filter(|name| name.parse::<chrono_tz::Tz>().is_ok())
        .or_else(|| iana_time_zone::get_timezone().ok())
        .unwrap_or_else(|| "UTC".into())
}
pub(super) fn percent(v: &Value) -> String {
    v.as_f64()
        .filter(|p| p.is_finite())
        .map(percent_value)
        .unwrap_or_else(|| "—".into())
}
pub(super) fn percent_value(p: f64) -> String {
    let text = format!("{p:.1}");
    format!("{}%", text.trim_end_matches('0').trim_end_matches('.'))
}
pub(super) fn subscription(v: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(day) = v["billing_day"].as_u64() {
        lines.push(format!("Billing day: {day} of every month"));
    }
    if let Some(price) = v["plan_usd"].as_u64() {
        lines.push(format!(
            "Subscription price: {}/month",
            crate::money::usd(price as f64)
        ));
    }
    if let Some(cents) = v["effective_api_budget_cents"].as_u64() {
        lines.push(format!(
            "Configured API allowance: {} (not a credit balance)",
            crate::money::usd(cents as f64 / 100.)
        ));
    }
    lines.join("\n")
}
pub(super) fn capability_label(id: &str) -> Option<&'static str> {
    match id {
        "reasoning" => Some("Reasoning"),
        "tools" => Some("Tools"),
        "image_input" => Some("Image input"),
        "image_generation" => Some("Image generation"),
        "image_editing" => Some("Image editing"),
        "embeddings" => Some("Embeddings"),
        _ => None,
    }
}
pub(super) fn model_capabilities(row: &Value) -> String {
    row["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().and_then(capability_label))
        .collect::<Vec<_>>()
        .join(" · ")
}
pub(super) fn model_platform_label(row: &Value) -> Option<&'static str> {
    if row["source"] == "platform" {
        Some("Platform API")
    } else if row["platform_fallback"] == true {
        Some("Platform API fallback")
    } else {
        None
    }
}
pub(super) fn model_matches(row: &Value, query: &str, capabilities: &[String]) -> bool {
    let searchable = format!(
        "{} {} {} {}",
        field(row, "id"),
        field(row, "display_name"),
        model_capabilities(row),
        model_platform_label(row).unwrap_or("")
    )
    .to_lowercase();
    searchable.contains(&query.trim().to_lowercase())
        && capabilities.iter().all(|id| {
            row["capabilities"].as_array().is_some_and(|values| {
                values
                    .iter()
                    .any(|v| v.as_str() == Some(id.replace('-', "_").as_str()))
            })
        })
}
pub(super) fn model_rows(value: &Value) -> Vec<&Value> {
    let rows = value["data"].as_array();
    rows.into_iter()
        .flatten()
        .rev()
        .filter(|row| row["source"] != "platform")
        .chain(
            rows.into_iter()
                .flatten()
                .filter(|row| row["source"] == "platform"),
        )
        .collect()
}
fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    if rows.is_empty() {
        return "No entries.\n".into();
    }
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| {
            rows.iter()
                .filter_map(|r| r.get(i))
                .map(|s| s.chars().count())
                .max()
                .unwrap_or(0)
                .max(h.len())
        })
        .collect();
    let line = |row: &[String]| {
        row.iter()
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "{}{}",
                    s,
                    " ".repeat(widths[i].saturating_sub(s.chars().count()))
                )
            })
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_owned()
    };
    std::iter::once(line(
        &headers.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
    ))
    .chain(rows.iter().map(|r| line(r)))
    .collect::<Vec<_>>()
    .join("\n")
        + "\n"
}
pub(super) fn response(kind: &str, v: &Value) -> String {
    match kind {
        "models" => {
            let rows = model_rows(v).into_iter().map(|m| vec![field(m,"id"), crate::catalog::display_name(&field(m,"display_name")), field(&m["exetrouter"],"context_window"), model_capabilities(m), model_platform_label(m).unwrap_or("Codex").into()]).collect::<Vec<_>>();
            format!("Available models\n\n{}\nExport metadata: exr models --json --format <codex-json|opencode-v1-json|opencode-v2-json>", table(&["MODEL","NAME","CONTEXT","CAPABILITIES","ROUTE"], &rows))
        }
        "tokens" => {
            let rows = v.as_array().into_iter().flatten().map(|t| vec![field(t,"id"),field(t,"name"), token_status(t),token_dates(t),match t["fast_mode"].as_bool(){Some(true)=>"Fast: Allow".into(),Some(false)=>"Fast: Block".into(),None=>String::new()},guard_label(t).into()]).collect::<Vec<_>>();
            format!("Your API tokens\n\n{}",table(&["ID","NAME","STATUS","DATES","FAST OVERRIDE","MODEL GUARD"], &rows))
        }
        "token" => format!("Token       {}\nName        {}\nStatus      {}\nModel guard {}\n{}{}\n",field(v,"id"),field(v,"name"),token_status(v),guard_label(v),match v["fast_mode"].as_bool() {Some(true)=>"Fast: Allow\n",Some(false)=>"Fast: Block\n",None=>""},token_dates(v)),
        "model_guard" => format!("Token model guard: {}.\n",guard_label(v)),
        "revoke" => if v["revoked"].as_bool()==Some(true) { "Token revoked.\n".into() } else { "Token was already revoked or does not exist.\n".into() },
        "fast_mode" => format!("Token Fast mode: {}.\n", match v["fast_mode"].as_bool() {Some(true)=>"on",Some(false)=>"off",None=>"inherit"}),
        "token_enabled" => format!("Token {}.\n",if v["enabled"]==true {"enabled"} else {"disabled"}),
        "rename" => "Token label saved.\n".into(),
        "usage" => usage(v),
        "traffic" => crate::traffic::render(v),
        "quota_history" => {
            let rows=v["points"].as_array().into_iter().flatten().map(|p|vec![date(&p["hour"]),field(p,"kind"),percent(&p["used_percent"]),date(&p["observed_at"])]).collect::<Vec<_>>();
            let mut text=format!("Subscription history\n{} → {}\n\n{}",date(&v["from_utc"]),date(&v["to_utc"]),table(&["HOUR","WINDOW","USED","OBSERVED"],&rows));
            if v["platform"].is_object() {
                let rows=v["platform"]["points"].as_array().into_iter().flatten().map(|p|vec![date(&p["from_utc"]),p["usd_nanos"].as_i64().map(|n|crate::money::usd(n as f64/1e9)).unwrap_or_else(||"Unknown".into()),date(&p["observed_at"])]).collect::<Vec<_>>();
                text.push_str(&format!("\nPlatform API costs · daily organization-wide USD (not a remaining balance)\n{}",table(&["DAY","COST","OBSERVED"],&rows)));
            }
            text
        },
        "doctor" => format!("Server       Connected\nRouting      {}\nOAuth        {} active accounts · {} require login\nModels       {} · {}\nGenerations  {} active / {} per user\nWebSockets   {} active / {} per user",routing(v),field(&v["oauth"],"active_accounts"),field(&v["oauth"],"reauth_required_accounts"),field(&v["catalog"],"models"),catalog_status(v),field(&v["limits"]["generations"],"active_for_user"),field(&v["limits"]["generations"],"per_user_limit"),field(&v["limits"]["websockets"],"active_for_user"),field(&v["limits"]["websockets"],"per_user_limit")) + &discovery(v, 13),
        _ => "Request completed.\n".into(),
    }
}
pub(super) fn discovery(v: &Value, width: usize) -> String {
    let source = &v["catalog"]["discovery"];
    if !source.is_object() {
        return String::new();
    }
    let mut revision = field(source, "codex_client_version");
    if source["codex_latest"].is_string()
        && source["codex_latest"] != source["codex_client_version"]
    {
        let latest = field(source, "codex_latest");
        if source["codex_retry_at"].is_i64() {
            revision.push_str(&format!(
                " ({latest} deferred until {})",
                date(&source["codex_retry_at"])
            ));
        } else {
            revision.push_str(&format!(" ({latest} pending validation)"));
        }
    }
    format!(
        "\n{:<width$}Codex {} · {} Platform contracts ({}) · {} prices ({})",
        "Catalog data",
        revision,
        field(source, "platform_contracts"),
        field(source, "platform_status"),
        field(source, "prices"),
        field(source, "prices_status")
    )
}

pub(super) fn routing(v: &Value) -> String {
    if v["configuration_status"] == "configured" {
        return "Ready".into();
    }
    if v["oauth"]["active_accounts"].as_u64() == Some(0) {
        return "No active OAuth accounts".into();
    }
    if v["pool"]["cooldown_accounts"].as_u64().unwrap_or(0) > 0 {
        return "Subscription cooldown; check account limits".into();
    }
    if v["pool"]["backoff_accounts"].as_u64().unwrap_or(0) > 0 {
        return "Upstream retry delay".into();
    }
    if v["catalog"]["status"] == "stale" {
        return "Catalog refresh on next request".into();
    }
    "Setup required; check OAuth and models".into()
}
fn catalog_status(v: &Value) -> String {
    if v["catalog"]["status"] == "stale" {
        "Cached · refreshes on next request".into()
    } else {
        field(&v["catalog"], "status")
    }
}
fn usage(v: &Value) -> String {
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let mut text = format!(
        "Usage · {}\n{} → {}\nLocal time · {}\n\n",
        match v["period"].as_str() {
            Some("day") => "Today".into(),
            Some("24h") => "24 hours".into(),
            Some("7d") => "7 days".into(),
            Some("30d") => "30 days".into(),
            Some("90d") => "90 days".into(),
            Some("week") => "This week".into(),
            Some("month") => "This month".into(),
            _ => field(v, "period"),
        },
        date(&v["from_utc"]),
        date(&v["to_utc"]),
        system_timezone()
    );
    if rows.is_empty() {
        text.push_str("No requests in this period.\n");
    }
    for row in rows {
        text.push_str(&format!(
            "{} · {} requests\n  Input {} · Output {} · Cached {}\n",
            safe(usage_name(&row)),
            field(&row, "requests"),
            field(&row, "input_tokens"),
            field(&row, "output_tokens"),
            field(&row, "cached_input_tokens")
        ));
        text.push_str(&format!(
            "  API equivalent {}{}\n",
            row["estimated_usd"]
                .as_f64()
                .map(crate::money::usd)
                .unwrap_or_else(|| "Unknown".into()),
            if row["unpriced_requests"].as_u64().is_some_and(|n| n > 0) {
                " (partial; unpriced requests excluded)"
            } else {
                ""
            }
        ));
        if row["unknown_usage"].as_i64().unwrap_or(0) > 0 {
            text.push_str(&format!(
                "  {} requests have incomplete token counters\n",
                field(&row, "unknown_usage")
            ));
        }
    }
    let timeline = v["timeline"].as_array().cloned().unwrap_or_default();
    let counts = timeline
        .iter()
        .map(|b| {
            b["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["requests"].as_i64())
                .sum::<i64>()
        })
        .collect::<Vec<_>>();
    if counts.iter().any(|n| *n > 0) {
        text.push_str("\nRequests over time · active intervals\n");
        for (bucket, count) in timeline.iter().zip(counts) {
            if count == 0 {
                continue;
            }
            if bucket["from_utc"]
                .as_i64()
                .is_some_and(|at| at > chrono::Utc::now().timestamp())
            {
                continue;
            }
            let label = bucket["from_utc"]
                .as_i64()
                .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
                .map(|d| {
                    d.with_timezone(&chrono::Local)
                        .format(if v["period"] == "day" {
                            "%H:%M"
                        } else {
                            "%a, %b %-d"
                        })
                        .to_string()
                })
                .unwrap_or_default();
            text.push_str(&format!("{label}: {count} requests\n"));
        }
    }
    text
}
pub(super) fn usage_name(row: &Value) -> &str {
    row["display_name"]
        .as_str()
        .or_else(|| row["name"].as_str())
        .unwrap_or("—")
}
pub(super) fn terminal(text: &str) -> String {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal()
        || std::env::var_os("NO_COLOR").is_some()
        || std::env::var("TERM").is_ok_and(|s| s == "dumb")
    {
        return text.into();
    }
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let code = if i == 0 {
                "1;36"
            } else if line.contains("stale") || line.contains("expired") {
                "33"
            } else if line.contains("Ready") || line.contains("Connected") {
                "32"
            } else {
                "0"
            };
            format!("\x1b[{code}m{line}\x1b[0m")
        })
        .collect::<Vec<_>>()
        .join("\n")
}
pub(super) fn token_status(v: &Value) -> String {
    if !v["revoked_at"].is_null() {
        "revoked"
    } else if v["expires_at"]
        .as_i64()
        .is_some_and(|at| at <= chrono::Utc::now().timestamp())
    {
        "expired"
    } else if v["disabled"] == true {
        "disabled"
    } else {
        "active"
    }
    .into()
}
pub(super) fn window_label(w: &Value) -> String {
    match w["window_minutes"].as_i64() {
        Some(10080) => "Weekly".into(),
        Some(480) => "8-hour".into(),
        Some(n) if n > 0 && n % 60 == 0 => format!("{}-hour", n / 60),
        Some(n) if n > 0 => format!("{n}-minute"),
        _ => format!("{} (duration unknown)", field(w, "kind")),
    }
}
pub(super) fn visible_windows(quota: &Value) -> Vec<Value> {
    quota["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["window_minutes"].as_i64().is_some_and(|n| n > 0))
        .cloned()
        .collect()
}
pub(super) fn image_pause(account: &Value) -> Option<String> {
    let pause = &account["image_pause"];
    let until = pause["retry_at"].as_i64()?;
    if until <= chrono::Utc::now().timestamp() {
        return None;
    }
    let reason = match pause["kind"].as_str()? {
        "quota" => "cooldown",
        "backoff" => "backoff",
        _ => return None,
    };
    Some(format!("Image {reason} until {}", date(&pause["retry_at"])))
}

pub(super) fn limits(v: &Value) -> String {
    let mut accounts = v["quota_accounts"].as_array().cloned().unwrap_or_default();
    // Older single-account servers only expose quota.
    if accounts.is_empty() && v["quota"].is_object() {
        accounts.push(serde_json::json!({"label":"Email unavailable","quota":v["quota"]}));
    }
    let mut text = String::from("Upstream subscription limits\n\n");
    if accounts.is_empty() {
        text.push_str("No account quota observations available.\n");
    }
    for account in &accounts {
        text.push_str(&format!("{}\n", field(account, "label")));
        for line in subscription(&account["subscription"]).lines() {
            text.push_str(&format!("  {line}\n"));
        }
        if account["platform"].is_object() {
            for line in crate::platform::render(&account["platform"]).lines() {
                text.push_str(&format!("  {line}\n"));
            }
        }
        if account["preference"].is_object() {
            let routing = account_routing(account);
            if !routing.is_empty() {
                text.push_str(&format!("  Routing: {routing}\n"));
            }
        }
        if best_account(account, chrono::Utc::now().timestamp()) {
            text.push_str("  Best candidate for new dialogs (model and affinity may differ)\n");
        }
        if let Some(count) = account["clients"]["count"].as_u64() {
            text.push_str(&format!(
                "  Clients: {count} recently active tokens (yours)\n"
            ));
        }
        let q = &account["quota"];
        let windows = visible_windows(q);
        if windows.is_empty() {
            text.push_str(&format!("  Limits not reported · {}\n", field(q, "status")));
        }
        for w in &windows {
            text.push_str(&format!(
                "  {:8} {} remaining · {} used · {}\n",
                window_label(w),
                percent(&w["remaining_percent"]),
                percent(&w["used_percent"]),
                field(w, "status")
            ));
            text.push_str(&format!(
                "           Resets:   {}\n           Observed: {}\n",
                date(&w["reset_at"]),
                date(&w["observed_at"])
            ));
            let now = chrono::Utc::now().timestamp();
            if let Some(f) = super::quota_forecast::historical(account, w, now) {
                for label in [
                    f.current_label(now)
                        .or_else(|| f.status_label(now).map(str::to_owned)),
                    f.usual_label(now),
                    f.warning_label(now),
                ]
                .into_iter()
                .flatten()
                {
                    text.push_str(&format!("           {label}\n"));
                }
            }
        }
        if let Some(until) = q["cooldown_until"].as_i64() {
            text.push_str(&format!(
                "  Cooldown until {} · {}\n",
                date(&Value::from(until)),
                field(q, "cooldown_source")
            ));
        }
        if let Some(line) = image_pause(account) {
            text.push_str(&format!("  {line}\n"));
        }
        if let Some(line) = chatgpt_credits(account, chrono::Utc::now().timestamp()) {
            text.push_str(&format!("  {line}\n"));
        }
        text.push_str(&format!("  {}\n", reset_credits(account)));
        if let Some(activation) = weekly_activation(account) {
            text.push_str(&format!("  {activation}\n"));
        }
        if let Some(error) = account["refresh_error"].as_str() {
            text.push_str(&format!("  {}\n", safe(error)));
        }
        text.push('\n');
    }
    text.push_str("Only windows with a reported duration appear. Stale/reset-elapsed values are historical.\nLive limits may activate an unused weekly window with one minimal gpt-5.6-sol request.\nExpiring reset credits are managed automatically by the running API.");
    text
}
pub(super) fn weekly_activation(account: &Value) -> Option<String> {
    let status = match account["weekly_activation"].as_str()? {
        "completed" => return None,
        "pending" => "pending",
        "incomplete" => "incomplete",
        "rejected" => "rejected",
        _ => "outcome unknown",
    };
    Some(format!("Weekly activation: {status} · gpt-5.6-sol"))
}
pub(super) fn chatgpt_credits(account: &Value, now: i64) -> Option<String> {
    let c = &account["quota"]["chatgpt_credits"];
    let at = c["observed_at"].as_i64()?;
    let balance = if c["unlimited"] == true {
        "unlimited".into()
    } else if let Some(n) = c["balance"].as_f64() {
        n.to_string()
    } else if c["has_credits"] == true {
        "available".into()
    } else {
        "unavailable".into()
    };
    let note = if account["refresh_error"].is_string() || !crate::routing::fresh(at, now) {
        " · historical"
    } else if c["spend_blocked"] == true {
        " · spending limit reached"
    } else {
        ""
    };
    Some(format!("ChatGPT Credits: {balance}{note}"))
}
pub(super) fn reset_credits(account: &Value) -> String {
    let credits = &account["reset_credits"];
    let Some(count) = credits["available_count"].as_i64() else {
        return "Reset credits: unavailable".into();
    };
    let mut text = format!("Reset credits: {count} available");
    if let Some(expiry) = credits["credits"]
        .as_array()
        .and_then(|v| v.first())
        .and_then(|c| c["expires_at"].as_i64())
    {
        text.push_str(&format!(" · next expires {}", date(&Value::from(expiry))));
    }
    if account["refresh_error"].is_string()
        || credits["observed_at"]
            .as_i64()
            .is_some_and(|at| chrono::Utc::now().timestamp().saturating_sub(at) > 60)
    {
        text.push_str(" · historical");
    }
    text
}
pub(super) fn account_routing(account: &Value) -> String {
    let reason = match account["routing"]["reason"].as_str() {
        Some("reset_expiring" | "weekly_reset_soon")
            if account["preference"]["enabled"].as_bool() == Some(false) =>
        {
            ""
        }
        Some("reset_expiring") => "Priority · reset expiring",
        Some("weekly_reset_soon") => "Priority · weekly reset soon",
        Some("short_window_first" | "reserve") => "",
        _ => "Automatic · metadata unknown",
    };
    let status = account["automatic_reset"]["status"]
        .as_str()
        .unwrap_or("idle");
    if status == "idle" {
        reason.into()
    } else if reason.is_empty() {
        format!("auto reset: {}", safe(status))
    } else {
        format!("{reason} · auto reset: {}", safe(status))
    }
}

pub(super) fn best_account(account: &Value, now: i64) -> bool {
    account["routing"]["best"] == true
        && account["preference"]["enabled"] != false
        && routing_current(account, now)
}

fn routing_current(account: &Value, now: i64) -> bool {
    account["routing"]["observed_at"]
        .as_i64()
        .is_some_and(|at| crate::routing::fresh(at, now))
        && account["routing"]["valid_until"]
            .as_i64()
            .is_none_or(|at| now < at)
}

pub(super) fn guard_status(model: &Value, now: i64) -> Option<String> {
    let left = model["expires_at"].as_i64()?.saturating_sub(now);
    Some(match model["status"].as_str()? {
        "downgraded" if left > 0 => format!("Downgraded · {}m", (left + 59) / 60),
        "downgraded" => "Downgraded · recheck due".into(),
        "recovering" if left > 0 => "Recovering".into(),
        "recovering" => "Downgraded · refresh".into(),
        _ if left <= 0 => return None,
        "checking" => "Checking".into(),
        "inconclusive" => "Inconclusive".into(),
        "verified" => "Verified".into(),
        _ => return None,
    })
}

pub(super) fn account_details(account: &Value, now: i64) -> String {
    let mut text = String::new();
    if let Some(credits) = chatgpt_credits(account, now) {
        text.push_str(&format!("{credits}\n\n"));
    }
    let billing = &account["subscription"];
    if billing.is_object() {
        let price = billing["plan_usd"].as_u64().map_or_else(
            || "Unknown".into(),
            |price| format!("{}/month", crate::money::usd(price as f64)),
        );
        let day = billing["billing_day"]
            .as_u64()
            .map_or_else(|| "Unknown".into(), |day| format!("{day} of every month"));
        text.push_str(&format!(
            "Subscription & billing\nSubscription price: {price}\nBilling day: {day}\n\n"
        ));
    }
    let guard = &account["model_guard"];
    let mut details = String::new();
    for m in guard["models"].as_array().into_iter().flatten() {
        let Some(status) = guard_status(m, now) else {
            continue;
        };
        let name = safe(m["model"].as_str().unwrap_or("Unknown"));
        let route = if m["platform"] == true {
            "Platform"
        } else {
            "Codex"
        };
        details.push_str(&format!("{name} · {route} · {status}\n"));
        if let (Some(predicted), Some(confidence)) =
            (m["predicted_model"].as_str(), m["confidence"].as_f64())
        {
            details.push_str(&format!(
                "Detected: {} · {:.2}%\n",
                safe(predicted),
                confidence * 100.0
            ));
        }
        let when = if m["status"] == "checking" {
            "Started"
        } else {
            "Observed"
        };
        details.push_str(&format!("{when}: {}\n", date(&m["observed_at"])));
        if m["status"] == "downgraded" || m["status"] == "recovering" {
            details.push_str(&format!(
                "Investigated: {} · Verified: {}\nTerminated: {} · Inconclusive: {}\n",
                m["investigated"], m["verified"], m["terminated"], m["inconclusive"]
            ));
        }
    }
    if !details.is_empty() {
        text.push_str(&format!("Model guard\n{details}"));
        if let (Some(spent), Some(limit)) = (
            guard["spent_percent"].as_f64(),
            guard["budget_percent"].as_f64(),
        ) {
            text.push_str(&format!(
                "Estimated weekly probes: {spent:.2}% / {limit:.2}%\n"
            ));
        }
        text.push('\n');
    }
    let Some(count) = account["clients"]["count"].as_u64() else {
        text.push_str("Client activity unavailable on this server.");
        return text;
    };
    let scope = if account["clients"]["scope"] == "server" {
        "All users"
    } else {
        "Your tokens"
    };
    text.push_str(&format!("Clients · {count} · {scope}\n"));
    if account["clients"]["observed_at"]
        .as_i64()
        .is_some_and(|at| !crate::routing::fresh(at, now))
    {
        text.push_str("Historical activity snapshot\n");
    }
    if count == 0 {
        text.push_str("No recent inference requests.\n");
    }
    for client in account["clients"]["rows"].as_array().into_iter().flatten() {
        let name = safe(client["name"].as_str().unwrap_or("Label unavailable"));
        let id = safe(client["id"].as_str().unwrap_or("Unknown token"));
        let id = if id.len() > 20 {
            format!(
                "{}…{}",
                id.chars().take(10).collect::<String>(),
                id.chars()
                    .rev()
                    .take(4)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            )
        } else {
            id
        };
        let running = client["in_flight"].as_u64().unwrap_or(0);
        text.push_str(&format!("\n{name} · {id}"));
        if running > 0 {
            text.push_str(&format!(" · {running} running"));
        }
        let age = client["last_request_at"]
            .as_i64()
            .and_then(|at| now.checked_sub(at).filter(|age| *age >= 0))
            .map(|seconds| match seconds {
                0..60 => format!("{seconds}s ago"),
                60..3600 => format!("{}m ago", seconds / 60),
                3600..86400 => format!("{}h ago", seconds / 3600),
                _ => format!("{}d ago", seconds / 86400),
            })
            .unwrap_or_else(|| "Unknown".into());
        let observed = &client["last_request_at"];
        if observed.is_i64() {
            text.push_str(&format!("\nLast request: {age} · {}\n", date(observed)));
        } else {
            text.push_str("\nLast request: Unknown\n");
        }
    }
    if account["clients"]["truncated"] == true {
        text.push_str("\nShowing at most 128 tokens, running requests first.\n");
    }
    text
}

pub(super) fn accounts(value: &Value) -> String {
    if let Some(rows) = value.as_array() {
        if rows.is_empty() {
            return "No local accounts. Open Settings and choose Add account.".into();
        }
        return rows
            .iter()
            .map(|row| {
                format!(
                    "{} (ID {}) - {}",
                    field(row, "email"),
                    field(row, "id"),
                    field(row, "state")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if value["disabled"] == true {
        "Account disabled.".into()
    } else if value["account_id"].is_number() {
        format!("Account {} signed in.", field(value, "account_id"))
    } else {
        "Account unchanged.".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn usage_shows_labels_without_merging_identically_named_tokens() {
        let report = serde_json::json!({"period":"day","rows":[
            {"name":"tok_first","display_name":"Laptop","requests":3,"input_tokens":10,"output_tokens":2},
            {"name":"tok_second","display_name":"Laptop","requests":7,"input_tokens":null,"output_tokens":null}
        ]});
        let text = response("usage", &report);
        assert!(text.contains("Laptop · 3 requests"));
        assert!(text.contains("Laptop · 7 requests"));
        assert!(!text.contains("tok_"));
    }
    #[test]
    fn model_display_reverses_the_catalog_order() {
        let value = serde_json::json!({"data":[{"id":"first"},{"id":"second"},{"id":"last"}]});
        let text = response("models", &value);
        assert!(text.find("last").unwrap() < text.find("second").unwrap());
        assert!(text.find("second").unwrap() < text.find("first").unwrap());
    }
    #[test]
    fn chatgpt_credits_keep_unknown_balances_and_reset_counts_distinct() {
        let mut row = serde_json::json!({"quota":{"chatgpt_credits":{
            "has_credits":true,"unlimited":false,"observed_at":1000
        }}, "reset_credits":{"available_count":2}});
        assert_eq!(
            chatgpt_credits(&row, 1000).unwrap(),
            "ChatGPT Credits: available"
        );
        assert_eq!(reset_credits(&row), "Reset credits: 2 available");
        row["quota"]["chatgpt_credits"]["balance"] = serde_json::json!(12.50);
        assert_eq!(
            chatgpt_credits(&row, 1060).unwrap(),
            "ChatGPT Credits: 12.5 · historical"
        );
        row["quota"]["chatgpt_credits"]["spend_blocked"] = true.into();
        assert!(
            account_details(&row, 1000).contains("ChatGPT Credits: 12.5 · spending limit reached")
        );
    }

    #[test]
    fn quota_labels_use_actual_durations_and_preserve_unknown_and_stale() {
        let data = serde_json::json!({"quota_accounts":[{"label":"Account 1","quota":{"windows":[{"kind":"primary","window_minutes":480,"used_percent":12.5,"remaining_percent":87.5,"status":"stale"},{"kind":"secondary","window_minutes":10080,"used_percent":50,"remaining_percent":50,"status":"current"},{"kind":"primary","window_minutes":300,"status":"reset_elapsed"}]}}]});
        let text = limits(&data);
        assert!(text.contains("8-hour"));
        assert!(text.contains("Weekly"));
        assert!(text.contains("5-hour"));
        assert!(text.contains("87.5%"));
        assert!(text.contains("stale"));
        assert!(text.contains("reset_elapsed"));
        assert!(!limits(&serde_json::json!({})).contains("8-hour"));
    }
    #[test]
    fn quota_hides_unknown_windows_and_formats_whole_percentages() {
        let data = serde_json::json!({"quota_accounts":[{"label":"Account 1","quota":{"windows":[{"kind":"primary","window_minutes":10080,"used_percent":2,"remaining_percent":98,"status":"stale"},{"kind":"secondary","window_minutes":null,"remaining_percent":100}]}}]});
        let text = limits(&data);
        assert!(text.contains("98%"));
        assert!(!text.contains("98.0%"));
        assert!(text.contains("Weekly"));
        assert!(!text.contains("secondary"));
        assert!(!text.contains("100%"));
        // Filtering is presentation-only; structured observations remain intact.
        assert_eq!(
            data["quota_accounts"][0]["quota"]["windows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let status = serde_json::json!({"configuration_status":"needs_attention","oauth":{"active_accounts":2},"catalog":{"status":"stale"}});
        let overview = response("doctor", &status);
        assert!(overview.contains("Connected"));
        assert!(overview.contains("refresh on next request"));
        assert!(!overview.contains("needs_attention"));
    }
    #[test]
    fn human_output_is_not_json_and_cannot_inject_terminal_controls() {
        let text = response(
            "tokens",
            &serde_json::json!([{"id":"tok_1","name":"evil\u{1b}[2J\nname","expires_at":9999999999i64,"revoked_at":null}]),
        );
        assert!(text.contains("Your API tokens"));
        assert!(text.contains("tok_1"));
        assert!(!text.contains('\u{1b}'));
        assert!(!text.starts_with('['));
    }
}
