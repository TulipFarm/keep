#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use common::install::{Install, TOKEN};
use serde_json::json;

fn sqlite() -> Install {
    let it = Install::new();
    it.write("env", &format!("{}KEEP_STORAGE=sqlite\n", it.read("env")));
    it
}

fn doctor(it: &Install) -> (bool, String) {
    let out = it.keep(&["doctor"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains(TOKEN), "{text}");
    assert!(!text.contains("agent-secret"), "{text}");
    (out.status.success(), text)
}

fn failed(it: &Install, check: &str, problem: &str, fix: &str) {
    let (ok, text) = doctor(it);
    assert!(!ok, "{text}");
    let at = text
        .lines()
        .position(|l| l.starts_with("FAIL") && l.contains(check));
    let at = at.unwrap_or_else(|| panic!("no failure for {check}:\n{text}"));
    let said: Vec<_> = text.lines().skip(at).take(2).collect();
    assert!(said[0].contains(problem), "{text}");
    assert!(
        said[1].contains("Fix:") && said[1].contains(fix),
        "{fix}:\n{text}"
    );
}

fn save(it: &Install) {
    let args = json!({ "source_id": "a", "text": "Priya works at Zephyr." });
    it.agent().call("knowledge_ingest", args);
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(d) = dirs.pop() {
        for f in std::fs::read_dir(d).unwrap() {
            let path = f.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                out.insert(path.display().to_string(), bytes);
            }
        }
    }
    out
}

fn connect(it: &Install, url: &str, token: &str, command: &str) {
    let args = json!(["--user", "alex", "mcp", "--server", url]);
    let env = json!({ "KEEP_API_TOKEN": token });
    let entry = json!({ "command": command, "args": args, "env": env });
    let claude = json!({ "mcpServers": { "keep": entry }, "other": "agent-secret" });
    it.write(".claude.json", &claude.to_string());
    for dir in [".codex", ".copilot", ".config/opencode"] {
        std::fs::create_dir_all(it.path(dir)).unwrap();
    }
    it.write(
        ".codex/config.toml",
        &format!(
            "model = \"x\"\n[mcp_servers.keep]\ncommand = \"{command}\"\nargs = {args}\n\
             env = {{ KEEP_API_TOKEN = \"{token}\" }}\n"
        ),
    );
    let copilot = json!({ "mcpServers": { "keep": entry } });
    it.write(".copilot/mcp-config.json", &copilot.to_string());
    let command = json!([command, "--user", "alex", "mcp", "--server", url]);
    let opencode =
        json!({ "mcp": { "keep": { "type": "local", "command": command, "environment": env } } });
    it.write(".config/opencode/opencode.json", &opencode.to_string());
}

#[test]
fn a_working_install_passes_every_check_and_nothing_changes() {
    let it = sqlite();
    assert!(it.init(&[]).status.success());
    let url = format!("http://127.0.0.1:{}", it.port);
    connect(&it, &url, TOKEN, env!("CARGO_BIN_EXE_keep"));
    let (ok, text) = doctor(&it);
    assert!(
        ok && text.contains("Search by meaning is not checked"),
        "{text}"
    );
    save(&it);
    let before = files(it.dir.path());
    let (ok, text) = doctor(&it);
    assert!(ok, "{text}");
    assert!(!text.contains("FAIL"), "{text}");
    assert!(text.contains("by words and by meaning"), "{text}");
    for check in [
        "storage",
        "server",
        "token",
        "search",
        "Claude Code",
        "Codex",
        "Copilot CLI",
        "OpenCode",
    ] {
        let passed = text
            .lines()
            .any(|l| l.starts_with("ok") && l.contains(check));
        assert!(passed, "{check}:\n{text}");
    }
    assert!(text.contains("warn  service"), "{text}");
    assert_eq!(it.starts(), 1);
    let after = files(it.dir.path());
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>()
    );
    for (name, bytes) in before {
        if !name.contains("keep.db") && !name.ends_with("keep.log") {
            assert!(after[&name] == bytes, "{name} changed");
        }
    }
}

#[test]
fn a_keep_that_is_not_running_is_reported_and_left_alone() {
    let it = sqlite();
    failed(&it, "server", "not running", "keep init");
    assert!(!it.answers());
    assert!(!it.path("keep.db").exists() && !it.path("keep.db.lock").exists());

    it.write("paused", "");
    failed(&it, "server", "stopped on purpose", "start.sh");
    std::fs::remove_file(it.path("paused")).unwrap();

    assert!(it.init(&[]).status.success());
    let frozen = it.pid().unwrap();
    let stop = Command::new("kill").args(["-STOP", &frozen]).status();
    assert!(stop.unwrap().success());
    failed(&it, "server", "not ready", "keep init");
    assert_eq!(it.pid().unwrap(), frozen);
    it.kill();

    std::fs::remove_file(it.path("keep.db")).unwrap();
    failed(&it, "storage", "keep.db", "keep init --fresh");
    assert!(!it.path("keep.db").exists());

    let _other = std::net::TcpListener::bind(("127.0.0.1", it.port)).unwrap();
    failed(&it, "server", "another program", "--port");
}

#[test]
fn database_problems_are_named() {
    let it = Install::with_docker(&["volume", "no-docker"]);
    failed(&it, "storage", "Docker is not running", "Start Docker");
    let it = Install::with_docker(&[]);
    failed(&it, "storage", "keep-db_postgres-data", "keep init --fresh");
    let it = Install::with_docker(&["volume"]);
    failed(&it, "storage", "database is stopped", "keep init");
    assert!(!it.read("bin/calls").contains(" up "));
}

#[test]
fn a_server_that_answers_can_still_be_wrong() {
    let it = sqlite();
    assert!(it.init(&[]).status.success());
    let env = it.read("env");
    it.write("env", &env.replace(TOKEN, "agent-secret"));
    failed(&it, "token", "refuses", "start.sh");
    it.kill();

    let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = dead.local_addr().unwrap().port();
    drop(dead);
    let it = Install::new();
    it.write(
        "env",
        &format!(
            "{}KEEP_EMBEDDER=openai\nKEEP_EMBED_ENDPOINT=http://127.0.0.1:{port}/v1\n\
             KEEP_EMBED_MODEL=m\nKEEP_EMBED_DIMENSIONS=8\n",
            it.read("env")
        ),
    );
    assert!(it.init(&[]).status.success());
    save(&it);
    failed(&it, "search", "embedding", "KEEP_EMBED_ENDPOINT");
}

#[test]
fn an_older_server_still_running_after_an_upgrade_is_reported() {
    let it = sqlite();
    let old = std::net::TcpListener::bind(("127.0.0.1", it.port)).unwrap();
    std::thread::spawn(move || {
        for conn in old.incoming() {
            let mut conn = conn.unwrap();
            let _ = conn.read(&mut [0; 4096]);
            let body = r#"{"name":"keep","version":"0.0.1","status":"ok"}"#;
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    failed(&it, "version", "0.0.1", "start.sh");
}

#[test]
fn an_agent_that_cannot_reach_keep_is_named() {
    let it = sqlite();
    assert!(it.init(&[]).status.success());
    let url = format!("http://127.0.0.1:{}", it.port);
    let keep = env!("CARGO_BIN_EXE_keep");
    let agents = [
        ("Claude Code", ".claude.json"),
        ("Codex", ".codex/config.toml"),
        ("Copilot CLI", ".copilot/mcp-config.json"),
        ("OpenCode", ".config/opencode/opencode.json"),
    ];
    for (agent, file) in agents {
        connect(&it, "http://127.0.0.1:9", TOKEN, keep);
        failed(&it, agent, "http://127.0.0.1:9", file);
        failed(&it, agent, "http://127.0.0.1:9", &url);
        connect(&it, &url, "agent-secret", keep);
        failed(&it, agent, "token", file);
        connect(&it, &url, TOKEN, "/nowhere/keep");
        failed(&it, agent, "/nowhere/keep", file);
    }

    connect(&it, "https://keep.example", TOKEN, keep);
    let (ok, text) = doctor(&it);
    assert!(ok, "another server is a choice, not a fault:\n{text}");
    assert!(text.contains("https://keep.example"), "{text}");

    it.write(".copilot/mcp-config.json", "{ // broken");
    failed(&it, "Copilot CLI", "cannot be read", "mcp-config.json");
    it.write(".copilot/mcp-config.json", "{}");
    let (ok, text) = doctor(&it);
    assert!(ok, "{text}");
    assert!(text.contains("warn  Copilot CLI"), "{text}");
}

#[test]
fn a_machine_without_keep_is_told_how_to_install_it() {
    let it = Install::new();
    std::fs::remove_file(it.path("env")).unwrap();
    failed(&it, "install", "no Keep", "install.sh");

    let server = sqlite();
    assert!(server.init(&[]).status.success());
    let url = format!("http://127.0.0.1:{}", server.port);
    it.write(
        "env",
        &format!("KEEP_SERVER_URL={url}\nKEEP_API_TOKEN={TOKEN}\nKEEP_USER=alex\n"),
    );
    let (ok, text) = doctor(&it);
    assert!(ok, "{text}");
    assert!(!text.contains("service"), "{text}");
    server.kill();
    failed(&it, "server", &url, "KEEP_SERVER_URL");
}
