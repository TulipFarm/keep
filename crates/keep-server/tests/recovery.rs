#![cfg(unix)]

mod common;

use std::process::Command;
use std::time::Duration;

use common::install::Install;
use serde_json::{Value, json};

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
    assert!(!it.path("keep.pid").exists());
    assert!(!it.answers());
}
