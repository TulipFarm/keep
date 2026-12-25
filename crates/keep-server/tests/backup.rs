#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use common::live::{Server, Storage};
use keep_sqlite::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

fn scope() -> Value {
    json!({ "user": "priya", "project": "notes" })
}

fn page(n: usize) -> Value {
    json!({ "scope": scope(), "path": format!("/topics/n{n}.md"), "text": format!("- Note {n}.\n") })
}

fn backup(storage: &Storage, file: &str) -> Output {
    let dir = storage.sqlite.as_ref().map(|(dir, _)| dir.path());
    Command::new(env!("CARGO_BIN_EXE_keep"))
        .args(["backup", file])
        .envs(storage.envs.iter().cloned())
        .env("KEEP_HOME", dir.unwrap_or("/nowhere".as_ref()))
        .current_dir(dir.unwrap_or("/tmp".as_ref()))
        .output()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_taken_during_writes_restores_what_was_answered_before_it() {
    let storage = Storage::sqlite();
    let dir = storage.sqlite_file().parent().unwrap().to_owned();
    let s = Arc::new(Server::start(&storage, "", &[]));
    for (id, text) in [
        ("kept", "Priya works at Zephyr in Lisbon."),
        ("gone", "Priya once lived in Reykjavik."),
    ] {
        let args = json!({ "scope": scope(), "source_id": id, "text": text });
        s.ok("knowledge/ingest", args).await;
    }
    let args = json!({ "scope": scope(), "source_id": "gone" });
    s.ok("knowledge/forget_source", args).await;

    let (stop, answered) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    let writer = {
        let (s, stop, answered) = (s.clone(), stop.clone(), answered.clone());
        tokio::spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                let n = answered.load(Ordering::SeqCst);
                s.ok("memory/write", page(n)).await;
                answered.fetch_add(1, Ordering::SeqCst);
            }
        })
    };
    while answered.load(Ordering::SeqCst) < 40 {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let before = answered.load(Ordering::SeqCst);
    let made = tokio::task::block_in_place(|| backup(&storage, "copy.db"));
    assert!(made.status.success(), "{made:?}");
    stop.store(true, Ordering::SeqCst);
    writer.await.unwrap();
    s.ok("memory/write", page(9_999)).await;

    let copy = dir.join("copy.db");
    assert!(String::from_utf8_lossy(&made.stdout).contains("copy.db"));
    let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let bytes = std::fs::read(&copy).unwrap();
    let text = String::from_utf8_lossy(&bytes).to_lowercase();
    assert!(text.contains("zephyr") && !text.contains("reykjavik"));
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .filter(|f| f.starts_with("copy"))
        .collect();
    assert_eq!(left, ["copy.db"]);

    let again = backup(&storage, "copy.db");
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));
    assert_eq!(std::fs::read(&copy).unwrap(), bytes);

    drop(Arc::try_unwrap(s).ok().unwrap());
    assert!(dir.join("keep.db-wal").metadata().unwrap().len() > 0);
    std::fs::rename(&copy, storage.sqlite_file()).unwrap();
    for _ in 0..2 {
        let s = Server::start(&storage, "", &[]);
        for n in 0..before {
            let args = json!({ "scope": scope(), "path": format!("/topics/n{n}.md") });
            let read = s.ok("memory/read", args).await;
            assert_eq!(read["text"], format!("- Note {n}.\n"));
        }
        let args = json!({ "scope": scope(), "path": "/topics/n9999.md" });
        let (status, _) = s.call(common::live::ADMIN, "memory/read", args).await;
        assert_eq!(status, 404, "written after the backup");
        let args = json!({ "scope": scope(), "query": "Where does Priya work?" });
        let found = s.ok("knowledge/search", args).await.to_string();
        assert!(found.contains("Zephyr") && !found.contains("Reykjavik"));
        let args = json!({ "scope": scope(), "path": "/topics/after.md", "text": "- after\n" });
        let (status, _) = s.call(common::live::ADMIN, "memory/write", args).await;
        assert!(status == 200 || status == 409, "{status}");
    }
    let db = Connection::open_with_flags(storage.sqlite_file(), OpenFlags::SQLITE_OPEN_READ_ONLY);
    let ok: String = db
        .unwrap()
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
}

#[test]
fn a_backup_that_cannot_be_made_says_what_to_do() {
    let storage = Storage::sqlite();
    let missing = backup(&storage, "copy.db");
    assert!(!missing.status.success());
    let why = String::from_utf8_lossy(&missing.stderr).into_owned();
    assert!(why.contains("keep.db"), "{why}");
    let files = std::fs::read_dir(storage.sqlite_file().parent().unwrap());
    assert_eq!(files.unwrap().count(), 0, "nothing is created");

    for (envs, want) in [
        (vec![("KEEP_STORAGE", "in-memory")], "in memory"),
        (
            vec![
                ("KEEP_STORAGE", "postgres-vector"),
                (
                    "KEEP_POSTGRES_URL",
                    "postgres://priya:hidden@db.example/keep",
                ),
            ],
            "pg_dump",
        ),
    ] {
        let storage = Storage {
            envs: envs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            sqlite: None,
            postgres: None,
            qdrant: None,
        };
        let refused = backup(&storage, "copy.db");
        assert!(!refused.status.success());
        let why = String::from_utf8_lossy(&refused.stderr).into_owned();
        assert!(why.contains(want), "{why}");
        assert!(!why.contains("hidden"), "{why}");
    }
}
