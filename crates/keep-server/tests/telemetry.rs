use std::collections::BTreeSet;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::routing::post;
use serde_json::{Value, json};

const TOKEN: &str = "sentinel-token-value";
const PRIVATE: [&str; 8] = [
    TOKEN,
    "sentinel-user",
    "sentinel-project",
    "sentinel-path",
    "sentinel-memory-text",
    "sentinel-source",
    "sentinel-query",
    "sentinel-unknown-tool",
];
const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const WAIT: Duration = Duration::from_secs(30);

struct Server {
    child: Child,
    stderr: Arc<Mutex<Vec<String>>>,
    http: reqwest::Client,
}

impl Server {
    fn start(args: &[&str], envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_keep"));
        for (k, _) in std::env::vars() {
            if k.starts_with("KEEP_") || k.starts_with("OTEL_") {
                cmd.env_remove(k);
            }
        }
        let mut child = cmd
            .env("KEEP_EMBEDDER", "hash")
            .env("KEEP_API_TOKEN", TOKEN)
            .env(
                "KEEP_DATA_DIR",
                concat!(env!("CARGO_TARGET_TMPDIR"), "/keep-telemetry"),
            )
            .envs(envs.iter().copied())
            .args(["serve", "--bind", "127.0.0.1:0"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let pipe = child.stderr.take().unwrap();
        let sink = lines.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                sink.lock().unwrap().push(line);
            }
        });
        Self {
            child,
            stderr: lines,
            http: reqwest::Client::new(),
        }
    }

    fn log(&self) -> String {
        self.stderr.lock().unwrap().join("\n")
    }

    async fn logged(&self, needle: &str) -> String {
        let end = Instant::now() + WAIT;
        loop {
            let lines = self.stderr.lock().unwrap().clone();
            if let Some(l) = lines.iter().find(|l| l.contains(needle)) {
                return l.clone();
            }
            assert!(Instant::now() < end, "no {needle:?} in:\n{}", self.log());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn url(&self, line: &str) -> String {
        let line = self.logged(line).await;
        let at = line.find("http://").unwrap();
        line[at..].split_whitespace().next().unwrap().to_owned()
    }

    async fn api(&self) -> String {
        self.url("listening on").await
    }

    async fn call(&self, route: &str, args: Value) -> (u16, Value) {
        let res = self
            .http
            .post(format!("{}/v1/{route}", self.api().await))
            .bearer_auth(TOKEN)
            .header("traceparent", format!("00-{TRACE_ID}-00f067aa0ba902b7-01"))
            .json(&args)
            .send()
            .await
            .unwrap();
        (
            res.status().as_u16(),
            res.json().await.unwrap_or(Value::Null),
        )
    }

    async fn metrics(&self) -> String {
        let url = self.url("metrics on").await;
        let res = self.http.get(url).send().await.unwrap();
        assert_eq!(res.status(), 200);
        res.text().await.unwrap()
    }

    async fn metrics_until(&self, line: &str) -> String {
        let end = Instant::now() + WAIT;
        loop {
            let text = self.metrics().await;
            if text.lines().any(|l| l == line) {
                return text;
            }
            assert!(Instant::now() < end, "no {line:?} in:\n{text}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn terminate(&mut self) {
        let pid = self.child.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap()
                .success()
        );
        let end = Instant::now() + WAIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "keep ignored SIGTERM");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

type Received = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

async fn listen(app: Router) -> String {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
    url
}

async fn collector() -> (String, Received) {
    let got = Received::default();
    let app = Router::new()
        .fallback(
            |State(got): State<Received>, uri: Uri, body: Bytes| async move {
                got.lock()
                    .unwrap()
                    .push((uri.path().to_owned(), body.to_vec()));
                StatusCode::OK
            },
        )
        .with_state(got.clone());
    (listen(app).await, got)
}

async fn model(delay: Duration) -> String {
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            tokio::time::sleep(delay).await;
            axum::Json(json!({
                "model": "small-model",
                "choices": [{ "message": { "role": "assistant", "content": "A short summary." },
                              "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 70, "completion_tokens": 5, "total_tokens": 75 }
            }))
        }),
    );
    format!("{}/v1", listen(app).await)
}

fn contains(body: &[u8], needle: &[u8]) -> bool {
    body.windows(needle.len()).any(|w| w == needle)
}

fn sent(got: &Received, path: &str, needle: &[u8]) -> bool {
    got.lock()
        .unwrap()
        .iter()
        .any(|(p, b)| p == path && contains(b, needle))
}

fn series(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.contains("_bucket{"))
        .map(|l| l.rsplit_once(' ').unwrap().0.to_owned())
        .map(|l| l.replace(env!("CARGO_PKG_VERSION"), "VERSION"))
        .collect()
}

fn check_golden(text: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/metrics.txt");
    let types = text.lines().filter(|l| l.starts_with("# TYPE"));
    let mut now: Vec<String> = types.map(str::to_owned).collect();
    now.extend(series(text));
    let now = now.join("\n") + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &now).unwrap();
    }
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(now, before, "run again with UPDATE_GOLDEN=1 to accept");
}

fn scope() -> Value {
    json!({ "user": "sentinel-user", "project": "sentinel-project" })
}

async fn drive(s: &Server) {
    let write = json!({ "scope": scope(), "path": "/topics/sentinel-path.md",
                        "text": "- sentinel-memory-text\n" });
    assert_eq!(s.call("memory/write", write).await.0, 200);
    let bad = json!({ "scope": scope(), "path": "/topics/sentinel-path.md", "limit": "x" });
    assert_eq!(s.call("memory/read", bad).await.0, 400);
    let ingest = json!({ "scope": scope(), "source_id": "sentinel-source",
                         "text": "Mira Sato leads the sentinel-memory-text project." });
    let (status, body) = s.call("knowledge/ingest", ingest).await;
    assert_eq!(status, 200, "{body}");
    let search = json!({ "scope": scope(), "query": "sentinel-query Mira Sato" });
    assert_eq!(s.call("knowledge/search", search).await.0, 200);
    let summarize = json!({ "scope": scope(), "source_id": "sentinel-source" });
    let (status, body) = s.call("knowledge/summarize", summarize).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(s.call("sentinel-unknown-tool/run", json!({})).await.0, 404);
    let denied = s
        .http
        .post(format!("{}/v1/memory/context", s.api().await))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
}

#[tokio::test]
async fn metrics_and_traces_describe_the_work_without_naming_anyone() {
    let (otlp, got) = collector().await;
    let model = model(Duration::ZERO).await;
    let mut s = Server::start(
        &["--metrics-bind", "127.0.0.1:0"],
        &[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", &otlp),
            ("KEEP_MODEL_ENDPOINT", &model),
            ("KEEP_MODEL_NAME", "small-model"),
            ("KEEP_NO_MODEL_EXTRACTION", "true"),
        ],
    );
    drive(&s).await;
    let text = s
        .metrics_until("keep_jobs{lane=\"interactive\",state=\"pending\"} 0")
        .await;
    for line in [
        "keep_tool_call_duration_seconds_count{tool=\"memory_write\",outcome=\"ok\"} 1",
        "keep_tool_call_duration_seconds_count{tool=\"memory_read\",outcome=\"invalid\"} 1",
        "keep_tool_calls_in_flight{tool=\"knowledge_search\"} 0",
        "keep_http_responses_total{status=\"401\"} 1",
        "keep_http_responses_total{status=\"404\"} 1",
        "keep_model_call_duration_seconds_count{outcome=\"ok\"} 1",
        "keep_model_tokens_total{direction=\"input\"} 70",
        "keep_model_tokens_total{direction=\"output\"} 5",
        "keep_phase_duration_seconds_count{phase=\"knowledge.search\"} 1",
    ] {
        assert!(text.lines().any(|l| l == line), "no {line:?} in:\n{text}");
    }
    for word in PRIVATE {
        assert!(!text.contains(word), "{word} in:\n{text}");
    }
    check_golden(&text);

    s.terminate().await;
    let trace_id = hex::decode(TRACE_ID).unwrap();
    assert!(sent(&got, "/v1/traces", &trace_id), "callers' trace joined");
    for name in ["knowledge_search", "knowledge.search", "service.name"] {
        assert!(sent(&got, "/v1/traces", name.as_bytes()), "{name}");
    }
    for name in ["keep.tool.call.duration", "keep.jobs", "keep.model.tokens"] {
        assert!(sent(&got, "/v1/metrics", name.as_bytes()), "{name}");
    }
    for (path, body) in got.lock().unwrap().iter() {
        for word in PRIVATE {
            assert!(!contains(body, word.as_bytes()), "{word} sent to {path}");
        }
    }
}

#[tokio::test]
async fn a_call_the_client_gave_up_on_is_counted() {
    let model = model(Duration::from_secs(20)).await;
    let s = Server::start(
        &["--metrics-bind", "127.0.0.1:0"],
        &[
            ("KEEP_MODEL_ENDPOINT", &model),
            ("KEEP_MODEL_NAME", "small-model"),
            ("KEEP_NO_MODEL_EXTRACTION", "true"),
        ],
    );
    let ingest = json!({ "scope": scope(), "source_id": "notes", "text": "Mira Sato leads it." });
    assert_eq!(s.call("knowledge/ingest", ingest).await.0, 200);
    let gave_up = s
        .http
        .post(format!("{}/v1/knowledge/summarize", s.api().await))
        .bearer_auth(TOKEN)
        .timeout(Duration::from_millis(500))
        .json(&json!({ "scope": scope(), "source_id": "notes" }))
        .send()
        .await;
    assert!(gave_up.unwrap_err().is_timeout());
    let line = "keep_tool_call_duration_seconds_count{tool=\"knowledge_summarize\",outcome=\"cancelled\"} 1";
    let text = s.metrics_until(line).await;
    let idle = "keep_tool_calls_in_flight{tool=\"knowledge_summarize\"} 0";
    assert!(text.lines().any(|l| l == idle), "{text}");
    s.logged("tool=knowledge_summarize outcome=cancelled").await;
}

#[tokio::test]
async fn an_unreachable_collector_is_reported_once_and_slows_nothing() {
    let s = Server::start(
        &[],
        &[
            (
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                "http://sentinel-user:sentinel-token-value@127.0.0.1:9",
            ),
            ("OTEL_BSP_SCHEDULE_DELAY", "50"),
            ("OTEL_METRIC_EXPORT_INTERVAL", "50"),
        ],
    );
    let started = Instant::now();
    for _ in 0..20 {
        let args = json!({ "scope": scope() });
        assert_eq!(s.call("memory/context", args).await.0, 200);
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    s.logged("telemetry export failing").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let log = s.log();
    assert_eq!(log.matches("telemetry export failing").count(), 1, "{log}");
    assert!(!log.contains("sentinel"), "{log}");
}

#[tokio::test]
async fn telemetry_is_off_unless_asked_for() {
    let s = Server::start(&[], &[]);
    let main = format!("{}/metrics", s.api().await);
    assert_eq!(s.http.get(main).send().await.unwrap().status(), 404);
    let log = s.log();
    assert!(!log.contains("metrics on"), "{log}");
    assert!(!log.contains("telemetry"), "{log}");
}

#[tokio::test]
async fn an_unsupported_protocol_stops_startup() {
    let mut s = Server::start(
        &[],
        &[
            ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:9"),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ],
    );
    s.logged("OTEL_EXPORTER_OTLP_PROTOCOL").await;
    assert!(!s.child.wait().unwrap().success());
}
