use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use keep_server::auth::hash_hex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

const ADMIN: &str = "tok-admin";
const WAIT: Duration = Duration::from_secs(30);
const SCOPES: [(&str, &str); 6] = [
    ("alex", ""),
    ("alex", "api"),
    ("alex", "web"),
    ("alex2", ""),
    ("alex2", "api"),
    ("alex2", "web"),
];

struct Storage {
    envs: Vec<(String, String)>,
    postgres: Option<(String, String)>,
    qdrant: Option<(String, String)>,
}

impl Storage {
    fn all(test: &str) -> Vec<Self> {
        let mut out = vec![Self {
            envs: vec![("KEEP_STORAGE".into(), "in-memory".into())],
            postgres: None,
            qdrant: None,
        }];
        let Ok(pg) = std::env::var("KEEP_TEST_POSTGRES_URL") else {
            eprintln!("skipping Postgres: KEEP_TEST_POSTGRES_URL is not set");
            return out;
        };
        let qdrant = std::env::var("KEEP_TEST_QDRANT_URL").ok();
        if qdrant.is_none() {
            eprintln!("skipping Qdrant: KEEP_TEST_QDRANT_URL is not set");
        }
        let profiles = [("postgres-vector", None), ("postgres-qdrant", qdrant)];
        for (n, (profile, qdrant)) in profiles.into_iter().enumerate() {
            if n == 1 && qdrant.is_none() {
                continue;
            }
            let name = format!("keep_{test}_{}_{n}", std::process::id());
            let mut envs = vec![
                ("KEEP_STORAGE".into(), profile.into()),
                ("KEEP_POSTGRES_URL".into(), pg.clone()),
                ("KEEP_POSTGRES_SCHEMA".into(), name.clone()),
                ("KEEP_COLLECTION".into(), name.clone()),
            ];
            if let Some(q) = &qdrant {
                envs.push(("KEEP_QDRANT_URL".into(), q.clone()));
            }
            for (from, to) in [
                ("KEEP_TEST_POSTGRES_CA", "KEEP_POSTGRES_CA"),
                ("KEEP_TEST_QDRANT_CA", "KEEP_QDRANT_CA"),
                ("KEEP_TEST_QDRANT_API_KEY", "KEEP_QDRANT_API_KEY"),
            ] {
                if let Ok(v) = std::env::var(from) {
                    envs.push((to.into(), v));
                }
            }
            out.push(Self {
                envs,
                postgres: Some((pg.clone(), name.clone())),
                qdrant: qdrant.map(|q| (q, name)),
            });
        }
        out
    }

    async fn client(&self) -> Option<(tokio_postgres::Client, String)> {
        let (url, schema) = self.postgres.as_ref()?;
        let url = match std::env::var("KEEP_TEST_POSTGRES_CA") {
            Ok(ca) if !url.contains("sslrootcert") => {
                let sep = if url.contains('?') { '&' } else { '?' };
                format!("{url}{sep}sslrootcert={ca}")
            }
            _ => url.clone(),
        };
        Some((keep_postgres::connect(&url).await.unwrap(), schema.clone()))
    }

    async fn rows_with(&self, word: &str) -> Vec<String> {
        let Some((client, schema)) = self.client().await else {
            return Vec::new();
        };
        let tables = client
            .query(
                "SELECT table_name::text FROM information_schema.tables
                 WHERE table_schema = $1 AND table_type = 'BASE TABLE'",
                &[&schema],
            )
            .await
            .unwrap();
        let mut out = Vec::new();
        for table in tables {
            let table: String = table.get(0);
            let sql = format!(
                "SELECT to_jsonb(t)::text FROM {schema}.\"{table}\" t WHERE to_jsonb(t)::text LIKE $1"
            );
            for row in client.query(&sql, &[&format!("%{word}%")]).await.unwrap() {
                let row: String = row.get(0);
                out.push(format!("{table}: {row}"));
            }
        }
        out
    }

    async fn drop_all(&self) {
        if let Some((client, schema)) = self.client().await {
            client
                .batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
                .await
                .unwrap();
        }
        if let Some((url, name)) = &self.qdrant {
            let ca = std::env::var_os("KEEP_TEST_QDRANT_CA").map(|p| std::fs::read(p).unwrap());
            let key = std::env::var("KEEP_TEST_QDRANT_API_KEY").ok();
            let index = keep_qdrant::QdrantIndex::connect(url, key, ca.as_deref()).unwrap();
            let _ = index.delete_collection(name).await;
        }
    }
}

struct Server {
    child: Child,
    url: String,
    http: reqwest::Client,
    _dir: tempfile::TempDir,
}

impl Server {
    fn start(storage: &Storage, envs: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.toml");
        std::fs::write(&tokens, tokens_file()).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keep"));
        for (k, _) in std::env::vars() {
            if k.starts_with("KEEP_") {
                cmd.env_remove(k);
            }
        }
        let mut child = cmd
            .env("KEEP_EMBEDDER", "hash")
            .env("KEEP_API_TOKEN", ADMIN)
            .env("KEEP_TOKENS_FILE", &tokens)
            .env("KEEP_DATA_DIR", dir.path())
            .envs(storage.envs.iter().cloned())
            .envs(envs.iter().copied())
            .args(["serve", "--bind", "127.0.0.1:0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pipe = child.stderr.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self {
            child,
            url: listening(&lines),
            http: reqwest::Client::new(),
            _dir: dir,
        }
    }

    async fn call(&self, token: &str, route: &str, args: Value) -> (u16, Value) {
        let res = self
            .http
            .post(format!("{}/v1/{route}", self.url))
            .bearer_auth(token)
            .json(&args)
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.json().await.unwrap())
    }

    async fn ok(&self, route: &str, args: Value) -> Value {
        let (status, body) = self.call(ADMIN, route, args.clone()).await;
        assert_eq!(status, 200, "{route} {args}: {body}");
        body
    }

    async fn delete(&self, user: &str, project: &str) -> Value {
        let args = json!({ "scope": scope(user, project), "confirm": label(user, project) });
        self.ok("scope/delete", args).await
    }

    async fn dump(&self, user: &str, project: &str) -> Value {
        let scope = scope(user, project);
        let export = self.ok("memory/export", json!({ "scope": scope })).await;
        let list = self
            .ok(
                "memory/list",
                json!({ "scope": scope, "include_trashed": true }),
            )
            .await;
        let mut index = Vec::new();
        for level in 0..=2 {
            let args = json!({ "scope": scope, "level": level });
            let mut page = self.ok("knowledge/index", args).await;
            page.as_object_mut().unwrap().remove("generated_at");
            index.push(page);
        }
        let args = json!({ "scope": scope, "query": "Priya works at Zephyr" });
        let search = self.ok("knowledge/search", args).await;
        let status = self.ok("knowledge/status", json!({ "scope": scope })).await;
        json!({ "export": export, "list": list, "index": index, "hits": search["hits"],
                "status": status })
    }

    async fn dumps(&self) -> BTreeMap<String, Value> {
        let mut out = BTreeMap::new();
        for (user, project) in SCOPES {
            out.insert(label(user, project), self.dump(user, project).await);
        }
        out
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn listening(lines: &Receiver<String>) -> String {
    let end = Instant::now() + WAIT;
    let mut seen = Vec::new();
    while let Ok(line) = lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
        if line.contains("listening on")
            && let Some(at) = line.find("http://")
        {
            return line[at..].split_whitespace().next().unwrap().to_owned();
        }
        seen.push(line);
    }
    panic!("keep did not start:\n{}", seen.join("\n"));
}

fn tokens_file() -> String {
    let entry = |name: &str, projects: &str, permissions: &str| {
        format!(
            "[[token]]\nname = \"{name}\"\nsha256 = \"{}\"\nusers = [\"alex\"]\n\
             projects = [{projects}]\npersonal = true\npermissions = [{permissions}]\n",
            hash_hex(name)
        )
    };
    [
        entry("tok-writer", "\"*\"", "\"read\", \"write\""),
        entry("tok-api-admin", "\"api\"", "\"read\", \"admin\""),
        entry("tok-alex-admin", "\"*\"", "\"admin\""),
    ]
    .join("\n")
}

fn scope(user: &str, project: &str) -> Value {
    json!({ "user": user, "project": project })
}

fn label(user: &str, project: &str) -> String {
    match project {
        "" => format!("user:{user}"),
        p => format!("user:{user}/project:{p}"),
    }
}

fn marker(user: &str, project: &str) -> String {
    format!("Zephyr{}{}", user.to_uppercase(), project.to_uppercase())
}

async fn seed(s: &Server) {
    for (user, project) in SCOPES {
        let (at, mark) = (scope(user, project), marker(user, project));
        let kept = s
            .ok(
                "memory/write",
                json!({ "scope": at, "path": "/topics/notes.md", "idempotency_key": "notes",
                        "text": format!("- first {mark} note\n") }),
            )
            .await;
        s.ok(
            "memory/write",
            json!({ "scope": at, "path": "/topics/notes.md", "text": format!("- {mark} note\n"),
                    "expected_revision_id": kept["revisionId"] }),
        )
        .await;
        let binned = s
            .ok(
                "memory/write",
                json!({ "scope": at, "path": "/topics/bin.md", "text": format!("- old {mark}\n") }),
            )
            .await;
        s.ok(
            "memory/delete",
            json!({ "scope": at, "path": "/topics/bin.md",
                    "expected_revision_id": binned["revisionId"] }),
        )
        .await;
        for n in 0..3 {
            let args = json!({ "scope": at, "source_id": format!("{user}-{project}-doc-{n}"),
                               "title": format!("{mark} doc {n}"), "collection": "docs",
                               "text": format!("Priya works at {mark}. Document {n}.") });
            s.ok("knowledge/ingest", args).await;
        }
    }
}

fn view(dump: &Value) -> Value {
    let files: BTreeMap<&str, &str> = dump["export"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| Some((f["path"].as_str()?, f["text"].as_str()?)))
        .collect();
    let mut hits: Vec<&str> = dump["hits"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["text"].as_str())
        .collect();
    hits.sort_unstable();
    json!({ "files": files, "listed": dump["list"]["total"], "hits": hits,
            "sources": dump["index"][0]["coverage"]["sources"], "jobs": dump["status"] })
}

fn check_golden(now: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/scope_delete.json");
    let now = serde_json::to_string_pretty(now).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &now).unwrap();
    }
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(now, before, "run again with UPDATE_GOLDEN=1 to accept");
}

async fn refusals(s: &Server) {
    let before = s.dumps().await;
    let api = scope("alex", "api");
    let me = scope("alex", "");
    let cases = [
        (ADMIN, json!({ "scope": api }), 400),
        (ADMIN, json!({ "scope": api, "confirm": "" }), 400),
        (ADMIN, json!({ "scope": api, "confirm": "user:alex" }), 400),
        (ADMIN, json!({ "scope": me, "confirm": "user:alex2" }), 400),
        (
            ADMIN,
            json!({ "scope": api, "confirm": "user:alex/project:api", "all_projects": true }),
            400,
        ),
        (
            "tok-writer",
            json!({ "scope": api, "confirm": "user:alex/project:api" }),
            403,
        ),
        (
            "tok-api-admin",
            json!({ "scope": scope("alex", "web"), "confirm": "user:alex/project:web" }),
            403,
        ),
        (
            "tok-api-admin",
            json!({ "scope": me, "confirm": "user:alex", "all_projects": true }),
            403,
        ),
        (
            "tok-alex-admin",
            json!({ "scope": scope("alex2", ""), "confirm": "user:alex2", "all_projects": true }),
            403,
        ),
    ];
    for (token, args, want) in cases {
        let (status, body) = s.call(token, "scope/delete", args.clone()).await;
        assert_eq!(status, want, "{token} {args}: {body}");
    }
    assert_eq!(s.dumps().await, before, "a refused call changed something");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_scope_is_gone_and_the_others_are_untouched() {
    for storage in Storage::all("scope_delete") {
        let s = Server::start(&storage, &[]);
        seed(&s).await;
        refusals(&s).await;
        let before = s.dumps().await;
        let mut golden = json!({ "before": view(&before["user:alex/project:api"]) });

        let deleted = s.delete("alex", "api").await;
        let after = s.dumps().await;
        for (name, dump) in &after {
            if name != "user:alex/project:api" {
                assert_eq!(dump, &before[name], "{name} changed");
            }
        }
        golden["project"] = json!({ "deleted": deleted,
                                    "after": view(&after["user:alex/project:api"]) });
        let gone = marker("alex", "api");
        assert!(!after["user:alex/project:api"].to_string().contains(&gone));
        assert_eq!(storage.rows_with(&gone).await, Vec::<String>::new());

        let (status, again) = s
            .call(
                "tok-api-admin",
                "scope/delete",
                json!({ "scope": scope("alex", "api"), "confirm": "user:alex/project:api" }),
            )
            .await;
        assert_eq!(status, 200, "{again}");
        golden["again"] = again;

        let late = json!({ "scope": scope("alex", "api"), "path": "/topics/notes.md",
                           "idempotency_key": "notes", "text": format!("- first {gone} note\n") });
        let (status, body) = s.call(ADMIN, "memory/write", late).await;
        assert_eq!(status, 409, "a late retry wrote the note again: {body}");

        s.delete("alex", "").await;
        let personal = s.dumps().await;
        assert_eq!(view(&personal["user:alex"])["files"], json!({}));
        assert_eq!(
            personal["user:alex/project:web"]["export"],
            before["user:alex/project:web"]["export"]
        );
        assert_eq!(storage.rows_with("ZephyrALEX ").await, Vec::<String>::new());

        let (status, all) = s
            .call(
                "tok-alex-admin",
                "scope/delete",
                json!({ "scope": scope("alex", ""), "confirm": "user:alex", "all_projects": true }),
            )
            .await;
        assert_eq!(status, 200, "{all}");
        golden["all_projects"] = all;
        assert_eq!(storage.rows_with("ZephyrALEX ").await, Vec::<String>::new());
        assert_eq!(
            storage.rows_with("ZephyrALEXWEB").await,
            Vec::<String>::new()
        );
        let end = s.dumps().await;
        for (name, dump) in &end {
            if name.starts_with("user:alex2") {
                assert_eq!(dump, &before[name], "{name} changed");
            } else {
                assert_eq!(view(dump)["files"], json!({}), "{name}");
                assert_eq!(view(dump)["hits"], json!([]), "{name}");
            }
        }

        let fresh = json!({ "scope": scope("alex", "api"), "path": "/topics/notes.md",
                            "text": "- a new start\n" });
        s.ok("memory/write", fresh).await;
        let fresh = json!({ "scope": scope("alex", "api"), "source_id": "alex-api-doc-0",
                            "text": "Priya works at Zephyr again." });
        s.ok("knowledge/ingest", fresh).await;
        golden["reused"] = view(&s.dump("alex", "api").await);
        check_golden(&golden);
        drop(s);
        storage.drop_all().await;
    }
}

struct Gate {
    waiting: Semaphore,
    open: Semaphore,
    replies: Mutex<usize>,
}

async fn gated_model() -> (String, Arc<Gate>) {
    let gate = Arc::new(Gate {
        waiting: Semaphore::new(0),
        open: Semaphore::new(0),
        replies: Mutex::new(0),
    });
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(gate): State<Arc<Gate>>, Json(req): Json<Value>| async move {
                    let broken = req.to_string().contains("ZephyrBroken");
                    let content = if broken {
                        json!({ "facts": "ZephyrBroken reply" }).to_string()
                    } else {
                        gate.waiting.add_permits(1);
                        gate.open.acquire().await.unwrap().forget();
                        *gate.replies.lock().unwrap() += 1;
                        json!({ "facts": [{ "subject": "Priya", "attribute": "works_at",
                                "value": "ZephyrSlow", "kind": "state", "turns": [1],
                                "confidence": 0.9, "statement": "Priya works at ZephyrSlow." }] })
                        .to_string()
                    };
                    Json(json!({
                        "model": "small-model",
                        "choices": [{ "message": { "role": "assistant", "content": content },
                                      "finish_reason": "stop" }],
                        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
                    }))
                },
            ),
        )
        .with_state(gate.clone());
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", tcp.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
    (url, gate)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_and_failed_jobs_leave_nothing_behind() {
    for storage in Storage::all("scope_delete_jobs") {
        let (model, gate) = gated_model().await;
        let s = Server::start(
            &storage,
            &[
                ("KEEP_MODEL_ENDPOINT", &model),
                ("KEEP_MODEL_NAME", "small-model"),
                ("KEEP_AUTO_CURATE", "true"),
                ("KEEP_INGEST_JOB_BUDGET_MS", "0"),
            ],
        );
        let api = scope("alex", "api");
        let broken = json!({ "scope": api, "source_id": "broken", "text": "ZephyrBroken text." });
        s.ok("knowledge/ingest", broken).await;
        let end = Instant::now() + WAIT;
        loop {
            let status = s.ok("knowledge/status", json!({ "scope": api })).await;
            if status["enrichment"]["state"] == "failed" {
                break;
            }
            assert!(Instant::now() < end, "{status}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let slow = json!({ "scope": api, "source_id": "slow",
                           "text": "Priya works at ZephyrSlow." });
        s.ok("knowledge/ingest", slow).await;
        gate.waiting.acquire().await.unwrap().forget();

        let deleted = s.delete("alex", "api").await;
        assert_eq!(deleted["knowledge"]["sources"], 2, "{deleted}");
        gate.open.add_permits(100);

        let web = scope("alex", "web");
        let next = json!({ "scope": web, "source_id": "next", "text": "Priya works at Zephyr." });
        s.ok("knowledge/ingest", next).await;
        loop {
            let status = s.ok("knowledge/status", json!({ "scope": web })).await;
            if status["enrichment"]["state"] == "complete" && *gate.replies.lock().unwrap() >= 2 {
                break;
            }
            assert!(Instant::now() < end + WAIT, "{status}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let dump = view(&s.dump("alex", "api").await);
        assert_eq!(dump["files"], json!({}), "{dump}");
        assert_eq!(dump["hits"], json!([]), "{dump}");
        assert_eq!(dump["sources"], 0, "{dump}");
        assert_eq!(
            storage.rows_with("ZephyrBroken").await,
            Vec::<String>::new()
        );
        let left = storage.rows_with("\"slow\"").await;
        assert_eq!(left, Vec::<String>::new());
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn curation_racing_a_delete_never_restores_a_deleted_fact() {
    for storage in Storage::all("scope_delete_race") {
        let s = Arc::new(Server::start(&storage, &[("KEEP_AUTO_CURATE", "true")]));
        let (rounds, facts, step) = match storage.postgres {
            Some(_) => (6, 8, 60),
            None => (40, 60, 3),
        };
        for round in 0..rounds {
            let writers: Vec<_> = (0..4)
                .map(|n| {
                    let s = s.clone();
                    tokio::spawn(async move {
                        let text: String = (0..facts)
                            .map(|i| format!("Priya{n}x{i} works at Zephyr{round}x{n}x{i}. "))
                            .collect();
                        let args = json!({ "scope": scope("alex", "api"),
                                           "source_id": format!("r{round}n{n}"), "text": text });
                        s.call(ADMIN, "knowledge/ingest", args).await
                    })
                })
                .collect();
            tokio::time::sleep(Duration::from_millis(round * step)).await;
            s.delete("alex", "api").await;
            for w in writers {
                let (status, body) = w.await.unwrap();
                assert!(status < 500, "{body}");
            }
            let dump = s.dump("alex", "api").await;
            let files = view(&dump)["files"].clone();
            let learned = files["/you/learned.md"].as_str().unwrap_or_default();
            let cited: BTreeSet<&str> = learned
                .lines()
                .filter_map(|l| l.split("(source: ").nth(1))
                .map(|l| l.trim_end_matches(')'))
                .collect();
            if cited.is_empty() {
                continue;
            }
            let args = json!({ "scope": scope("alex", "api"), "source_ids": cited });
            let checked = s.ok("knowledge/forget_sources", args).await;
            assert_eq!(checked["missing"], json!([]), "round {round}: {learned}");
        }
        drop(s);
        storage.drop_all().await;
    }
}
