mod account_details;
mod clipboard;
mod config;
mod desktop;
mod privacy;
mod quota_forecast;
mod render;
mod tui;
use crate::{ControlRequest, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::Value;
use std::{
    fs,
    io::{self, IsTerminal},
    os::unix::fs::PermissionsExt,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

#[derive(Parser)]
#[command(
    name = "exr",
    version,
    about = "Use ExetRouter locally or over SSH. Run without a command to open the dashboard."
)]
struct Args {
    /// Use local accounts and an embedded API, without SSH or a remote server.
    #[arg(long, global = true)]
    standalone: bool,
    /// Saved operation mode.
    #[arg(long, global = true, value_enum)]
    mode: Option<config::Mode>,
    /// Private standalone data directory.
    #[arg(long, global = true)]
    state_dir: Option<String>,
    /// Standalone API listen address (loopback only).
    #[arg(long, global = true)]
    listen: Option<std::net::SocketAddr>,
    /// SSH server (saved by configure; default: localhost).
    #[arg(long, global = true)]
    host: Option<String>,
    /// SSH port (default: 2222).
    #[arg(long, global = true)]
    port: Option<u16>,
    /// SSH username (default: routercli).
    #[arg(long, global = true)]
    ssh_user: Option<String>,
    /// Private key path; configure once to save it.
    #[arg(long, global = true)]
    identity: Option<String>,
    /// Public HTTP API URL to save with configure; SSH host and API host may differ.
    #[arg(long, global = true)]
    api_url: Option<String>,
    /// Configuration file (default: $XDG_CONFIG_HOME/exr/config.json).
    #[arg(long, global = true)]
    config: Option<std::path::PathBuf>,
    /// Structured output for scripts; disabled for secret issuance.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<CommandLine>,
}

#[derive(Subcommand)]
enum CommandLine {
    /// Private, bounded stdio bridge for the desktop dashboard (no secret output).
    #[command(hide = true)]
    Desktop,
    /// Check for or install the latest published release.
    Update {
        #[arg(long)]
        check: bool,
    },
    /// Save standalone or remote connection settings once.
    Configure,
    /// Run the standalone API until Ctrl-C, without opening the dashboard.
    Serve,
    /// Manage local OAuth accounts in standalone mode.
    Account {
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Open the interactive dashboard (also the default command).
    Tui,
    /// Show upstream subscription windows for each account.
    #[command(alias = "quota")]
    Limits,
    /// Show your inference payload and upstream transport bytes.
    Traffic {
        #[arg(long,default_value="24h",value_parser=["1h","24h","7d","30d"])]
        since: String,
        #[arg(long,default_value="transport",value_parser=["user","token","account","model","session","transport","mode","reason","application","compression","status"])]
        by: String,
    },
    /// Show usage totals for calendar periods or rolling 24h/7d/30d/90d windows.
    Usage {
        #[arg(long, default_value = "day", value_parser = ["day", "24h", "week", "month", "7d", "30d", "90d"])]
        period: String,
        #[arg(long, value_parser = ["user", "model", "token"])]
        by: Option<String>,
        /// Exclusive Unix end timestamp for an earlier rolling window.
        #[arg(long)]
        before: Option<i64>,
    },
    /// Read recorded subscription history without refreshing upstream.
    QuotaHistory {
        account: i64,
        #[arg(long, default_value = "7d", value_parser = ["24h", "7d", "30d", "90d"])]
        period: String,
        #[arg(long)]
        before: Option<i64>,
    },
    /// List models, or export client metadata with --json.
    Models {
        /// Filter names and IDs without changing the technical model IDs.
        #[arg(long)]
        search: Option<String>,
        /// Require each selected capability (repeat to match all).
        #[arg(long = "capability", value_parser = ["reasoning", "tools", "image-input", "image-generation", "image-editing", "embeddings"])]
        capabilities: Vec<String>,
        #[arg(long, value_enum)]
        format: Option<ModelFormat>,
        /// Override the configured API URL for this OpenCode export.
        #[arg(long)]
        base_url: Option<String>,
        /// Select an exported OpenCode model, for example exetrouter/gpt-5.6-sol.
        #[arg(long)]
        model: Option<String>,
    },
    /// Inspect stored configuration without making upstream requests.
    Doctor,
    /// Manage your API tokens (defaults to list).
    #[command(visible_alias = "tokens")]
    Token {
        #[command(subcommand)]
        command: Option<TokenCommand>,
    },
}

#[derive(Subcommand)]
enum AccountCommand {
    /// Provision Platform credentials locally (standalone owner only).
    Platform {
        #[command(subcommand)]
        command: crate::platform::Command,
    },
    /// Store subscription billing metadata (standalone owner only).
    Subscription {
        id: i64,
        #[command(flatten)]
        patch: crate::subscription::Patch,
    },
    /// List local accounts by email and state, without credentials.
    List,
    /// Sign in through a browser device-code flow.
    Add,
    /// Reauthorize the same account through a browser.
    Reauth { id: i64 },
    /// Spend one reset credit with interactive confirmation (standalone only).
    Reset {
        /// Positive local account ID or exact account email.
        account: String,
    },
    /// Disable a local OAuth account; retain credentials for reauthorization.
    Disable {
        id: i64,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ModelFormat {
    #[value(name = "openai-json")]
    Openai,
    #[value(name = "codex-json")]
    Codex,
    #[value(name = "opencode-v1-json")]
    OpencodeV1,
    #[value(name = "opencode-v2-json")]
    OpencodeV2,
}

#[derive(Subcommand)]
enum TokenCommand {
    /// Issue a token and copy its secret to the clipboard (interactive terminal only).
    Create {
        #[arg(long)]
        name: String,
        #[arg(long, default_value_t = 90, value_parser = clap::value_parser!(i64).range(1..=365))]
        expires_days: i64,
    },
    /// List metadata for your tokens.
    List,
    /// Inspect one token without revealing its secret.
    Show { id: String },
    /// Rename a token's encrypted label without changing its secret.
    Rename { id: String, name: String },
    /// Set Fast mode for this token (on, off, or inherit the server setting).
    FastMode { id: String, mode: String },
    /// Set verification (on/off/inherit). Checks consume quota and can terminate sessions.
    ModelGuard {
        id: String,
        #[arg(value_parser=["on","off","inherit"])]
        setting: String,
    },
    /// Temporarily disable a token without changing its secret.
    Disable { id: String },
    /// Re-enable a temporarily disabled token with the same secret.
    Enable { id: String },
    /// Replace a token; the old secret stops working immediately.
    Rotate { id: String },
    /// Disable a token, with confirmation unless --yes is supplied.
    Revoke {
        id: String,
        #[arg(long)]
        yes: bool,
    },
}

pub async fn main() {
    if let Err(err) = run().await {
        eprintln!("exr: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let mut options = Args::parse();
    if let Some(CommandLine::Update { check }) = options.command {
        return crate::update::command("exr", check, options.json).await;
    }
    if let Some(CommandLine::Token { command }) = &mut options.command {
        if command.is_none() {
            *command = Some(TokenCommand::List);
        }
    }
    let mut connection = config::load(&options)?;
    if matches!(options.command, Some(CommandLine::Desktop)) {
        return desktop::run(connection, config::path(&options)?).await;
    }
    if matches!(options.command, Some(CommandLine::Configure)) {
        config::configure(&options, &mut connection)?;
        return Ok(());
    }
    if let Some(CommandLine::Account {
        command: AccountCommand::Reset { account },
    }) = &options.command
    {
        if connection.mode != config::Mode::Standalone {
            return Err("Account reset requires standalone mode. Server operators use exrd admin oauth reset on the server host.".into());
        }
        crate::reset::require_terminal(options.json)?;
        connection.validate()?;
        let upstream =
            crate::local::reset_upstream(std::path::Path::new(&connection.state_dir)).await?;
        return crate::reset::command(&upstream, account).await;
    }
    let dashboard = matches!(options.command, None | Some(CommandLine::Tui));
    if dashboard && connection.validate().is_err() {
        if options.json {
            return Err("--json requires a command; run exr interactively to configure".into());
        }
        tui::setup(&mut connection, &config::path(&options)?).await?;
    }
    connection.validate()?;
    let config_path = if dashboard {
        config::path(&options)?
    } else {
        std::path::PathBuf::new()
    };
    if connection.mode == config::Mode::Standalone {
        connection.local = Some(
            connection
                .open_local(dashboard || matches!(options.command, Some(CommandLine::Serve)))
                .await?,
        );
    }
    let args = Session {
        connection,
        json: options.json,
        command: options.command.unwrap_or(CommandLine::Tui),
    };
    let local = args.connection.local.clone();
    let result = run_session(&args, &config_path).await;
    if let Some(local) = local {
        local.stop().await?;
    }
    result
}
async fn run_session(args: &Session, config_path: &std::path::Path) -> Result<()> {
    if matches!(args.command, CommandLine::Serve) {
        let local = args
            .connection
            .local
            .as_ref()
            .ok_or("serve requires standalone mode; run exr configure --standalone")?;
        println!(
            "Standalone API running at http://{}/v1\nKeep this process running. Ctrl-C stops it.",
            local.address
        );
        if local.attached {
            return Err("Standalone API is already running; open exr to manage it".into());
        }
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {result=tokio::signal::ctrl_c()=>result?,_=terminate.recv()=>{}}
        return Ok(());
    }
    if let CommandLine::Account { command } = &args.command {
        let local = args.connection.local.as_ref().ok_or(
            "Account management belongs to standalone mode. Server operators use exrd admin oauth.",
        )?;
        let value = match command {
            AccountCommand::Reset { .. } => unreachable!("handled before starting local state"),
            AccountCommand::Platform { command } => {
                crate::platform::command(&local.db, local.vault.clone(), command).await?
            }
            AccountCommand::Subscription { id, patch } => {
                let id = *id;
                let patch = patch.clone();
                serde_json::to_value(
                    local
                        .db
                        .call(move |conn| crate::subscription::set(conn, id, &patch))
                        .await?,
                )?
            }
            AccountCommand::Disable { id, yes } => {
                if !yes {
                    config::confirm(
                        "Disable this local OAuth account? Reauthorize it to enable it again.",
                    )?;
                }
                local.disable(*id).await?
            }
            AccountCommand::List => local.accounts().await?,
            AccountCommand::Add | AccountCommand::Reauth { .. } => {
                if args.json || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                    return Err(
                        "OAuth login requires an interactive terminal; --json is disabled".into(),
                    );
                }
                let code = local.begin_login().await?;
                println!(
                    "Open {}\nEnter this one-time code: {}",
                    code.verification_url, code.user_code
                );
                local
                    .finish_login(
                        code,
                        match command {
                            AccountCommand::Reauth { id } => Some(*id),
                            _ => None,
                        },
                    )
                    .await?
            }
        };
        if args.json {
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            println!(
                "{}",
                if matches!(command, AccountCommand::Platform { .. }) {
                    crate::platform::render(&value)
                } else if matches!(command, AccountCommand::Subscription { .. }) {
                    render::subscription(&value)
                } else {
                    render::accounts(&value)
                }
            );
        }
        return Ok(());
    }
    if matches!(args.command, CommandLine::Tui) {
        if args.json {
            return Err(
                "--json requires a command such as doctor, tokens, models, usage or limits".into(),
            );
        }
        return tui::run(args, config_path).await;
    }
    if let CommandLine::Limits = &args.command {
        let value = ssh_request(args, ControlRequest::Limits).await?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &value.get("quota_accounts").cloned().unwrap_or_else(|| {
                        if value["quota"].is_object() {
                            serde_json::json!([{"label":"Account 1","quota":value["quota"]}])
                        } else {
                            serde_json::json!([])
                        }
                    })
                )?
            );
        } else {
            println!("{}", render::limits(&value));
        }
        return Ok(());
    }
    if let CommandLine::Models {
        format,
        base_url,
        model,
        ..
    } = &args.command
    {
        if !args.json && format.is_some() {
            return Err(
                "model exports require --json (for example: exr models --json --format codex-json)"
                    .into(),
            );
        }
        let opencode = matches!(
            format,
            Some(ModelFormat::OpencodeV1 | ModelFormat::OpencodeV2)
        );
        if opencode {
            if let Some(url) = base_url {
                config::normalize_api_url(url)?;
            } else {
                args.connection.api_base_url()?;
            }
        } else if base_url.is_some() || model.is_some() {
            return Err(
                "--base-url and --model are only supported with an OpenCode export format".into(),
            );
        }
    }
    if matches!(args.command, CommandLine::Doctor) {
        return doctor(args).await;
    }
    let reveals_secret = matches!(
        &args.command,
        CommandLine::Token {
            command: Some(TokenCommand::Create { .. } | TokenCommand::Rotate { .. })
        }
    );
    if reveals_secret && (!io::stdin().is_terminal() || !io::stdout().is_terminal()) {
        return Err("token creation and rotation require an interactive terminal".into());
    }
    if reveals_secret && args.json {
        return Err("--json is disabled when issuing a secret".into());
    }
    // Check support before issuing or rotating; never expose a fallback secret.
    let clipboard = if reveals_secret {
        Some(clipboard::Clipboard::detect()?)
    } else {
        None
    };
    let request = match &args.command {
        CommandLine::Traffic { since, by } => ControlRequest::Traffic {
            since: since.clone(),
            by: by.clone(),
        },
        CommandLine::Usage { period, by, before } => {
            if before.is_some() || matches!(period.as_str(), "7d" | "30d" | "90d") {
                if !matches!(period.as_str(), "24h" | "7d" | "30d" | "90d") {
                    return Err("--before requires a rolling period".into());
                }
                ControlRequest::UsageRange {
                    period: period.clone(),
                    by: by.clone(),
                    timezone: Some(render::system_timezone()),
                    before: *before,
                }
            } else {
                ControlRequest::Usage {
                    period: period.clone(),
                    by: by.clone(),
                    timezone: Some(render::system_timezone()),
                }
            }
        }
        CommandLine::QuotaHistory {
            account,
            period,
            before,
        } => ControlRequest::QuotaHistory {
            account: *account,
            period: period.clone(),
            before: *before,
        },
        CommandLine::Models { .. } => ControlRequest::Models,
        CommandLine::Update { .. }
        | CommandLine::Desktop
        | CommandLine::Doctor
        | CommandLine::Limits
        | CommandLine::Configure
        | CommandLine::Serve
        | CommandLine::Account { .. }
        | CommandLine::Tui => {
            unreachable!("handled above")
        }
        CommandLine::Token { command } => match command.as_ref().expect("normalized token command")
        {
            TokenCommand::Create { name, expires_days } => ControlRequest::TokenCreate {
                name: name.clone(),
                expires_days: Some(*expires_days),
            },
            TokenCommand::List => ControlRequest::TokenList,
            TokenCommand::Show { id } => ControlRequest::TokenShow { id: id.clone() },
            TokenCommand::Rename { id, name } => ControlRequest::TokenRename {
                id: id.clone(),
                name: name.clone(),
            },
            TokenCommand::ModelGuard { id, setting } => ControlRequest::TokenModelGuard {
                id: id.clone(),
                enabled: match setting.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    "inherit" => None,
                    _ => return Err("Model guard must be on, off, or inherit".into()),
                },
            },
            TokenCommand::FastMode { id, mode } => ControlRequest::TokenFastMode {
                id: id.clone(),
                enabled: match mode.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    "inherit" => None,
                    _ => return Err("Fast mode must be on, off, or inherit".into()),
                },
            },
            TokenCommand::Disable { id } => ControlRequest::TokenSetEnabled {
                id: id.clone(),
                enabled: false,
            },
            TokenCommand::Enable { id } => ControlRequest::TokenSetEnabled {
                id: id.clone(),
                enabled: true,
            },
            TokenCommand::Rotate { id } => ControlRequest::TokenRotate { id: id.clone() },
            TokenCommand::Revoke { id, yes } => {
                if !yes {
                    config::confirm(&format!("Revoke token {id}?"))?;
                }
                ControlRequest::TokenRevoke { id: id.clone() }
            }
        },
    };
    let mut result = ssh_request(args, request).await?;
    if let CommandLine::Models {
        format,
        base_url,
        model,
        search,
        capabilities,
    } = &args.command
    {
        if let Some(rows) = result["data"].as_array_mut() {
            for meta in rows.iter_mut().filter_map(|row| row.get_mut("exetrouter")) {
                crate::catalog::filter_efforts(meta);
            }
            rows.retain(|row| {
                render::model_matches(row, search.as_deref().unwrap_or(""), capabilities)
            });
        }
        let format = format.unwrap_or(ModelFormat::Openai);
        if !matches!(format, ModelFormat::Openai) {
            let models: Vec<crate::catalog::Model> = serde_json::from_value(result["data"].clone())
                .map_err(|_| "invalid model metadata reply")?;
            result = match format {
                ModelFormat::Codex => crate::catalog::codex(&models)?,
                ModelFormat::OpencodeV1 => crate::catalog::opencode_v1(&models)?,
                ModelFormat::OpencodeV2 => crate::catalog::opencode_v2(&models)?,
                ModelFormat::Openai => unreachable!(),
            };
            if matches!(format, ModelFormat::OpencodeV1 | ModelFormat::OpencodeV2) {
                let url = base_url
                    .as_deref()
                    .map(config::normalize_api_url)
                    .unwrap_or_else(|| args.connection.api_base_url())?;
                match format {
                    ModelFormat::OpencodeV1 => {
                        result["provider"]["exetrouter"]["options"]["baseURL"] =
                            serde_json::json!(url)
                    }
                    ModelFormat::OpencodeV2 => {
                        result["providers"]["exetrouter"]["settings"]["baseURL"] =
                            serde_json::json!(url)
                    }
                    _ => unreachable!(),
                }
                if let Some(id) = model {
                    let id = id.strip_prefix("exetrouter/").unwrap_or(id);
                    if !models.iter().any(|model| model.id == id) {
                        return Err(
                            "selected model is not available in the router catalog; run exr models"
                                .into(),
                        );
                    }
                    result["model"] = match format {
                        ModelFormat::OpencodeV1 => serde_json::json!(format!("exetrouter/{id}")),
                        ModelFormat::OpencodeV2 => {
                            serde_json::json!({"providerID":"exetrouter","model":id})
                        }
                        _ => unreachable!(),
                    };
                }
            }
        }
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else if reveals_secret {
        let token = result.get("token").ok_or("missing token")?;
        let id = token
            .get("id")
            .and_then(Value::as_str)
            .ok_or("missing ID")?;
        let secret = result
            .get("secret")
            .and_then(Value::as_str)
            .ok_or("missing secret")?;
        clipboard.as_ref().ok_or("missing clipboard")?.copy(secret).await
            .map_err(|_| format!("Token {id} was issued, but clipboard copy failed. Rotate that token to try again."))?;
        println!("Token: {id}\nSecret copied to clipboard. Paste it into your service or password manager.");
    } else {
        println!(
            "{}",
            render::terminal(&render::response(&request_kind(&args.command), &result))
        );
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct SetupInterrupted;
impl std::fmt::Display for SetupInterrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Setup cancelled; no settings saved")
    }
}
impl std::error::Error for SetupInterrupted {}

async fn ssh_request(args: &Session, request: ControlRequest) -> Result<Value> {
    privacy::request(args, request).await
}

async fn raw_request(args: &Session, request: ControlRequest) -> Result<Value> {
    if let Some(local) = &args.connection.local {
        return local.request(request).await;
    }
    remote_request(&args.connection, request, false).await
}

fn ssh_command(connection: &config::Connection, interactive: bool) -> Command {
    let destination = format!("{}@{}", connection.ssh_user, connection.host);
    let mut ssh = Command::new("ssh");
    ssh.args([
        "-T",
        "-p",
        &connection.port.to_string(),
        "-o",
        if interactive {
            "BatchMode=no"
        } else {
            "BatchMode=yes"
        },
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        if interactive {
            "StrictHostKeyChecking=ask"
        } else {
            "StrictHostKeyChecking=yes"
        },
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=10",
        "-o",
        "ServerAliveCountMax=2",
        "-o",
        "IdentitiesOnly=yes",
        "-i",
        &connection.identity,
    ]);
    if interactive {
        ssh.args([
            "-o",
            "PreferredAuthentications=publickey",
            "-o",
            "NumberOfPasswordPrompts=0",
        ]);
    }
    ssh.arg(destination)
        .arg("exrd-gateway")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if interactive {
            Stdio::inherit()
        } else {
            Stdio::null()
        });
    ssh
}

async fn remote_request(
    connection: &config::Connection,
    request: ControlRequest,
    interactive: bool,
) -> Result<Value> {
    let mut ssh = ssh_command(connection, interactive);
    let mut child = ssh.spawn()?;
    let payload = serde_json::to_vec(&request)?;
    let result = if interactive {
        tokio::select! {
            biased;
            signal = tokio::signal::ctrl_c() => {
                signal?;
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(SetupInterrupted.into());
            }
            result = exchange(&mut child, payload, Duration::from_secs(120)) => result,
        }
    } else {
        exchange(&mut child, payload, Duration::from_secs(45)).await
    };
    let (status, output) = result?;
    if !status.success() {
        return Err(format!("SSH connection failed ({status}). Check the saved connection, verified known_hosts entry and loaded SSH key in ssh-agent.").into());
    }
    let reply: Value = serde_json::from_slice(&output).map_err(|_| "invalid control reply")?;
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("control request failed")
            .to_owned()
            .into());
    }
    Ok(reply.get("result").ok_or("missing result")?.clone())
}

async fn doctor(args: &Session) -> Result<()> {
    if let Some(local) = &args.connection.local {
        let value = ssh_request(args, ControlRequest::Doctor).await?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            println!(
                "Standalone API: http://{}/v1\n{}",
                local.address,
                render::response("doctor", &value)
            );
        }
        if value["configuration_status"] != "configured" {
            return Err(
                "Standalone setup requires an OAuth account; open Settings or run exr account add"
                    .into(),
            );
        }
        return Ok(());
    }
    let identity = match fs::metadata(&args.connection.identity) {
        Ok(metadata) if !metadata.is_file() => "not_a_file",
        Ok(metadata) if metadata.permissions().mode() & 0o077 != 0 => "insecure_permissions",
        Ok(_) => "ok",
        Err(err) if err.kind() == io::ErrorKind::NotFound => "missing",
        Err(_) => "unavailable",
    };
    let (ssh, server) = if identity != "ok" {
        ("not_checked", None)
    } else {
        match ssh_request(args, ControlRequest::Doctor).await {
            Ok(value) => match serde_json::from_value::<crate::doctor::ServerReport>(value) {
                Ok(report) if report.schema_version == 1 => ("ok", Some(report)),
                _ => ("invalid_reply", None),
            },
            Err(_) => ("unavailable", None),
        }
    };
    let configured = identity == "ok"
        && ssh == "ok"
        && server
            .as_ref()
            .is_some_and(|report| report.configuration_status == "configured");
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema_version":1,
                "local":{"ssh_identity":identity,"management_ssh":ssh},
                "server":server,
                "public_api":{"tls":"not_checked","websocket":"not_checked"}
            }))?
        );
    } else {
        println!("SSH identity       {identity}\nManagement SSH     {ssh}");
        if identity != "ok" {
            println!("Next: select an accessible private key file readable only by its owner.");
        }
        if let Some(report) = &server {
            let snapshot = serde_json::to_value(report)?;
            println!("Server config      {}\nOAuth              {} · {} active · {} reauth required\nCatalog            {} · {} models\nGenerations        {}/{} for this user · {} global limit\nWebSocket          {}/{} for this user · {} global limit{}",
                render::routing(&snapshot),report.oauth.status,report.oauth.active_accounts,report.oauth.reauth_required_accounts,
                report.catalog.status,report.catalog.models,
                report.limits.generations.active_for_user,report.limits.generations.per_user_limit,report.limits.generations.global_limit,
                report.limits.websockets.active_for_user,report.limits.websockets.per_user_limit,report.limits.websockets.global_limit,render::discovery(&snapshot,19));
            if let Some(pool) = &report.pool {
                println!("Account pool       {} configured · {} cooling down · {} without current catalog\nPool quota         {} fresh · {} stale · {} unknown",pool.configured_accounts,pool.cooldown_accounts,pool.catalog_unavailable_accounts,pool.fresh_quota_accounts,pool.stale_quota_accounts,pool.unknown_quota_accounts);
                if pool.backoff_accounts > 0 {
                    println!(
                        "Upstream backoff   {} accounts · earliest retry {}",
                        pool.backoff_accounts,
                        render::date(&serde_json::json!(pool.earliest_backoff_until))
                    );
                }
            }
            for account in snapshot["quota_accounts"].as_array().into_iter().flatten() {
                if let Some(line) = render::image_pause(account) {
                    println!("Account #{}         {line}", account["id"]);
                }
            }
            if report.catalog.status != "current" {
                println!("Next: run models to refresh the catalog; configure or reauthorize OAuth locally if required.");
            }
        }
        if let Some(report) = &server {
            println!(
                "{}",
                render::terminal(&render::limits(&serde_json::to_value(report)?))
            );
        }
        println!("Public TLS/WSS     not_checked\nUpstream network   not_checked\nInference          not_checked");
    }
    if !configured {
        return Err("doctor found configuration issues; see the report".into());
    }
    Ok(())
}

async fn exchange(
    child: &mut Child,
    request: Vec<u8>,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    let result = tokio::time::timeout(timeout, async {
        let mut stdin = child.stdin.take().ok_or("SSH stdin unavailable")?;
        stdin.write_all(&request).await?;
        drop(stdin);
        let stdout = child.stdout.take().ok_or("SSH stdout unavailable")?;
        let mut reply = Vec::new();
        // Compatible newer servers can include dense quota histories. Keep a
        // bounded reply without truncating valid metadata at the old 1 MiB cap.
        stdout
            .take(crate::server::CONTROL_REPLY_LIMIT as u64 + 1)
            .read_to_end(&mut reply)
            .await?;
        if reply.len() > crate::server::CONTROL_REPLY_LIMIT {
            return Err("control reply too large".into());
        }
        let status = child.wait().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((status, reply))
    })
    .await;
    let result = result.unwrap_or_else(|_| {
        Err("SSH request timed out; inspect tokens or limits before repeating a mutation".into())
    });
    if result.is_err() {
        // Reap SSH on every failed exchange, including oversized replies.
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
    result
}

struct Session {
    connection: config::Connection,
    json: bool,
    command: CommandLine,
}

fn request_kind(command: &CommandLine) -> String {
    match command {
        CommandLine::Models { .. } => "models",
        CommandLine::Usage { .. } => "usage",
        CommandLine::Traffic { .. } => "traffic",
        CommandLine::QuotaHistory { .. } => "quota_history",
        CommandLine::Token { command } => match command.as_ref().expect("normalized token command")
        {
            TokenCommand::List => "tokens",
            TokenCommand::Show { .. } => "token",
            TokenCommand::Revoke { .. } => "revoke",
            TokenCommand::Rename { .. } => "rename",
            TokenCommand::FastMode { .. } => "fast_mode",
            TokenCommand::ModelGuard { .. } => "model_guard",
            TokenCommand::Disable { .. } | TokenCommand::Enable { .. } => "token_enabled",
            _ => "secret",
        },
        _ => "doctor",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_setup_asks_for_host_trust_and_regular_requests_require_it() {
        let connection = config::Connection {
            identity: "/synthetic/key".into(),
            ..Default::default()
        };
        for (interactive, host_check, batch) in [
            (true, "StrictHostKeyChecking=ask", "BatchMode=no"),
            (false, "StrictHostKeyChecking=yes", "BatchMode=yes"),
        ] {
            let command = ssh_command(&connection, interactive);
            let args = command
                .as_std()
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect::<Vec<_>>();
            assert!(args.contains(&host_check));
            assert!(args.contains(&batch));
            assert!(args.contains(&"ClearAllForwardings=yes"));
            assert!(!args.contains(&"StrictHostKeyChecking=no"));
            if interactive {
                assert!(args.contains(&"PreferredAuthentications=publickey"));
            }
        }
    }

    #[tokio::test]
    async fn timeout_reaps_hung_child() {
        let mut child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let err = exchange(&mut child, b"{}".to_vec(), Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(child.try_wait().unwrap().is_some());
    }

    #[tokio::test]
    async fn oversized_reply_reaps_child() {
        let mut child = Command::new("sh")
            .args(["-c", "exec yes x"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let err = exchange(&mut child, b"{}".to_vec(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "control reply too large");
        assert!(child.try_wait().unwrap().is_some());
    }

    #[tokio::test]
    async fn dense_history_reply_passes_the_former_megabyte_boundary_without_truncation() {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut payload = vec![b' '; 2 * 1024 * 1024];
        payload.extend_from_slice(br#"{"ok":true,"result":{"points":[]}}"#);
        file.write_all(&payload).unwrap();
        let mut child = Command::new("cat")
            .arg(file.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (status, reply) = exchange(&mut child, b"{}".to_vec(), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(status.success());
        assert_eq!(reply, payload);
        assert_eq!(serde_json::from_slice::<Value>(&reply).unwrap()["ok"], true);
    }
}
