use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output},
};
use tempfile::TempDir;

struct Client {
    dir: TempDir,
}
impl Client {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let key = dir.path().join("identity");
        fs::write(&key, "test-only identity").unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(dir.path().join("ssh"),r#"#!/bin/sh
request=$(cat)
printf '%s\n' "$request" >> "$EXETROUTER_TEST_REQUESTS"
case "$request" in
  *'"action":"private_list"'*) printf '%s' '{"ok":true,"result":{}}' ;;
  *'"action":"private_put"'*) printf '%s' '{"ok":true,"result":{"updated":true}}' ;;
  *'"action":"token_show"'*) printf '%s' '{"ok":true,"result":{"id":"tok_test","name":"Laptop"}}' ;;
  *'"action":"token_rename"'*) printf '%s' '{"ok":true,"result":{"updated":true}}' ;;
  *'"action":"token_set_enabled"'*|*'"action":"token_fast_mode"'*|*'"action":"token_model_guard"'*) printf '%s' '{"ok":true,"result":{"updated":true}}' ;;
  *'"action":"token_list"'*) printf '%s' '{"ok":true,"result":[{"id":"tok_test","name":"Laptop","model_guard":false,"expires_at":2000000000,"revoked_at":null,"last_used_at":null}]}' ;;
  *'"action":"models"'*) printf '%s' '{"ok":true,"result":{"data":[{"id":"gpt-test","object":"model","owned_by":"openai","display_name":"Test model","capabilities":["reasoning","tools"],"exetrouter":{"context_window":100000,"input_modalities":["text","image"],"supported_reasoning_levels":[{"effort":"low"}],"default_reasoning_level":"low"}},{"id":"gpt-other","object":"model","owned_by":"openai","display_name":"Other model","capabilities":["reasoning"],"exetrouter":{"context_window":200000,"input_modalities":["text"],"supported_reasoning_levels":[{"effort":"high"}]}}]}}' ;;
  *'"action":"doctor"'*|*'"action":"limits"'*) printf '%s' '{"ok":true,"result":{"capabilities":{"account_routing_rules":1},"quota_accounts":[{"id":1,"label":"test@example.com","preference":{"enabled":true,"priority":1,"locked":false,"rules":{"switch_at":null,"switch_at_short":null,"switch_at_weekly":null},"settings":{}},"reset_credits":{"available_count":2,"credits":[]},"quota":{"status":"current","windows":[{"kind":"primary","window_minutes":480,"used_percent":20,"remaining_percent":80,"status":"current"},{"kind":"secondary","window_minutes":10080,"used_percent":30,"remaining_percent":70,"status":"stale"}]}}]}}' ;;
  *'"action":"usage"'*'"by":"token"'*) printf '%s' '{"ok":true,"result":{"period":"day","timezone":"Europe/Moscow","rows":[{"name":"tok_test","display_name":"Laptop","requests":3,"input_tokens":10,"output_tokens":2}]}}' ;;
  *'"action":"usage"'*) printf '%s' '{"ok":true,"result":{"period":"day","timezone":"Europe/Moscow","rows":[]}}' ;;
  *'"action":"usage_range"'*) printf '%s' '{"ok":true,"result":{"period":"7d","timezone":"UTC","rows":[],"timeline":[]}}' ;;
  *'"action":"traffic"'*) printf '%s' '{"ok":true,"result":{"since":"7d","by":"reason","rows":[],"truncated":false}}' ;;
  *'"action":"quota_history"'*) printf '%s' '{"ok":true,"result":{"from_utc":1699394400,"to_utc":1699999200,"interval_seconds":3600,"points":[]}}' ;;
  *'"action":"token_create"'*) printf '%s' '{"ok":true,"result":{"token":{"id":"tok_created"},"secret":"SYNTHETIC_TEST_SECRET"}}' ;;
  *'"action":"token_rotate"'*) printf '%s' '{"ok":true,"result":{"token":{"id":"tok_rotated"},"secret":"SYNTHETIC_ROTATED_SECRET"}}' ;;
  *'"action":"token_revoke"'*) printf '%s' '{"ok":true,"result":{"revoked":true}}' ;;
  *) exit 1 ;;
esac
"#).unwrap();
        fs::set_permissions(dir.path().join("ssh"), fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["pbcopy", "wl-copy", "xclip", "xsel"] {
            let file = dir.path().join(name);
            fs::write(
                &file,
                r#"#!/bin/sh
[ ! -f "$EXETROUTER_TEST_CLIPBOARD_FAILURE" ] || exit 1
umask 077
cat > "$EXETROUTER_TEST_CLIPBOARD"
"#,
            )
            .unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self { dir }
    }
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_exr"));
        command.env("EXR_NO_UPDATE_CHECK", "1");
        command
            .env("EXR_CONFIG", self.dir.path().join("config.json"))
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.dir.path().display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env(
                "EXETROUTER_TEST_REQUESTS",
                self.dir.path().join("requests.log"),
            )
            .env("TERM", "xterm-256color")
            .env("WAYLAND_DISPLAY", "synthetic-test-display")
            .env(
                "EXETROUTER_TEST_CLIPBOARD",
                self.dir.path().join("clipboard"),
            )
            .env(
                "EXETROUTER_TEST_CLIPBOARD_FAILURE",
                self.dir.path().join("clipboard-failure"),
            );
        command
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }
    fn configured() -> Self {
        let client = Self::new();
        let key = client.dir.path().join("identity");
        let result = client.run(&[
            "configure",
            "--identity",
            key.to_str().unwrap(),
            "--host",
            "localhost",
            "--port",
            "2222",
        ]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        client
    }
}
#[test]
fn model_capability_filters_match_all_and_combine_with_search_without_changing_ids() {
    let client = Client::configured();
    let output = client.run(&[
        "models",
        "--capability",
        "reasoning",
        "--capability",
        "tools",
        "--json",
    ]);
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["data"].as_array().unwrap().len(), 1);
    assert_eq!(result["data"][0]["id"], "gpt-test");
    let output = client.run(&[
        "models",
        "--search",
        "other",
        "--capability",
        "tools",
        "--json",
    ]);
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(result["data"].as_array().unwrap().is_empty());
}

#[test]
fn operator_traffic_keeps_unmeasured_history_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("traffic.sqlite");
    let conn = rusqlite::Connection::open(&path).unwrap();
    exetrouter::store::init(&conn).unwrap();
    conn.execute_batch("DROP TABLE inference_traffic; PRAGMA user_version=24;
        INSERT INTO users(id,name,created_at) VALUES(91,'fixture',1);
        INSERT INTO access_tokens(id,user_id,name,digest,created_at,expires_at) VALUES('fixture',91,'fixture',randomblob(32),1,2);
        INSERT INTO usage_events(at_utc,user_id,token_id,api_surface,model,status,request_id,client_transport)
        VALUES(unixepoch(),91,'fixture','responses','fixture','completed','fixture','http_json');").unwrap();
    exetrouter::store::init(&conn).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_exrd"))
        .arg("--db")
        .arg(path)
        .args(["traffic", "--by", "user", "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = &report["rows"][0];
    assert_eq!(row["group"], "91");
    assert_eq!(row["attempts"], 1);
    assert_eq!(row["measured"], 0);
    assert!(row["upstream_out"].is_null());
    assert!(row["estimated_out"].is_null());
    conn.execute_batch("UPDATE usage_events SET status='interrupted' WHERE request_id='fixture';
        INSERT INTO inference_traffic(usage_id,application,mode,reason,retry,compression,client_in,client_encoded,client_out,upstream_out,upstream_in)
        SELECT id,'other','full','none',0,'identity',100,100,73,0,0 FROM usage_events WHERE request_id='fixture';").unwrap();
    let report = exetrouter::traffic::report(&conn, Some(91), "24h", "status").unwrap();
    assert_eq!(report["rows"][0]["estimated_out"], 73);
}

#[test]
fn traffic_cli_uses_read_only_control_request() {
    let client = Client::configured();
    let output = client.run(&["traffic", "--since", "7d", "--by", "reason"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Inference traffic"));
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let request: serde_json::Value = serde_json::from_str(&requests).unwrap();
    assert_eq!(request["action"], "traffic");
    assert_eq!(request["since"], "7d");
    assert_eq!(request["by"], "reason");
}

#[test]
fn rolling_cli_preserves_exclusive_ends_and_keeps_latest_24h_compatible() {
    let client = Client::configured();
    for args in [
        vec![
            "usage",
            "--period",
            "7d",
            "--before",
            "1699999200",
            "--json",
        ],
        vec![
            "quota-history",
            "1",
            "--period",
            "90d",
            "--before",
            "1699999200",
            "--json",
        ],
        vec!["usage", "--period", "24h", "--json"],
    ] {
        let result = client.run(&args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let requests: Vec<serde_json::Value> = requests
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(requests[0]["action"], "usage_range");
    assert_eq!(requests[0]["before"], 1699999200_i64);
    assert_eq!(requests[1]["action"], "quota_history");
    assert_eq!(requests[1]["account"], 1);
    assert_eq!(requests[1]["period"], "90d");
    assert_eq!(requests[1]["before"], 1699999200_i64);
    assert_eq!(requests[2]["action"], "usage");
    assert!(!client
        .run(&[
            "usage",
            "--period",
            "month",
            "--before",
            "1699999200",
            "--json"
        ])
        .status
        .success());
    assert_eq!(
        fs::read_to_string(client.dir.path().join("requests.log"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

#[test]
fn desktop_stdio_uses_native_mutations_and_never_returns_secrets_or_reissues_for_copy() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    let client = Client::configured();
    let mut child = client
        .command()
        .arg("desktop")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut sequence = 0;
    let mut call = |action: serde_json::Value| {
        sequence += 1;
        writeln!(
            input,
            "{}",
            serde_json::json!({"id":sequence,"input":action})
        )
        .unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert!(
            !line.contains("SYNTHETIC_TEST_SECRET") && !line.contains("SYNTHETIC_ROTATED_SECRET")
        );
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["id"], sequence);
        value
    };
    assert_eq!(
        call(serde_json::json!({"action":"profile"}))["value"]["profile"]["mode"],
        "Remote Server"
    );
    assert_eq!(
        call(serde_json::json!({"action":"token_create","name":"Desktop synthetic","days":90}))
            ["value"]["copied"],
        true
    );
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "SYNTHETIC_TEST_SECRET"
    );
    assert_eq!(
        call(
            serde_json::json!({"action":"token_rename","id":"tok_test","name":"New desktop label"})
        )["value"]["status"],
        "saved"
    );
    assert!(
        call(serde_json::json!({"action":"token_rotate","id":"tok_test","confirmed":false}))
            ["error"]
            .is_string()
    );
    fs::write(client.dir.path().join("clipboard-failure"), "").unwrap();
    assert_eq!(
        call(serde_json::json!({"action":"token_rotate","id":"tok_test","confirmed":true}))
            ["value"]["retryCopy"],
        true
    );
    fs::remove_file(client.dir.path().join("clipboard-failure")).unwrap();
    assert_eq!(
        call(serde_json::json!({"action":"copy_retry"}))["value"]["copied"],
        true
    );
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "SYNTHETIC_ROTATED_SECRET"
    );
    assert_eq!(
        call(serde_json::json!({"action":"token_revoke","id":"tok_test","confirmed":true}))
            ["value"]["status"],
        "revoked"
    );
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let actions: Vec<serde_json::Value> = requests
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for action in [
        "token_create",
        "token_rename",
        "token_rotate",
        "token_revoke",
    ] {
        assert_eq!(actions.iter().filter(|r| r["action"] == action).count(), 1);
    }
    assert!(!requests.contains("Desktop synthetic") && !requests.contains("New desktop label"));
    drop(input);
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn desktop_clipboard_unavailable_refuses_issuance_before_any_remote_request() {
    use std::io::Write;
    use std::process::Stdio;
    let client = Client::configured();
    let mut child = client
        .command()
        .env("PATH", "/nonexistent")
        .arg("desktop")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({"id":1,"input":{"action":"token_create","name":"Synthetic","days":90}})
    )
    .unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["value"]["status"], "clipboard_unavailable");
    assert!(!client.dir.path().join("requests.log").exists());
    assert!(!client.dir.path().join("clipboard").exists());
}

#[test]
fn cli_model_guard_changes_only_named_token_and_rejects_bad_modes() {
    let client = Client::configured();
    for mode in ["on", "off", "inherit"] {
        assert!(client
            .run(&["token", "model-guard", "tok_test", mode])
            .status
            .success());
    }
    assert!(!client
        .run(&["token", "model-guard", "tok_test", "invalid"])
        .status
        .success());
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let changes = requests
        .lines()
        .filter(|s| s.contains("token_model_guard"))
        .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(changes.len(), 3);
    for (change, on) in changes.iter().zip([Some(true), Some(false), None]) {
        assert_eq!(change["enabled"], serde_json::json!(on));
        assert_eq!(change["id"], "tok_test");
    }
    assert!(!client.dir.path().join("clipboard").exists());
}

#[test]
fn cli_renames_without_clipboard_or_secret_and_usage_shows_labels() {
    let client = Client::configured();
    let output = client.run(&["tokens", "rename", "tok_test", "Private new label"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "Token label saved."
    );
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let rename: serde_json::Value = serde_json::from_str(
        requests
            .lines()
            .find(|line| line.contains("token_rename"))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rename["id"], "tok_test");
    assert!(rename["name"].as_str().unwrap().starts_with("exrp1:"));
    assert!(!requests.contains("Private new label"));
    assert!(!client.dir.path().join("clipboard").exists());
    let output = client.run(&["tokens", "rename", "tok_test", "Another label", "--json"]);
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["updated"],
        true
    );
    assert!(!client
        .run(&["tokens", "rename", "tok_test", ""])
        .status
        .success());
    let output = client.run(&["usage", "--by", "token"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Laptop · 3 requests"));
    assert!(!text.contains("tok_test"));
    let output = client.run(&["usage", "--by", "token", "--json"]);
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["rows"][0]["name"], "tok_test");
    assert_eq!(report["rows"][0]["display_name"], "Laptop");
}

#[test]
fn saved_connection_removes_identity_flags_and_json_is_explicit() {
    let client = Client::configured();
    let output = client.run(&["tokens"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Laptop"));
    assert!(text.contains("Your API tokens"));
    assert!(!text.starts_with('['));
    let json = client.run(&["token", "list", "--json"]);
    assert!(json.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap()[0]["id"],
        "tok_test"
    );
    let models = client.run(&["models"]);
    let text = String::from_utf8(models.stdout).unwrap();
    assert!(text.contains("100000"));
    assert!(text.contains("gpt-test"));
    assert!(!client
        .run(&["models", "--format", "codex-json"])
        .status
        .success());
    let limits = client.run(&["limits"]);
    let text = String::from_utf8(limits.stdout).unwrap();
    assert!(text.contains("8-hour"));
    assert!(text.contains("Weekly"));
    assert!(text.contains("stale"));
    let limits = client.run(&["limits", "--json"]);
    assert!(serde_json::from_slice::<serde_json::Value>(&limits.stdout)
        .unwrap()
        .is_array());
    let before = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert!(!client
        .run(&["limits", "reset", "test@example.com", "--json"])
        .status
        .success());
    assert!(!client
        .run(&["limits", "reset", "test@example.com"])
        .status
        .success());
    assert_eq!(
        fs::read_to_string(client.dir.path().join("requests.log")).unwrap(),
        before
    );
    let output = client.run(&[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interactive terminal"));
    assert!(!output.stdout.contains(&27));
    assert!(!client
        .run(&["token", "create", "--name", "test"])
        .status
        .success());
    assert!(!client
        .run(&["token", "revoke", "tok_test"])
        .status
        .success());
    assert!(client
        .run(&["token", "revoke", "tok_test", "--yes"])
        .status
        .success());
}

#[test]
fn human_dates_follow_client_timezone_without_changing_machine_timestamps() {
    let client = Client::configured();
    for (zone, expected) in [
        ("America/New_York", "Expires May 17, 2033"),
        ("Asia/Tokyo", "Expires May 18, 2033"),
    ] {
        let output = client
            .command()
            .env("TZ", zone)
            .args(["tokens"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains(" UTC"));
        let output = client
            .command()
            .env("TZ", zone)
            .args(["tokens", "--json"])
            .output()
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value[0]["expires_at"], 2000000000);
    }
}

#[test]
fn terminal_cli_copies_without_printing_and_checks_clipboard_before_issuance() {
    use std::{
        io::Read,
        os::fd::FromRawFd,
        process::Stdio,
        time::{Duration, Instant},
    };
    fn terminal(mut command: Command) -> Output {
        let (mut master, mut slave) = (-1, -1);
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let mut reader = unsafe { fs::File::from_raw_fd(master) };
        let writer = unsafe { fs::File::from_raw_fd(slave) };
        unsafe {
            libc::fcntl(master, libc::F_SETFL, libc::O_NONBLOCK);
        }
        let mut child = command
            .stdin(Stdio::from(writer.try_clone().unwrap()))
            .stdout(Stdio::from(writer.try_clone().unwrap()))
            .stderr(Stdio::from(writer.try_clone().unwrap()))
            .spawn()
            .unwrap();
        let mut stdout = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let mut bytes = [0; 8192];
            if let Ok(n) = reader.read(&mut bytes) {
                stdout.extend_from_slice(&bytes[..n]);
            }
            if let Some(status) = child.try_wait().unwrap() {
                while let Ok(n) = reader.read(&mut bytes) {
                    if n == 0 {
                        break;
                    }
                    stdout.extend_from_slice(&bytes[..n]);
                }
                return Output {
                    status,
                    stdout,
                    stderr: Vec::new(),
                };
            }
            if Instant::now() > deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("CLI clipboard test timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let client = Client::configured();
    let mut command = client.command();
    command.args(["token", "create", "--name", "fixture"]);
    let output = terminal(command);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Secret copied to clipboard"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("SYNTHETIC_TEST_SECRET"));
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "SYNTHETIC_TEST_SECRET"
    );
    for name in ["pbcopy", "wl-copy", "xclip", "xsel"] {
        fs::remove_file(client.dir.path().join(name)).unwrap();
    }
    let previous = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let mut command = client.command();
    command
        .env("PATH", client.dir.path())
        .args(["token", "rotate", "tok_test"]);
    let output = terminal(command);
    assert!(!output.status.success());
    assert_eq!(
        fs::read_to_string(client.dir.path().join("requests.log")).unwrap(),
        previous
    );
    assert!(!String::from_utf8_lossy(&output.stdout).contains("SYNTHETIC_ROTATED_SECRET"));
}

#[test]
fn real_terminal_dashboard_copies_secrets_without_rendering_and_restores_screen() {
    use std::{
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd},
        process::Stdio,
        time::{Duration, Instant},
    };
    let client = Client::configured();
    let mut master = -1;
    let mut slave = -1;
    let mut size = libc::winsize {
        ws_row: 35,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::addr_of_mut!(size),
            )
        },
        0
    );
    let mut master = unsafe { fs::File::from_raw_fd(master) };
    let slave = unsafe { fs::File::from_raw_fd(slave) };
    unsafe {
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
    }
    let mut child = client
        .command()
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave.try_clone().unwrap()))
        .spawn()
        .unwrap();
    let mut output = Vec::new();
    // Ratatui sends cursor-addressed deltas; raw escape output does not contain
    // contiguous screen labels once styles and layouts change.
    fn wait(master: &mut fs::File, output: &mut Vec<u8>, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            let mut chunk = [0u8; 8192];
            if let Ok(n) = master.read(&mut chunk) {
                output.extend_from_slice(&chunk[..n]);
            }
            if (needle.contains('\x1b') && String::from_utf8_lossy(output).contains(needle))
                || terminal_text(output).contains(needle)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("dashboard did not show expected text: {needle}");
    }
    fn clear_history(output: &mut Vec<u8>) {
        // Keep the current screen: the next ratatui frame only sends changed cells.
        // Discarding all bytes would also discard unchanged characters in new dialogs.
        let screen = terminal_text(output);
        output.clear();
        for (row, line) in screen.lines().enumerate() {
            output.extend_from_slice(format!("\x1b[{};1H{line}", row + 1).as_bytes());
        }
    }
    wait(&mut master, &mut output, "Overview");
    assert!(String::from_utf8_lossy(&output).contains("\x1b[?1006h"));
    // SGR mouse press/release on Tokens, using terminal's one-based coordinates.
    master.write_all(b"\x1b[<0;31;3M\x1b[<0;31;3m").unwrap();
    wait(&mut master, &mut output, "Laptop");
    clear_history(&mut output);
    master.write_all(b"\r").unwrap();
    wait(&mut master, &mut output, "Create token");
    // Russian-layout physical n invokes the displayed Create token shortcut.
    master.write_all("т".as_bytes()).unwrap();
    wait(&mut master, &mut output, "Token name");
    master.write_all(b"Test service\r").unwrap();
    wait(&mut master, &mut output, "Expires");
    clear_history(&mut output);
    master.write_all(b"\r").unwrap();
    wait(&mut master, &mut output, "Secret copied to clipboard");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "SYNTHETIC_TEST_SECRET"
    );
    wait(&mut master, &mut output, "Laptop");
    assert!(!String::from_utf8_lossy(&output).contains("SYNTHETIC_TEST_SECRET"));
    // Cancellation must not send a mutation; confirmation sends it once.
    clear_history(&mut output);
    master.write_all(b"\r").unwrap();
    wait(&mut master, &mut output, "Rotate token");
    master.write_all(b"o").unwrap();
    wait(
        &mut master,
        &mut output,
        "The old secret will stop working.",
    );
    master.write_all(b"\x1b").unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
        .unwrap()
        .contains("token_rotate"));
    clear_history(&mut output);
    master.write_all(b"\r").unwrap();
    wait(&mut master, &mut output, "Rotate token");
    master.write_all(b"o").unwrap();
    wait(
        &mut master,
        &mut output,
        "The old secret will stop working.",
    );
    clear_history(&mut output);
    fs::write(client.dir.path().join("clipboard-failure"), "").unwrap();
    master.write_all(b"y").unwrap();
    wait(&mut master, &mut output, "Clipboard unavailable");
    assert!(!String::from_utf8_lossy(&output).contains("SYNTHETIC_ROTATED_SECRET"));
    fs::remove_file(client.dir.path().join("clipboard-failure")).unwrap();
    clear_history(&mut output);
    master.write_all(b"c").unwrap();
    wait(&mut master, &mut output, "Secret copied to clipboard");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "SYNTHETIC_ROTATED_SECRET"
    );
    assert!(!String::from_utf8_lossy(&output).contains("SYNTHETIC_ROTATED_SECRET"));
    wait(&mut master, &mut output, "Laptop");
    clear_history(&mut output);
    master.write_all(b"\r").unwrap();
    wait(&mut master, &mut output, "Revoke token");
    master.write_all(b"x").unwrap();
    wait(
        &mut master,
        &mut output,
        "This token will stop working immediately.",
    );
    clear_history(&mut output);
    master.write_all(b"y").unwrap();
    wait(&mut master, &mut output, "revoked");
    clear_history(&mut output);
    master.write_all(b"\x1b[D\x1b[D").unwrap();
    wait(&mut master, &mut output, "8h");
    wait(&mut master, &mut output, "week");
    // Cached account rows can be visible while refresh is still pending.
    // Wait for the working indicator to disappear before sending an action.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let mut chunk = [0u8; 8192];
        if let Ok(n) = master.read(&mut chunk) {
            output.extend_from_slice(&chunk[..n]);
        }
        if !terminal_text(&output).contains("Working") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Overview refresh did not complete"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    clear_history(&mut output);
    master.write_all(b"\r").unwrap();
    wait(&mut master, &mut output, "Account details");
    wait(&mut master, &mut output, "Limit history");
    // Current limits and the weekly chart precede routing/client metadata.
    // Verify that the new scrollable layout still exposes the legacy fallback.
    master.write_all(b"\x1b[6~\x1b[6~\x1b[6~").unwrap();
    wait(
        &mut master,
        &mut output,
        "Client activity unavailable on this server.",
    );
    master.write_all(b"\rDL").unwrap();
    assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
        .unwrap()
        .contains("reset_confirm"));
    master.write_all(b"\x1b").unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
        .unwrap()
        .contains("reset_confirm"));
    clear_history(&mut output);
    master.write_all(b"cS").unwrap();
    master.write_all(b"q").unwrap();
    wait(&mut master, &mut output, "\x1b[?1049l");
    assert!(String::from_utf8_lossy(&output).contains("\x1b[?1006l"));
    assert!(child.wait().unwrap().success());
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert_eq!(requests.matches("token_create").count(), 1);
    assert_eq!(requests.matches("token_rotate").count(), 1);
    assert_eq!(requests.matches("token_revoke").count(), 1);
    assert_eq!(requests.matches("reset_prepare").count(), 0);
    assert_eq!(requests.matches("reset_confirm").count(), 0);
    assert_eq!(requests.matches("account_set").count(), 0);
    assert!(!requests.contains("Test service"));
    assert!(requests.contains("exrp1:"));
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    assert_eq!(
        unsafe { libc::tcgetattr(slave.as_raw_fd(), termios.as_mut_ptr()) },
        0
    );
    assert_ne!(unsafe { termios.assume_init() }.c_lflag & libc::ICANON, 0);
}

#[test]
fn operator_reports_are_human_by_default_and_json_is_opt_in() {
    use base64::Engine;
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_exrd"))
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    let user = run(&["admin", "user-create", "alice"]);
    assert!(user.status.success());
    assert!(String::from_utf8_lossy(&user.stdout).contains("User created"));
    let list = run(&["admin", "user-list"]);
    assert!(String::from_utf8_lossy(&list.stdout).contains("alice"));
    assert!(!list.stdout.starts_with(b"["));
    let list = run(&["admin", "user-list", "--json"]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&list.stdout).unwrap()[0]["name"],
        "alice"
    );
    let vault = exetrouter::oauth::Vault::new(
        fs::read(dir.path().join("exetrouter.oauth.key"))
            .unwrap()
            .try_into()
            .unwrap(),
    );
    let conn = rusqlite::Connection::open(dir.path().join("exetrouter.sqlite")).unwrap();
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(br#"{"email":"alice@example.com"}"#);
    let access = format!("header.{claims}.signature");
    exetrouter::oauth::save(
        &conn,
        &vault,
        "synthetic-account",
        &exetrouter::oauth::Credentials {
            access_token: access.clone(),
            refresh_token: "synthetic-private-refresh".into(),
        },
        2000000000,
    )
    .unwrap();
    let list = run(&["admin", "oauth", "list"]);
    assert!(list.status.success());
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(text.contains("alice@example.com"));
    assert!(!text.contains(&access));
    assert!(!text.contains("synthetic-private-refresh"));
    let list = run(&["admin", "oauth", "list", "--json"]);
    assert!(list.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&list.stdout).unwrap()[0]["email"],
        "alice@example.com"
    );
}

fn terminal_text(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut chars = text.chars().peekable();
    let mut cells = vec![vec![' '; 120]; 35];
    let (mut row, mut col) = (0usize, 0usize);
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.next() != Some('[') {
                continue;
            }
            let mut parameters = String::new();
            let mut final_char = ' ';
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    final_char = ch;
                    break;
                }
                parameters.push(ch);
            }
            match final_char {
                'H' | 'f' => {
                    let mut parts = parameters
                        .split(';')
                        .map(|s| s.parse::<usize>().unwrap_or(1).saturating_sub(1));
                    row = parts.next().unwrap_or(0);
                    col = parts.next().unwrap_or(0);
                }
                'J' if parameters == "2" => cells.iter_mut().for_each(|r| r.fill(' ')),
                'K' if row < 35 => cells[row][col.min(120)..].fill(' '),
                _ => {}
            }
        } else if ch == '\r' {
            col = 0;
        } else if ch == '\n' {
            row += 1;
        } else if !ch.is_control() {
            if row < 35 && col < 120 {
                cells[row][col] = ch;
            }
            col += 1;
        }
    }
    cells
        .into_iter()
        .map(|row| row.into_iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

struct Dashboard {
    master: fs::File,
    _slave: fs::File,
    child: std::process::Child,
    output: Vec<u8>,
}
impl Dashboard {
    fn start(mut command: Command) -> Self {
        use std::{
            os::fd::{AsRawFd, FromRawFd},
            process::Stdio,
        };
        let (mut master, mut slave) = (-1, -1);
        let mut size = libc::winsize {
            ws_row: 35,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::addr_of_mut!(size),
                )
            },
            0
        );
        let master = unsafe { fs::File::from_raw_fd(master) };
        let slave = unsafe { fs::File::from_raw_fd(slave) };
        unsafe {
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        }
        let child = command
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()))
            .spawn()
            .unwrap();
        Self {
            master,
            _slave: slave,
            child,
            output: Vec::new(),
        }
    }
    fn send(&mut self, keys: &[u8]) {
        use std::io::Write;
        self.master.write_all(keys).unwrap();
    }
    fn read(&mut self) {
        use std::io::Read;
        let mut chunk = [0; 16384];
        while let Ok(count) = self.master.read(&mut chunk) {
            if count == 0 {
                break;
            }
            self.output.extend_from_slice(&chunk[..count]);
        }
    }
    fn wait(&mut self, label: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            self.read();
            if terminal_text(&self.output).contains(label) {
                return;
            }
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "dashboard exited before {label}: {}",
                terminal_text(&self.output)
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!(
            "dashboard did not show {label}: {}",
            terminal_text(&self.output)
        );
    }
    fn quit(&mut self) {
        self.quit_with(b"q");
    }
    fn dismiss(&mut self, label: &str) {
        self.send(b"\x1b");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            self.read();
            if !terminal_text(&self.output).contains(label) {
                return;
            }
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "dashboard exited while dismissing {label}"
            );
            assert!(
                std::time::Instant::now() < deadline,
                "dashboard did not dismiss {label}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    fn quit_with(&mut self, keys: &[u8]) {
        self.send(keys);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            self.read();
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "dashboard did not stop"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn dashboard_token_enable_and_fast_changes_require_confirmation_without_issuing_secrets() {
    for (shortcut, action) in [
        (b"d".as_slice(), "token_set_enabled"),
        (b"fB".as_slice(), "token_fast_mode"),
        (b"gY".as_slice(), "token_model_guard"),
        (b"gN".as_slice(), "token_model_guard"),
        (b"gI".as_slice(), "token_model_guard"),
    ] {
        let client = Client::configured();
        let mut dashboard = Dashboard::start(client.command());
        dashboard.wait("Details Enter");
        dashboard.send(b"3");
        dashboard.wait("Created Unknown");
        dashboard.send(shortcut);
        dashboard.wait("Change token policy");
        assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
            .unwrap()
            .contains(action));
        dashboard.dismiss("Change token policy");
        assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
            .unwrap()
            .contains(action));
        dashboard.send(shortcut);
        dashboard.wait("Change token policy");
        dashboard.send(b"y");
        dashboard.wait("Token updated.");
        dashboard.quit();
        let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
        assert_eq!(
            requests
                .matches(&format!("\"action\":\"{action}\""))
                .count(),
            1
        );
        assert!(!requests.contains("token_create") && !requests.contains("token_rotate"));
        assert!(!client.dir.path().join("clipboard").exists());
    }
}

#[test]
fn dashboard_search_targets_the_matching_token_and_usage_breakdown_is_passive() {
    let client = Client::configured();
    let path = client.dir.path().join("ssh");
    let original = fs::read_to_string(&path).unwrap();
    let old = r#"{"ok":true,"result":[{"id":"tok_test","name":"Laptop","model_guard":false,"expires_at":2000000000,"revoked_at":null,"last_used_at":null}]}"#;
    let new = r#"{"ok":true,"result":[{"id":"tok_test","name":"Laptop","expires_at":2000000000,"revoked_at":null,"last_used_at":null},{"id":"tok_ci","name":"CI runner","expires_at":2000000000,"revoked_at":null,"last_used_at":null}]}"#;
    assert!(original.contains(old));
    fs::write(path, original.replace(old, new)).unwrap();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Details Enter");
    dashboard.send(b"3");
    dashboard.wait("CI runner");
    dashboard.send(b"s");
    dashboard.wait("Search tokens");
    dashboard.send(b"CI\r");
    dashboard.wait("Search: CI");
    dashboard.wait("1 match");
    dashboard.send(b"c");
    dashboard.wait("Copied tok_ci to clipboard.");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "tok_ci"
    );
    dashboard.send(b"d");
    dashboard.wait("Change token policy");
    let before = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert!(!before.contains("token_set_enabled"));
    dashboard.send(b"y");
    dashboard.wait("Token updated.");
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    let mutations = requests
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|request| request["action"] == "token_set_enabled")
        .collect::<Vec<_>>();
    assert_eq!(mutations.len(), 1);
    assert_eq!(mutations[0]["id"], "tok_ci");
    assert_eq!(mutations[0]["enabled"], false);
    assert!(!requests.contains("token_create") && !requests.contains("token_rotate"));
    dashboard.send(b"2");
    dashboard.wait("No timeline available from this server.");
    let before = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    dashboard.send(b"\r");
    dashboard.wait("Usage breakdown");
    dashboard.wait("No requests in this period.");
    dashboard.send(b"\x1b[B\x1b[F\x1b[H");
    dashboard.dismiss("Usage breakdown");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("requests.log")).unwrap(),
        before
    );
    dashboard.quit();
}

#[test]
fn dashboard_renames_from_actions_and_cancels_or_rejects_empty_edits() {
    let client = Client::configured();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Details Enter");
    dashboard.send(b"3");
    dashboard.wait("Created Unknown");
    dashboard.send(b"\r");
    dashboard.wait("Token actions");
    dashboard.send(b"\r");
    dashboard.wait("Save Enter");
    dashboard.wait("Laptop");
    let before = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    dashboard.dismiss("Save Enter");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("requests.log")).unwrap(),
        before
    );
    dashboard.send(b"l");
    dashboard.wait("Save Enter");
    dashboard.send(b"\x15\r");
    dashboard.wait("Token label must be");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("requests.log")).unwrap(),
        before
    );
    dashboard.send("Личный ноутбук".as_bytes());
    dashboard.send(b"\r");
    dashboard.wait("Token updated.");
    dashboard.wait("Created Unknown");
    dashboard.quit();
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert!(
        requests.matches("\"action\":\"token_rename\"").count()
            > before.matches("\"action\":\"token_rename\"").count()
    );
    assert!(!requests.contains("Личный ноутбук"));
    assert!(!requests.contains("token_rotate"));
    assert!(!requests.contains("token_create"));
    assert!(!client.dir.path().join("clipboard").exists());
}

#[test]
fn dashboard_enter_copies_the_selected_model_and_usage_requests_last_24_hours() {
    let client = Client::configured();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Overview");
    dashboard.send(b"\x1b[C\x1b[C\x1b[C");
    dashboard.wait("Other model");
    dashboard.wait("Copy ID Enter");
    dashboard.send(b"\x1b[B\r");
    dashboard.wait("Copied gpt-test to clipboard.");
    assert_eq!(
        fs::read_to_string(client.dir.path().join("clipboard")).unwrap(),
        "gpt-test"
    );
    dashboard.send(b"\x1b[D\x1b[D");
    dashboard.wait("No timeline available from this server.");
    dashboard.send(b"p");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if fs::read_to_string(client.dir.path().join("requests.log"))
            .unwrap()
            .contains("\"period\":\"24h\"")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "dashboard did not request rolling usage"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    dashboard.quit();
}

#[test]
fn dashboard_help_accepts_slash_and_russian_layout_punctuation() {
    let client = Client::configured();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Details Enter");
    for shortcut in [
        b"/".as_slice(),
        b"?".as_slice(),
        b".".as_slice(),
        b",".as_slice(),
    ] {
        dashboard.send(shortcut);
        dashboard.wait("Keyboard help");
        dashboard.dismiss("Keyboard help");
        dashboard.wait("Details Enter");
    }
    dashboard.quit_with("й".as_bytes());
}

#[test]
fn dashboard_retired_reset_shortcut_never_sends_a_mutation() {
    let client = Client::configured();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("test@example.com");
    dashboard.send(b"c");
    dashboard.send(b"\x1b[C\x1b[C\x1b[C");
    dashboard.wait("Copy ID Enter");
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert_eq!(requests.matches("\"action\":\"reset_prepare\"").count(), 0);
    assert!(!requests.contains("\"action\":\"reset_confirm\""));
    dashboard.quit();
}

#[test]
fn setup_ctrl_c_cancels_every_screen_without_saving() {
    for screen in 0..3 {
        let client = Client::new();
        let state = client.dir.path().join("standalone");
        let mut command = client.command();
        command.args([
            "--state-dir",
            state.to_str().unwrap(),
            "--listen",
            "127.0.0.1:0",
        ]);
        let mut dashboard = Dashboard::start(command);
        dashboard.wait("Welcome to ExetRouter");
        if screen >= 1 {
            dashboard.send(b"\r");
            dashboard.wait("Private state directory");
        }
        if screen >= 2 {
            dashboard.send(b"\r");
            dashboard.wait("Save these settings?");
        }
        dashboard.send(b"\x03");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while dashboard.child.try_wait().unwrap().is_none() {
            dashboard.read();
            assert!(
                std::time::Instant::now() < deadline,
                "Ctrl-C did not cancel setup"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        dashboard.read();
        assert!(!client.dir.path().join("config.json").exists());
        assert!(!state.exists());
        assert!(
            String::from_utf8_lossy(&dashboard.output).contains("\x1b[?1049l"),
            "screen {screen}: {:?}",
            String::from_utf8_lossy(&dashboard.output)
        );
    }
}

#[test]
fn connection_settings_edit_in_the_middle_and_check_ssh_before_saving() {
    let client = Client::configured();
    let key = client.dir.path().join("identity");
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Overview");
    dashboard.send(b"\x1b[D");
    dashboard.wait("Remote Server");
    dashboard.send(b"e");
    dashboard.wait("Configure ExetRouter");
    dashboard.send(b"\r");
    dashboard.wait("SSH host");
    dashboard.send(b"\x01route.test\x05\x1b[D\x1b[3~\x15router.test");
    dashboard.send(b"\x1b[B\x1b[B\x1b[B\x1b[Bhttps://api.example.com/v1");
    dashboard.send(b"\r");
    dashboard.wait("Save these settings?");
    dashboard.send(b"y");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        dashboard.read();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(client.dir.path().join("config.json")).unwrap())
                .unwrap();
        if saved["host"] == "router.test" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "connection was not saved after the SSH check"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    dashboard.quit();
    assert!(String::from_utf8_lossy(&dashboard.output).contains("Checking SSH connection."));
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(client.dir.path().join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["host"], "router.test");
    assert_eq!(saved["identity"], key.to_str().unwrap());
    assert_eq!(saved["api_url"], "https://api.example.com/v1");
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert!(requests.contains("\"action\":\"doctor\""));
}

#[test]
fn first_run_wizard_saves_standalone_and_settings_work_without_ssh() {
    let client = Client::new();
    let state = client.dir.path().join("standalone");
    let mut command = client.command();
    command.args([
        "--state-dir",
        state.to_str().unwrap(),
        "--listen",
        "127.0.0.1:0",
    ]);
    let mut dashboard = Dashboard::start(command);
    dashboard.wait("Welcome to ExetRouter");
    dashboard.send(b"\r");
    dashboard.wait("Private state directory");
    dashboard.send(b"\r");
    dashboard.wait("Save these settings?");
    dashboard.send(b"y");
    dashboard.wait("Overview");
    dashboard.send(b"\x1b[D");
    dashboard.wait("LOCAL ACCOUNTS");
    dashboard.wait("No accounts yet. Add one to get started.");
    assert!(!client.dir.path().join("requests.log").exists());
    dashboard.send(b"e");
    dashboard.wait("Configure ExetRouter");
    dashboard.send(b"\r");
    dashboard.wait("Connection settings");
    dashboard.send(b"\r");
    dashboard.wait("Save these settings?");
    dashboard.send(b"y");
    dashboard.wait("[ Check updates ]");
    // Setup must work offline. Explicit update checks contact the real GitHub
    // release API; version handling and update notices have synthetic unit tests.
    dashboard.quit();
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(client.dir.path().join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["mode"], "standalone");
    assert_eq!(saved["state_dir"], state.to_str().unwrap());
    assert!(state.join("state.sqlite").exists());
    let listed = client.run(&["account", "list", "--json"]);
    assert!(listed.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&listed.stdout).unwrap(),
        serde_json::json!([])
    );
    let mut reopened = Dashboard::start(client.command());
    reopened.wait("Overview");
    reopened.send(b"\x1b[D");
    reopened.wait("LOCAL ACCOUNTS");
    reopened.quit();
}
#[test]
fn overview_automatically_refreshes_live_limits_without_mutations() {
    let client = Client::configured();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("week");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(36);
    loop {
        dashboard.read();
        let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
        if requests.matches("\"action\":\"limits\"").count() >= 2 {
            assert!(!requests.contains("reset_confirm") && !requests.contains("token_create"));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Overview did not poll live limits"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    dashboard.quit();
}
#[test]
fn server_config_allows_short_admin_commands_and_cli_flags_override_it() {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let config = dir.path().join("server.json");
    fs::write(&config,serde_json::json!({"db":dir.path().join("state.sqlite"),"key":dir.path().join("hmac.key"),"oauth_key":dir.path().join("oauth.key"),"control_socket":dir.path().join("control.sock")}).to_string()).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_exrd"))
            .env("EXRD_CONFIG", &config)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["init"]).status.success());
    assert!(run(&["admin", "user-create", "fixture"]).status.success());
    let output = run(&["admin", "user-list", "--json"]);
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()[0]["name"],
        "fixture"
    );
    let missing = dir.path().join("missing.key");
    assert!(
        !run(&["--key", missing.to_str().unwrap(), "admin", "user-list"])
            .status
            .success()
    );
}

#[test]
fn model_exports_select_native_opencode_v1_and_v2_formats() {
    let client = Client::configured();
    let v1 = client.run(&[
        "models",
        "--json",
        "--format",
        "opencode-v1-json",
        "--base-url",
        "https://api.example.com/v1/",
    ]);
    assert!(
        v1.status.success(),
        "{}",
        String::from_utf8_lossy(&v1.stderr)
    );
    let v1: serde_json::Value = serde_json::from_slice(&v1.stdout).unwrap();
    assert_eq!(
        v1["provider"]["exetrouter"]["models"]["gpt-test"]["options"]["reasoningEffort"],
        "low"
    );
    let v2 = client.run(&[
        "models",
        "--json",
        "--format",
        "opencode-v2-json",
        "--base-url",
        "https://api.example.com/v1",
    ]);
    assert!(v2.status.success());
    let v2: serde_json::Value = serde_json::from_slice(&v2.stdout).unwrap();
    assert_eq!(
        v2["providers"]["exetrouter"]["models"]["gpt-test"]["variants"][0]["id"],
        "low"
    );
    assert!(v1.get("providers").is_none());
    assert!(v2.get("provider").is_none());
    let one = &v1["provider"]["exetrouter"];
    let two = &v2["providers"]["exetrouter"];
    assert_eq!(one["name"], "ExetRouter");
    assert_eq!(two["name"], "ExetRouter");
    assert_eq!(one["options"]["baseURL"], "https://api.example.com/v1");
    assert_eq!(two["settings"]["baseURL"], one["options"]["baseURL"]);
    assert_eq!(one["options"]["apiKey"], "{env:EXETROUTER_TOKEN}");
    assert!(one.get("whitelist").is_none());
    assert!(two.get("canonical").is_none());
    assert_eq!(one["models"].as_object().unwrap().len(), 2);
    assert_eq!(two["models"].as_object().unwrap().len(), 2);
    assert!(v1["provider"].get("openai").is_none());
    assert!(v2["providers"].get("openai").is_none());
}

#[test]
fn opencode_connection_validation_precedes_catalog_requests() {
    let client = Client::configured();
    assert!(!client
        .run(&["models", "--json", "--format", "opencode-v1-json"])
        .status
        .success());
    for url in [
        "ftp://api.example.com/v1",
        "https://user:SYNTHETIC_SECRET@api.example.com/v1",
        "https://api.example.com/v1?token=SYNTHETIC_SECRET",
        "https://api.example.com/v1#fragment",
        "https://api.example.com",
    ] {
        let result = client.run(&[
            "models",
            "--json",
            "--format",
            "opencode-v2-json",
            "--base-url",
            url,
        ]);
        assert!(!result.status.success());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("SYNTHETIC_SECRET"));
    }
    assert!(!client
        .run(&[
            "models",
            "--json",
            "--format",
            "codex-json",
            "--base-url",
            "https://api.example.com/v1"
        ])
        .status
        .success());
    assert!(!client.dir.path().join("requests.log").exists());
}

#[test]
fn opencode_exports_reuse_saved_api_url_and_select_only_catalog_models() {
    let client = Client::configured();
    assert!(client
        .run(&["configure", "--api-url", "https://api.example.com/v1/"])
        .status
        .success());
    let v1 = client.run(&[
        "models",
        "--json",
        "--format",
        "opencode-v1-json",
        "--model",
        "exetrouter/gpt-test",
    ]);
    assert!(
        v1.status.success(),
        "{}",
        String::from_utf8_lossy(&v1.stderr)
    );
    let v1: serde_json::Value = serde_json::from_slice(&v1.stdout).unwrap();
    assert_eq!(
        v1["provider"]["exetrouter"]["options"]["baseURL"],
        "https://api.example.com/v1"
    );
    assert_eq!(v1["model"], "exetrouter/gpt-test");
    let v2 = client.run(&[
        "models",
        "--json",
        "--format",
        "opencode-v2-json",
        "--model",
        "exetrouter/gpt-other",
        "--base-url",
        "http://127.0.0.1:8787/v1",
    ]);
    assert!(v2.status.success());
    let v2: serde_json::Value = serde_json::from_slice(&v2.stdout).unwrap();
    assert_eq!(
        v2["providers"]["exetrouter"]["settings"]["baseURL"],
        "http://127.0.0.1:8787/v1"
    );
    assert_eq!(
        v2["model"],
        serde_json::json!({"providerID":"exetrouter","model":"gpt-other"})
    );
    let default = client.run(&["models", "--json", "--format", "opencode-v2-json"]);
    assert!(default.status.success());
    assert!(serde_json::from_slice::<serde_json::Value>(&default.stdout)
        .unwrap()
        .get("model")
        .is_none());
    assert!(!client
        .run(&[
            "models",
            "--json",
            "--format",
            "opencode-v2-json",
            "--model",
            "exetrouter/unavailable-model"
        ])
        .status
        .success());
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(client.dir.path().join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["host"], "localhost");
    assert_eq!(saved["api_url"], "https://api.example.com/v1");
}

#[test]
fn standalone_doctor_decrypts_client_labels_with_the_profile_key_or_hides_them() {
    use base64::Engine;
    use chacha20poly1305::{
        aead::{Aead, KeyInit, Payload},
        XChaCha20Poly1305, XNonce,
    };

    let client = Client::new();
    let state = client.dir.path().join("standalone");
    let profile = client.dir.path().join("config.json");
    let key_path = state.join("privacy.key");
    fs::write(
        &profile,
        serde_json::to_vec(&serde_json::json!({
            "mode":"standalone", "state_dir":state, "listen":"127.0.0.1:8787"
        }))
        .unwrap(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        client
            .command()
            .env("EXR_PRIVACY_KEY", &key_path)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["account", "list", "--json"]).status.success());
    let conn = rusqlite::Connection::open(state.join("state.sqlite")).unwrap();
    let vault = exetrouter::oauth::Vault::new(
        fs::read(state.join("oauth.key"))
            .unwrap()
            .try_into()
            .unwrap(),
    );
    let account = exetrouter::oauth::save(
        &conn,
        &vault,
        "synthetic-account",
        &exetrouter::oauth::Credentials {
            access_token: "synthetic-access".into(),
            refresh_token: "synthetic-refresh".into(),
        },
        2_000_000_000,
    )
    .unwrap();
    let nonce = [7; 24];
    let encrypted = XChaCha20Poly1305::new((&[3; 32]).into())
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: b"Nix workstation",
                aad: b"exetrouter/private/v1\0\"standalone\"\0token-name",
            },
        )
        .unwrap();
    let name = format!(
        "exrp1:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD
            .encode([nonce.to_vec(), encrypted].concat())
    );
    conn.execute("INSERT INTO access_tokens(id,user_id,name,digest,created_at,expires_at) SELECT 'tok_synthetic',id,?1,X'01',0,2000000000 FROM users", [&name]).unwrap();
    conn.execute("INSERT INTO usage_events(at_utc,user_id,token_id,account_id,api_surface,model,status,request_id) SELECT strftime('%s','now'),id,'tok_synthetic',?1,'responses','synthetic','completed','synthetic-request' FROM users", [account]).unwrap();

    for (key, mode, expected) in [
        ([3; 32], 0o600, "Nix workstation"),
        ([4; 32], 0o600, "Label unavailable"),
        ([3; 32], 0o644, "Label unavailable"),
    ] {
        fs::write(&key_path, key).unwrap();
        fs::set_permissions(&key_path, fs::Permissions::from_mode(mode)).unwrap();
        let json = run(&["doctor", "--json"]);
        let report: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
        assert_eq!(
            report["quota_accounts"][0]["clients"]["rows"][0]["name"],
            expected
        );
        let human = run(&["doctor"]);
        assert!(String::from_utf8_lossy(&human.stdout).contains("Standalone API:"));
        for output in [&json, &human] {
            assert!(!String::from_utf8_lossy(&output.stdout).contains("exrp1:"));
            assert!(!String::from_utf8_lossy(&output.stderr).contains("exrp1:"));
        }
    }
    let stored: String = conn
        .query_row("SELECT name FROM access_tokens", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        stored, name,
        "diagnostics must not rewrite encrypted labels"
    );
    assert!(!client.dir.path().join("requests.log").exists());
}

#[test]
fn standalone_account_disable_changes_oauth_state_without_personal_preferences() {
    let client = Client::new();
    let state = client.dir.path().join("standalone");
    let prefix = ["--standalone", "--state-dir", state.to_str().unwrap()];
    let run = |arguments: &[&str]| {
        let mut command = client.command();
        command.args(prefix).args(arguments).output().unwrap()
    };
    assert!(run(&["account", "list", "--json"]).status.success());
    let conn = rusqlite::Connection::open(state.join("state.sqlite")).unwrap();
    conn.execute("INSERT INTO oauth_accounts(account_id,state,encrypted_credentials,expires_at,created_at) VALUES('synthetic','active',X'1234',2000000000,0)", []).unwrap();
    let output = run(&["account", "disable", "1", "--yes", "--json"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({"disabled":true})
    );
    assert_eq!(
        conn.query_row(
            "SELECT state,hex(encrypted_credentials) FROM oauth_accounts",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        )
        .unwrap(),
        ("disabled".into(), "1234".into())
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM account_preferences", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(!client.dir.path().join("requests.log").exists());
}

#[test]
fn account_cli_rejects_personal_availability_rules_and_manual_redemption_before_mutation() {
    let client = Client::configured();
    for arguments in [
        vec!["account", "set", "1", "--enabled", "false"],
        vec!["account", "enable", "1"],
        vec!["account", "disable", "1", "--yes"],
    ] {
        assert!(!client.run(&arguments).status.success());
    }
    let help = client.run(&["account", "--help"]);
    let help = String::from_utf8_lossy(&help.stdout);
    for retired in ["enable", "set"] {
        assert!(!help
            .lines()
            .any(|line| line.split_whitespace().next() == Some(retired)));
    }
    let output = client.run(&[
        "account",
        "set",
        "1",
        "--priority",
        "-255",
        "--switch-at",
        "20",
        "--switch-at-short",
        "off",
        "--switch-at-weekly",
        "15",
        "--json",
    ]);
    assert!(!output.status.success());
    assert!(!client.run(&["limits", "reset", "1"]).status.success());
    let reset = client.run(&["account", "reset", "1"]);
    assert!(!reset.status.success());
    assert!(String::from_utf8_lossy(&reset.stderr).contains("requires standalone mode"));
    for (flag, value) in [
        ("--priority", "256"),
        ("--switch-at", "101"),
        ("--priority", "off"),
    ] {
        assert!(!client
            .run(&["account", "set", "1", flag, value])
            .status
            .success());
    }
    assert!(!client.dir.path().join("requests.log").exists());
}

#[test]
fn standalone_reset_requires_interactive_confirmation_before_opening_state() {
    let client = Client::configured();
    let state = client.dir.path().join("reset-uninitialized");
    for (flag, message) in [
        (None, "requires an interactive local terminal"),
        (Some("--json"), "--json is not supported"),
        (Some("--yes"), "unexpected argument"),
    ] {
        let output = client
            .command()
            .args([
                "--standalone",
                "--state-dir",
                state.to_str().unwrap(),
                "account",
                "reset",
                "1",
            ])
            .args(flag)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    }
    assert!(!state.exists());
    assert!(!client.dir.path().join("requests.log").exists());
}

#[test]
fn dashboard_retired_routing_shortcuts_do_not_mutate() {
    let client = Client::configured();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Automatic");
    std::thread::sleep(std::time::Duration::from_millis(200));
    dashboard.send(b"SPcDL");
    assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
        .unwrap()
        .contains("account_set"));
    dashboard.quit();
}

#[test]
fn unsupported_remote_rules_are_explained_without_sending_a_mutation() {
    let client = Client::configured();
    let path = client.dir.path().join("ssh");
    let script = fs::read_to_string(&path)
        .unwrap()
        .replace("\"capabilities\":{\"account_routing_rules\":1},", "");
    fs::write(&path, script).unwrap();
    let output = client.run(&["account", "set", "1", "--switch-at", "20"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"));
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Automatic");
    std::thread::sleep(std::time::Duration::from_millis(200));
    dashboard.send(b"S");
    dashboard.quit();
    assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
        .unwrap()
        .contains("account_set"));
    assert!(!client
        .run(&["account", "set", "1", "--enabled", "false"])
        .status
        .success());
    let requests = fs::read_to_string(client.dir.path().join("requests.log")).unwrap();
    assert!(!requests.contains("account_set"));
}

#[test]
fn dashboard_operator_activation_lock_cannot_be_bypassed() {
    let client = Client::configured();
    let path = client.dir.path().join("ssh");
    let script = fs::read_to_string(&path)
        .unwrap()
        .replace("\"locked\":false", "\"locked\":true");
    fs::write(&path, script).unwrap();
    let mut dashboard = Dashboard::start(client.command());
    dashboard.wait("Locked");
    std::thread::sleep(std::time::Duration::from_millis(200));
    dashboard.send(b"DL");
    dashboard.send(b"\r");
    dashboard.wait("Account details");
    dashboard.send(b"\rDL");
    dashboard.dismiss("Account details");
    dashboard.quit();
    assert!(!fs::read_to_string(client.dir.path().join("requests.log"))
        .unwrap()
        .contains("account_set"));
}
