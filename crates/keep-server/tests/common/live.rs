use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use keep_sqlite::rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde_json::Value;

pub const ADMIN: &str = "tok-admin";
pub const WAIT: Duration = Duration::from_secs(30);

pub struct Storage {
    pub envs: Vec<(String, String)>,
    pub sqlite: Option<(tempfile::TempDir, PathBuf)>,
    pub postgres: Option<(String, String)>,
    pub qdrant: Option<(String, String)>,
}

impl Storage {
    pub async fn all(test: &str) -> Vec<Self> {
        let in_memory = Self {
            envs: vec![("KEEP_STORAGE".into(), "in-memory".into())],
            sqlite: None,
            postgres: None,
            qdrant: None,
        };
        let mut out = vec![in_memory, Self::sqlite()];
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
                sqlite: None,
                postgres: Some((pg.clone(), name.clone())),
                qdrant: qdrant.map(|q| (q, name)),
            });
        }
        if let Some((client, _)) = out[2].client().await {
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

    pub fn sqlite() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keep.db");
        Self {
            envs: vec![
                ("KEEP_STORAGE".into(), "sqlite".into()),
                ("KEEP_SQLITE_PATH".into(), file.to_str().unwrap().into()),
            ],
            sqlite: Some((dir, file)),
            postgres: None,
            qdrant: None,
        }
    }

    pub fn survives_a_restart(&self) -> bool {
        self.sqlite.is_some() || self.postgres.is_some()
    }

    pub fn servers_can_share_it(&self) -> bool {
        self.postgres.is_some()
    }

    pub fn sqlite_file(&self) -> &Path {
        &self.sqlite.as_ref().unwrap().1
    }

    pub fn read_sqlite(&self) -> Connection {
        Connection::open_with_flags(self.sqlite_file(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    pub async fn number(&self, sql: &str) -> i64 {
        if self.sqlite.is_some() {
            return self.read_sqlite().query_row(sql, [], |r| r.get(0)).unwrap();
        }
        let (client, schema) = self.client().await.unwrap();
        let sql = sql.replace("knowledge_", &format!("{schema}.knowledge_"));
        client.query_one(&sql, &[]).await.unwrap().get(0)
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
        if self.sqlite.is_some() {
            return self.sqlite_rows_with(word);
        }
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

    fn sqlite_rows_with(&self, word: &str) -> Vec<String> {
        let db = self.read_sqlite();
        let mut tables = db
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                 AND name NOT LIKE 'knowledge\\_words%' ESCAPE '\\'",
            )
            .unwrap();
        let tables: Vec<String> = tables
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut out = Vec::new();
        for table in tables {
            let mut select = db.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let names: Vec<String> = select.column_names().map(|n| n.into()).collect();
            let mut rows = select.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let row: serde_json::Map<String, Value> = names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let value = match row.get_ref(i).unwrap() {
                            ValueRef::Integer(n) => n.into(),
                            ValueRef::Real(n) => n.into(),
                            ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
                            ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                        };
                        (name.clone(), value)
                    })
                    .collect();
                let row = Value::Object(row).to_string();
                if row.contains(word) {
                    out.push(format!("{table}: {row}"));
                }
            }
        }
        for file in self.sqlite_files_with(word) {
            out.push(format!("bytes of {file}"));
        }
        out
    }

    pub fn sqlite_files_with(&self, word: &str) -> Vec<String> {
        let word = word.to_ascii_lowercase();
        std::fs::read_dir(self.sqlite_file().parent().unwrap())
            .unwrap()
            .map(|f| f.unwrap().path())
            .filter(|path| {
                let bytes = std::fs::read(path).unwrap().to_ascii_lowercase();
                bytes.windows(word.len()).any(|w| w == word.as_bytes())
            })
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect()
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
        Self::try_start(storage, tokens_toml, envs).unwrap_or_else(|why| panic!("{why}"))
    }

    pub fn try_start(
        storage: &Storage,
        tokens_toml: &str,
        envs: &[(&str, &str)],
    ) -> Result<Self, String> {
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
        match listening(&lines) {
            Ok(url) => Ok(Self {
                child,
                url,
                http: reqwest::Client::new(),
                _dir: dir,
            }),
            Err(why) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(why)
            }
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

fn listening(lines: &Receiver<String>) -> Result<String, String> {
    let end = Instant::now() + WAIT;
    let mut seen = Vec::new();
    while let Ok(line) = lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
        if line.contains("listening on")
            && let Some(at) = line.find("http://")
        {
            return Ok(line[at..].split_whitespace().next().unwrap().to_owned());
        }
        seen.push(line);
    }
    Err(format!("keep did not start:\n{}", seen.join("\n")))
}
