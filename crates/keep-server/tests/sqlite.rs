mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::live::{ADMIN, Server, Storage, WAIT};
use serde_json::{Value, json};

const FAST: &[(&str, &str)] = &[("KEEP_JOB_PAUSE_MS", "0")];

fn scope(project: &str) -> Value {
    json!({ "user": "priya", "project": project })
}

fn healthy(storage: &Storage) {
    let db = storage.read_sqlite();
    let check: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let orphans: i64 = db
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(orphans, 0);
}

impl Server {
    async fn indexed(&self, project: &str) {
        let end = Instant::now() + WAIT;
        loop {
            let args = json!({ "scope": scope(project) });
            let body = self.ok("knowledge/status", args).await;
            if body["enrichment"]["state"] == "complete" {
                return;
            }
            assert!(Instant::now() < end, "{project} never finished: {body}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn write_until_killed(
    http: reqwest::Client,
    url: String,
    project: String,
) -> Vec<(String, String)> {
    let mut answered = Vec::new();
    for n in 0.. {
        let text = format!("- Priya {n} works at Zephyr {project}.\n");
        let path = format!("/topics/n{n}.md");
        let calls = [
            (
                "memory/write",
                json!({ "scope": scope(&project), "path": path, "text": text }),
            ),
            (
                "knowledge/ingest",
                json!({ "scope": scope(&project), "source_id": format!("{project}{path}"), "text": text }),
            ),
        ];
        for (route, args) in calls {
            let sent = http
                .post(format!("{url}/v1/{route}"))
                .bearer_auth(ADMIN)
                .json(&args)
                .send()
                .await;
            let Ok(reply) = sent else { return answered };
            let status = reply.status();
            let Ok(body) = reply.text().await else {
                return answered;
            };
            assert!(status.is_success(), "{route}: {body}");
            answered.push((route.to_owned(), path.clone()));
        }
        if n == 90 {
            break;
        }
    }
    answered
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_server_keeps_every_answered_write() {
    let storage = Storage::sqlite();
    let mut answered = Vec::new();
    for round in 0..8 {
        let s = Server::start(&storage, "", FAST);
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let project = format!("r{round}w{w}");
                let task = write_until_killed(s.http.clone(), s.url.clone(), project.clone());
                (project, tokio::spawn(task))
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(400 + round * 113)).await;
        drop(s);
        for (project, task) in writers {
            for (route, path) in task.await.unwrap() {
                answered.push((project.clone(), route, path));
            }
        }
        healthy(&storage);
    }
    assert!(answered.len() > 40, "only {} writes", answered.len());

    let s = Server::start(&storage, "", FAST);
    for (project, route, path) in &answered {
        if route == "memory/write" {
            let args = json!({ "scope": scope(project), "path": path });
            let file = s.ok("memory/read", args).await;
            let n = path.trim_matches(|c: char| !c.is_ascii_digit());
            let want = format!("- Priya {n} works at Zephyr {project}.\n");
            assert_eq!(file["text"], json!(want), "{file}");
        } else {
            let stored = format!(
                "SELECT count(*) FROM knowledge_sources WHERE id = '{project}{path}' AND partition_label = 'project:{project}'"
            );
            assert_eq!(storage.number(&stored).await, 1, "{project} {path}");
        }
    }
    let projects: std::collections::BTreeSet<_> = answered.iter().map(|a| a.0.clone()).collect();
    for project in projects {
        s.indexed(&project).await;
    }
    drop(s);
    healthy(&storage);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_server_may_use_the_file() {
    let mut storage = Storage::sqlite();
    let s = Server::start(&storage, "", FAST);
    let file = storage.sqlite_file().to_owned();

    let refused = |storage: &Storage| {
        let began = Instant::now();
        let why = Server::try_start(storage, "", FAST).err().unwrap();
        assert!(began.elapsed() < Duration::from_secs(10), "{why}");
        assert!(why.contains("keep.db"), "{why}");
        assert!(why.contains("already in use"), "{why}");
        assert!(why.contains("keep mcp --server"), "{why}");
    };
    refused(&storage);
    #[cfg(unix)]
    {
        let link = file.parent().unwrap().join("link.db");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        storage.envs[1].1 = link.to_str().unwrap().into();
        refused(&storage);
        storage.envs[1].1 = file.to_str().unwrap().into();
    }

    let args = json!({ "scope": scope("notes"), "path": "/topics/a.md", "text": "- kept\n" });
    s.ok("memory/write", args).await;
    drop(s);
    let s = Server::start(&storage, "", FAST);
    let args = json!({ "scope": scope("notes"), "path": "/topics/a.md" });
    assert_eq!(s.ok("memory/read", args).await["text"], "- kept\n");
}

fn word(n: usize) -> String {
    let mut seed = (n as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (0..8)
        .flat_map(|_| {
            seed ^= seed >> 29;
            seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let pick = |set: &[u8], by: u64| set[(by % set.len() as u64) as usize] as char;
            [pick(b"bdfgklmnprtvz", seed >> 40), pick(b"aou", seed >> 20)]
        })
        .chain(['k'])
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn forgotten_text_leaves_no_bytes_in_the_files() {
    let storage = Storage::sqlite();
    let s = Arc::new(Server::start(&storage, "", FAST));
    let kept = "Lena keeps bees near Porto. ";
    let text = |n: usize| {
        let secret = word(n);
        let filler = kept.repeat(n * n * 7 % 190);
        format!("Priya{secret} works at {secret}. {filler} The {secret} plan is late. {filler}")
    };
    let ids = |from: usize, to: usize| (from..to).map(|n| format!("doc-{n}")).collect::<Vec<_>>();
    for batch in 0..4 {
        let documents: Vec<Value> = (batch * 40..batch * 40 + 40)
            .map(|n| json!({ "source_id": format!("doc-{n}"), "text": text(n) }))
            .collect();
        let args = json!({ "scope": scope("notes"), "documents": documents });
        s.ok("knowledge/ingest_batch", args).await;
    }
    s.indexed("notes").await;
    let mut latest = std::collections::BTreeMap::new();
    for n in 160..200 {
        let secret = word(n);
        let path = format!("/topics/n{}.md", n % 7);
        let mut lines = String::new();
        for i in 0..n % 90 {
            lines.push_str(&format!("- note {i}: {kept}\n"));
        }
        let args = json!({ "scope": scope("notes"), "path": path, "text": format!("{lines}- the {secret} plan\n"),
                           "expected_revision_id": latest.get(&path) });
        let written = s.ok("memory/write", args).await;
        latest.insert(path, written["revisionId"].clone());
    }

    let searching = {
        let s = s.clone();
        tokio::spawn(async move {
            loop {
                let args =
                    json!({ "scope": scope("notes"), "query": "Who keeps bees near Porto?" });
                s.call(ADMIN, "knowledge/search", args).await;
            }
        })
    };
    let gone = |numbers: &[usize]| {
        for &n in numbers {
            let secret = word(n);
            assert_eq!(storage.sqlite_files_with(&secret[4..]), [""; 0], "{n}");
        }
    };
    let present = |n: usize| !storage.sqlite_files_with(&word(n)[4..]).is_empty();
    assert!((0..200).all(present), "the check cannot see stored text");

    let mut forgotten: Vec<usize> = Vec::new();
    for n in (0..60).rev().step_by(3) {
        let args = json!({ "scope": scope("notes"), "source_id": format!("doc-{n}") });
        s.ok("knowledge/forget_source", args).await;
        forgotten.push(n);
        gone(&[n]);
    }
    let args = json!({ "scope": scope("notes"), "source_ids": ids(60, 120) });
    s.ok("knowledge/forget_sources", args).await;
    forgotten.extend(60..120);
    gone(&forgotten);
    for n in 120..140 {
        let args = json!({ "scope": scope("notes"), "source_id": format!("doc-{n}"),
                           "text": "Tomas moved.", "replace": true });
        s.ok("knowledge/ingest", args).await;
        forgotten.push(n);
        gone(&[n]);
    }
    for n in 160..200 {
        let args = json!({ "scope": scope("notes"), "text": word(n) });
        s.ok("memory/forget", args).await;
        forgotten.push(n);
        gone(&[n]);
    }
    gone(&forgotten);
    assert!((140..160).all(present), "other documents were erased");
    let args = json!({ "scope": scope("notes"), "confirm": "user:priya/project:notes" });
    s.ok("scope/delete", args).await;
    gone(&(0..200).collect::<Vec<_>>());
    searching.abort();
    healthy(&storage);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn other_users_cannot_read_the_files() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let mut storage = Storage::sqlite();
    let dir = storage.sqlite_file().parent().unwrap().join("new/keep");
    let file = dir.join("keep.db");
    storage.envs[1].1 = file.to_str().unwrap().into();
    let write = |path: &str| json!({ "scope": scope("notes"), "path": path, "text": "- kept\n" });
    let checked = |when: &str| {
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|f| f.unwrap().path())
            .collect();
        assert!(names.len() >= 4, "{names:?}");
        for path in names {
            assert_eq!(mode(&path), 0o600, "{when}: {}", path.display());
        }
    };
    let s = Server::start(&storage, "", FAST);
    s.ok("memory/write", write("/topics/a.md")).await;
    assert_eq!(mode(&dir), 0o700);
    checked("new file");
    drop(s);
    for f in std::fs::read_dir(&dir).unwrap() {
        let open = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(f.unwrap().path(), open).unwrap();
    }
    let s = Server::start(&storage, "", FAST);
    s.ok("memory/write", write("/topics/b.md")).await;
    checked("file that was open to others");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_keep_cannot_use_is_refused_and_left_alone() {
    let storage = Storage::sqlite();
    let file = storage.sqlite_file().to_owned();
    let refused = |want: &str| {
        let before = std::fs::read(&file).unwrap();
        let why = Server::try_start(&storage, "", FAST).err().unwrap();
        assert!(why.contains(want), "{why}");
        assert!(why.contains("keep.db"), "{why}");
        assert_eq!(std::fs::read(&file).unwrap(), before, "the file changed");
    };
    std::fs::write(&file, "Shopping list: milk, eggs, bread.\n".repeat(200)).unwrap();
    refused("not a Keep database");

    std::fs::remove_file(&file).unwrap();
    let other = keep_sqlite::rusqlite::Connection::open(&file).unwrap();
    other
        .execute_batch("CREATE TABLE recipes (id INTEGER PRIMARY KEY, title TEXT)")
        .unwrap();
    drop(other);
    refused("not a Keep database");

    std::fs::remove_file(&file).unwrap();
    drop(Server::start(&storage, "", FAST));
    let newer = keep_sqlite::rusqlite::Connection::open(&file).unwrap();
    newer
        .execute_batch(
            "INSERT INTO keep_migrations (name, applied_at) VALUES ('knowledge_9999_later', 0);
             PRAGMA wal_checkpoint(TRUNCATE)",
        )
        .unwrap();
    drop(newer);
    refused("newer version of Keep");
}

#[tokio::test(flavor = "multi_thread")]
async fn other_calls_are_answered_while_a_large_import_is_stored() {
    let storage = Storage::sqlite();
    let s = Arc::new(Server::start(&storage, "", FAST));
    let args = json!({ "scope": scope("notes"), "source_id": "first",
                       "text": "Priya works at Zephyr." });
    s.ok("knowledge/ingest", args).await;
    let import = {
        let s = s.clone();
        tokio::spawn(async move {
            for batch in 0..4 {
                let documents: Vec<Value> = (0..1000)
                    .map(|n| {
                        json!({ "source_id": format!("b{batch}-{n}"),
                                "text": format!("Lena {n} keeps bees near Porto. ").repeat(60) })
                    })
                    .collect();
                let args = json!({ "scope": scope("archive"), "documents": documents });
                s.ok("knowledge/ingest_batch", args).await;
            }
        })
    };
    let (started, mut calls, mut slowest) = (Instant::now(), 0, Duration::ZERO);
    while !import.is_finished() {
        let began = Instant::now();
        let health = s.http.get(format!("{}/v1/health/ready", s.url)).send();
        assert!(health.await.unwrap().status().is_success());
        let args = json!({ "scope": scope("notes"), "query": "Where does Priya work?" });
        let found = s.ok("knowledge/search", args).await;
        assert!(!found["hits"].as_array().unwrap().is_empty(), "{found}");
        slowest = slowest.max(began.elapsed());
        calls += 1;
    }
    import.await.unwrap();
    assert!(calls >= 5, "only {calls} calls during the import");
    let whole = started.elapsed();
    assert!(slowest < whole / 8, "{slowest:?} of {whole:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_different_embedder_is_refused_until_the_vectors_are_rebuilt() {
    let storage = Storage::sqlite();
    let s = Server::start(&storage, "", FAST);
    let args = json!({ "scope": scope("notes"), "source_id": "a", "text": "Priya likes tea." });
    s.ok("knowledge/ingest", args).await;
    s.indexed("notes").await;
    drop(s);
    let other: &[(&str, &str)] = &[
        ("KEEP_EMBEDDER", "openai"),
        ("KEEP_EMBED_ENDPOINT", "http://127.0.0.1:9/v1"),
        ("KEEP_EMBED_MODEL", "other"),
        ("KEEP_EMBED_DIMENSIONS", "64"),
    ];
    let why = Server::try_start(&storage, "", other).err().unwrap();
    assert!(why.contains("was built with"), "{why}");
    let s = Server::start(&storage, "", FAST);
    let args = json!({ "scope": scope("notes"), "query": "tea" });
    let found = s.ok("knowledge/search", args).await;
    assert!(!found["hits"].as_array().unwrap().is_empty(), "{found}");
}
