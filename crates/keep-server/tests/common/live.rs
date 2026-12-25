use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::Value;

pub const ADMIN: &str = "tok-admin";
pub const WAIT: Duration = Duration::from_secs(30);

pub struct Storage {
    pub envs: Vec<(String, String)>,
    pub postgres: Option<(String, String)>,
    pub qdrant: Option<(String, String)>,
}

impl Storage {
    pub async fn all(test: &str) -> Vec<Self> {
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
        if let Some((client, _)) = out[1].client().await {
            let made = client
                .batch_execute("CREATE EXTENSION IF NOT EXISTS vector SCHEMA public")
                .await;
            if let Err(e) = made {
                let raced = e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION);
                assert!(raced, "{e}");
            }
        }
        out
    }

    pub async fn client(&self) -> Option<(tokio_postgres::Client, String)> {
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

    pub async fn rows_with(&self, word: &str) -> Vec<String> {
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

    pub async fn drop_all(&self) {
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

pub struct Server {
    pub child: Child,
    pub url: String,
    pub http: reqwest::Client,
    _dir: tempfile::TempDir,
}

impl Server {
    pub fn start(storage: &Storage, tokens_toml: &str, envs: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens.toml");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keep"));
        for (k, _) in std::env::vars() {
            if k.starts_with("KEEP_") {
                cmd.env_remove(k);
            }
        }
        if !tokens_toml.is_empty() {
            std::fs::write(&tokens, tokens_toml).unwrap();
            cmd.env("KEEP_TOKENS_FILE", &tokens);
        }
        let mut child = cmd
            .env("KEEP_EMBEDDER", "hash")
            .env("KEEP_API_TOKEN", ADMIN)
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

    pub async fn call(&self, token: &str, route: &str, args: Value) -> (u16, Value) {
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

    pub async fn ok(&self, route: &str, args: Value) -> Value {
        let (status, body) = self.call(ADMIN, route, args.clone()).await;
        assert_eq!(status, 200, "{route} {args}: {body}");
        body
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
