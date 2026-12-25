#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use common::Session;
use serde_json::{Value, json};

const BUNDLED: &str = "postgres://keep:keep-local-only@127.0.0.1:1/keep";
const TOKEN: &str = "recovery-test-token";

const DOCKER: &str = r#"#!/bin/sh
D="$(dirname "$0")"
echo "$*" >> "$D/calls"
case "$*" in
  info*) [ ! -f "$D/no-docker" ] ;;
  "volume inspect"*) [ -f "$D/volume" ] ;;
  *" up "*) touch "$D/volume" "$D/running" ;;
  *" ps "*) [ -f "$D/running" ] && echo postgres; exit 0 ;;
esac
"#;

struct Install {
    dir: tempfile::TempDir,
    port: u16,
}

impl Install {
    fn new() -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("bin")).unwrap();
        let it = Self { dir, port };
        it.write(
            "env",
            &format!(
                "KEEP_API_TOKEN={TOKEN}\nKEEP_STORAGE=in-memory\nKEEP_USER=alex\n\
                 KEEP_BIND=127.0.0.1:{port}\nKEEP_SERVER_URL=http://127.0.0.1:{port}\n\
                 KEEP_EMBEDDER=hash\nKEEP_DATA_DIR={}\n",
                it.path("data").display()
            ),
        );
        it
    }

    fn with_docker(files: &[&str]) -> Self {
        let it = Self::new();
        it.write(
            "env",
            &format!("{}KEEP_POSTGRES_URL={BUNDLED}\n", it.read("env")),
        );
        it.write("compose.yaml", "name: keep-db\n");
        it.write("bin/docker", DOCKER);
        let docker = it.path("bin/docker");
        std::fs::set_permissions(docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        for f in files {
            it.write(&format!("bin/{f}"), "");
        }
        it
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.path(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn envs(&self) -> Vec<(String, String)> {
        let home = self.dir.path().display().to_string();
        let path = std::env::var("PATH").unwrap();
        vec![
            ("HOME".into(), home.clone()),
            ("KEEP_HOME".into(), home.clone()),
            ("KEEP_API_TOKEN".into(), TOKEN.into()),
            ("PATH".into(), format!("{home}/bin:{path}")),
        ]
    }

    fn agent_at(&self, url: &str) -> Session {
        let envs = self.envs();
        let envs: Vec<_> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut s = Session::spawn(&["--user", "alex", "mcp", "--server", url], &envs);
        s.initialize();
        s
    }

    fn agent(&self) -> Session {
        self.agent_at(&format!("http://127.0.0.1:{}", self.port))
    }

    fn init(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_keep"))
            .arg("init")
            .args(args)
            .envs(self.envs())
            .output()
            .unwrap()
    }

    fn pid(&self) -> Option<String> {
        let pid = self.read("keep.pid").trim().to_owned();
        (!pid.is_empty()).then_some(pid)
    }

    fn starts(&self) -> usize {
        self.read("keep.log").matches("listening on").count()
    }

    fn answers(&self) -> bool {
        std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok()
    }

    fn kill(&self) {
        let Some(pid) = self.pid() else { return };
        let _ = Command::new("kill").args(["-9", &pid]).status();
        let end = Instant::now() + Duration::from_secs(10);
        while self.answers() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        self.kill();
    }
}

fn note(n: usize) -> Value {
    json!({ "path": format!("/topics/{n}.md"), "text": format!("- Fact {n}.\n") })
}

#[test]
fn many_agents_calling_a_stopped_keep_start_exactly_one() {
    let it = Install::new();
    let mut agents: Vec<_> = (0..5).map(|_| it.agent()).collect();
    assert!(!it.answers());
    std::thread::scope(|s| {
        for (n, agent) in agents.iter_mut().enumerate() {
            s.spawn(move || assert_eq!(agent.call("memory_write", note(n))["created"], true));
        }
    });
    assert_eq!(it.starts(), 1, "{}", it.read("keep.log"));
    let text = agents[0].call("memory_context", json!({}))["text"].to_string();
    for n in 0..5 {
        assert!(text.contains(&format!("Fact {n}.")), "{text}");
    }

    it.kill();
    assert!(!it.answers());
    assert_eq!(agents[1].call("memory_write", note(9))["created"], true);
    assert!(it.answers());

    drop(agents);
    std::thread::sleep(Duration::from_millis(300));
    assert!(it.answers(), "Keep must outlive the agent that started it");
}

#[test]
fn keep_init_reports_what_it_did() {
    let it = Install::new();
    let mut agent = it.agent();
    assert!(agent.tool_names().contains(&"keep_init".to_owned()));
    let first = agent.call("keep_init", json!({}));
    assert_eq!(first["status"], "ready");
    assert_eq!(first["actions"], json!(["started Keep"]));
    let again = agent.call("keep_init", json!({}));
    assert_eq!(again["status"], "ready");
    assert_eq!(again["actions"], json!([]));
    assert_eq!(it.starts(), 1);
}

#[test]
fn a_frozen_keep_is_restarted_by_keep_init() {
    let it = Install::new();
    let mut agent = it.agent();
    agent.call("keep_init", json!({}));
    let frozen = it.pid().unwrap();
    let stop = Command::new("kill").args(["-STOP", &frozen]).status();
    assert!(stop.unwrap().success());
    let done = agent.call("keep_init", json!({}));
    assert_eq!(done["actions"], json!(["restarted Keep"]));
    assert_ne!(it.pid().unwrap(), frozen);
    assert_eq!(agent.call("memory_write", note(1))["created"], true);
}

#[test]
fn a_paused_keep_stays_paused() {
    let it = Install::new();
    it.write("paused", "");
    let mut agent = it.agent();
    for (tool, args) in [("memory_write", note(1)), ("keep_init", json!({}))] {
        let e = agent.call_err(tool, args);
        assert_eq!(e["code"], "unavailable");
        assert_eq!(e["reason"], "KEEP_PAUSED");
        assert_eq!(e["retryable"], false);
        assert!(e["message"].to_string().contains("start.sh"), "{e}");
    }
    assert!(!it.answers());
}

#[test]
fn a_stopped_database_is_started_before_keep() {
    let it = Install::with_docker(&["volume"]);
    let mut agent = it.agent();
    let done = agent.call("keep_init", json!({}));
    assert_eq!(
        done["actions"],
        json!(["started the database", "started Keep"])
    );
    assert!(it.read("bin/calls").contains("-p keep-db"));
    assert_eq!(agent.call("memory_write", note(1))["created"], true);
}

#[test]
fn missing_data_stops_recovery_until_a_fresh_start_is_asked_for() {
    let it = Install::with_docker(&[]);
    let mut agent = it.agent();
    for (tool, args) in [("memory_write", note(1)), ("keep_init", json!({}))] {
        let e = agent.call_err(tool, args);
        assert_eq!(e["reason"], "DATABASE_MISSING");
        assert_eq!(e["retryable"], false);
        assert!(
            e["message"].to_string().contains("keep init --fresh"),
            "{e}"
        );
    }
    let plain = it.init(&[]);
    assert!(!plain.status.success());
    assert!(!it.read("bin/calls").contains(" up "));
    assert!(!it.path("bin/volume").exists());
    assert!(!it.answers());

    let fresh = it.init(&["--fresh"]);
    assert!(fresh.status.success(), "{fresh:?}");
    assert_eq!(agent.call("memory_write", note(1))["created"], true);
}

#[test]
fn a_missing_sqlite_file_is_not_replaced_until_a_fresh_start_is_asked_for() {
    let it = Install::new();
    it.write("env", &format!("{}KEEP_STORAGE=sqlite\n", it.read("env")));
    let mut agent = it.agent();
    let read = json!({ "path": "/topics/1.md" });
    assert_eq!(agent.call("memory_write", note(1))["created"], true);
    it.kill();
    assert_eq!(
        agent.call("memory_read", read.clone())["text"],
        "- Fact 1.\n"
    );
    it.kill();

    std::fs::rename(it.path("keep.db"), it.path("moved.db")).unwrap();
    for (tool, args) in [("memory_write", note(2)), ("keep_init", json!({}))] {
        let e = agent.call_err(tool, args);
        assert_eq!(e["reason"], "DATABASE_MISSING", "{e}");
        assert_eq!(e["retryable"], false);
        let message = e["message"].to_string();
        assert!(message.contains("keep init --fresh"), "{e}");
        assert!(message.contains("keep.db"), "{e}");
    }
    assert!(!it.init(&[]).status.success());
    let served = Command::new(env!("CARGO_BIN_EXE_keep"))
        .args(["--storage", "sqlite", "serve", "--bind"])
        .arg(format!("127.0.0.1:{}", it.port))
        .envs(it.envs())
        .output()
        .unwrap();
    assert!(!served.status.success());
    let why = String::from_utf8_lossy(&served.stderr);
    assert!(why.contains("keep init --fresh"), "{why}");
    assert!(!it.path("keep.db").exists());

    std::fs::rename(it.path("moved.db"), it.path("keep.db")).unwrap();
    assert_eq!(
        agent.call("memory_read", read.clone())["text"],
        "- Fact 1.\n"
    );
    it.kill();

    std::fs::remove_file(it.path("keep.db")).unwrap();
    assert!(it.path("keep.db-wal").exists());
    let fresh = it.init(&["--fresh"]);
    assert!(fresh.status.success(), "{fresh:?}");
    assert_eq!(agent.call_err("memory_read", read)["code"], "not_found");
    assert_eq!(agent.call("memory_write", note(1))["created"], true);
}

#[test]
fn problems_recovery_cannot_fix_are_named() {
    let it = Install::with_docker(&["volume", "no-docker"]);
    let e = it.agent().call_err("keep_init", json!({}));
    assert_eq!(e["reason"], "DOCKER_NOT_RUNNING");
    assert!(!it.answers());

    let it = Install::new();
    let _other = std::net::TcpListener::bind(("127.0.0.1", it.port)).unwrap();
    let e = it.agent().call_err("keep_init", json!({}));
    assert_eq!(e["reason"], "PORT_IN_USE");
    assert!(it.pid().is_none());
}

#[test]
fn a_server_this_install_does_not_own_is_never_started() {
    let it = Install::new();
    let elsewhere = Install::new();
    for url in [
        format!("http://127.0.0.1:{}", elsewhere.port),
        "http://keep.invalid:7357".to_owned(),
    ] {
        let mut agent = it.agent_at(&url);
        assert!(!agent.tool_names().contains(&"keep_init".to_owned()));
        let e = agent.call_err("memory_write", note(1));
        assert_eq!(e["reason"], "SERVER_UNREACHABLE");
    }
    assert!(!Path::new(&it.path("keep.pid")).exists());
    assert!(!it.answers());
}
