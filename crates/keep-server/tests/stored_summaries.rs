mod common;

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use common::live::{ADMIN, Server, Storage, WAIT};
use serde_json::{Value, json};
use tokio::sync::watch;

const QUIET: Duration = Duration::from_secs(2);
const SETTLE: Duration = Duration::from_secs(4);

#[derive(Clone)]
struct Model {
    calls: Arc<Mutex<Vec<String>>>,
    failures: Arc<AtomicUsize>,
    open: watch::Sender<bool>,
    url: String,
}

async fn complete(
    State(model): State<Model>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, StatusCode> {
    let asked = body["messages"][1]["content"].as_str().unwrap().to_owned();
    model.calls.lock().unwrap().push(asked.clone());
    let mut open = model.open.subscribe();
    open.wait_for(|open| *open).await.unwrap();
    let failing = model
        .failures
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
    if failing.is_ok() {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let said: Vec<&str> = asked.split_whitespace().collect();
    Ok(Json(json!({
        "model": "stub-model",
        "choices": [{
            "message": { "role": "assistant", "content": format!("In short: {}", said.join(" ")) },
            "finish_reason": "stop",
        }],
        "usage": { "prompt_tokens": 40, "completion_tokens": 20 },
    })))
}

impl Model {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let model = Self {
            calls: Arc::default(),
            failures: Arc::default(),
            open: watch::channel(true).0,
            url: format!("http://{}/v1", listener.local_addr().unwrap()),
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(complete))
            .with_state(model.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        model
    }

    fn serve(&self, storage: &Storage, extra: &[(&str, &str)]) -> Server {
        let mut envs = vec![
            ("KEEP_MODEL_ENDPOINT", self.url.as_str()),
            ("KEEP_MODEL_NAME", "stub-model"),
            ("KEEP_NO_MODEL_EXTRACTION", "true"),
            ("KEEP_SUMMARY_QUIET_SECS", "2"),
        ];
        envs.extend(extra);
        Server::start(storage, "", &envs)
    }

    fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    async fn called(&self, times: usize) {
        let end = Instant::now() + WAIT;
        while self.calls() < times {
            assert!(Instant::now() < end, "{} of {times} calls", self.calls());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

const AUTO: &[(&str, &str)] = &[("KEEP_AUTO_SUMMARIZE", "true")];

fn scope() -> Value {
    json!({ "user": "priya", "project": "notes" })
}

fn talk(id: &str, turns: &[&str]) -> Value {
    let episodes: Vec<Value> = turns
        .iter()
        .enumerate()
        .map(|(n, text)| json!({ "id": format!("{id}-{n}"), "speaker": "Priya", "text": text }))
        .collect();
    json!({ "scope": scope(), "source_id": id, "episodes": episodes, "replace": true })
}

fn turn(id: &str, n: usize, text: &str) -> Value {
    let episode = json!({ "id": format!("{id}-{n}"), "speaker": "Priya", "text": text });
    json!({ "scope": scope(), "source_id": id, "episodes": [episode] })
}

impl Server {
    async fn ingest(&self, args: Value) {
        self.ok("knowledge/ingest", args).await;
    }

    async fn summary(&self, id: &str) -> Value {
        let args = json!({ "scope": scope(), "source_id": id });
        self.ok("knowledge/summarize", args).await
    }

    async fn forget(&self, id: &str) {
        let args = json!({ "scope": scope(), "source_id": id });
        self.ok("knowledge/forget_source", args).await;
    }

    async fn reused(&self, id: &str) -> Value {
        let body = self.summary(id).await;
        assert_eq!(body["reused"], true, "{body}");
        body
    }
}

fn says(body: &Value, word: &str) -> bool {
    body["summary"].as_str().unwrap().contains(word)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_asked_for_summary_is_reused_until_the_source_changes() {
    for storage in Storage::all("sum_asked").await {
        let model = Model::start().await;
        let s = model.serve(&storage, &[]);
        s.ingest(talk(
            "trip",
            &["We fly to Lisbon.", "Bring the Marigold map."],
        ))
        .await;
        tokio::time::sleep(SETTLE).await;
        assert_eq!(
            model.calls(),
            0,
            "nothing is written unless it is asked for"
        );

        let first = s.summary("trip").await;
        assert_eq!(first["reused"], false, "{first}");
        assert_eq!(first["usage"]["inputTokens"], 40);
        assert!(says(&first, "Marigold"), "{first}");
        s.ingest(talk(
            "trip",
            &["We fly to Lisbon.", "Bring the Marigold map."],
        ))
        .await;
        let again = s.reused("trip").await;
        assert_eq!(again["summary"], first["summary"]);
        assert_eq!(again["model"], first["model"]);
        assert_eq!(again["usage"]["inputTokens"], 0);
        assert_eq!(model.calls(), 1);

        let more = [
            "We fly to Lisbon.",
            "Bring the Marigold map.",
            "Tomas joins.",
        ];
        s.ingest(talk("trip", &more)).await;
        let grown = s.summary("trip").await;
        assert_eq!(grown["reused"], false, "{grown}");
        assert!(says(&grown, "Tomas"), "{grown}");

        s.ingest(talk("trip", &["We fly to Lisbon."])).await;
        assert_eq!(storage.rows_with("Marigold").await, [""; 0]);
        let cut = s.summary("trip").await;
        assert_eq!(cut["reused"], false, "{cut}");
        assert!(!says(&cut, "Marigold"), "{cut}");
        assert_eq!(model.calls(), 3);

        if storage.postgres.is_some() {
            drop(s);
            let s = model.serve(&storage, &[]);
            s.reused("trip").await;
            drop(s);
            let s = model.serve(&storage, &[("KEEP_MODEL_NAME", "other-model")]);
            assert_eq!(s.summary("trip").await["reused"], false);
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_gets_one_summary_once_it_goes_quiet() {
    for storage in Storage::all("sum_quiet").await {
        let model = Model::start().await;
        let s = model.serve(&storage, AUTO);
        s.ingest(json!({ "scope": scope(), "source_id": "plan", "text": "Ship on Tuesday." }))
            .await;
        let turns = [
            "Hello Lena.",
            "The launch is Friday.",
            "Lena books Zephyr Hall.",
            "Tomas prints badges.",
            "Done.",
        ];
        let started = Instant::now();
        for (n, text) in turns.iter().enumerate() {
            s.ingest(turn("launch", n, text)).await;
            tokio::time::sleep(QUIET / 4).await;
        }
        assert!(started.elapsed() > QUIET);
        assert_eq!(model.calls(), 0, "the conversation was still going");
        model.called(1).await;
        tokio::time::sleep(SETTLE).await;
        assert_eq!(model.calls(), 1);
        let launch = s.reused("launch").await;
        let text = launch["summary"].as_str().unwrap();
        let places: Vec<_> = turns.iter().map(|t| text.find(t).unwrap()).collect();
        assert!(places.is_sorted(), "{text}");

        s.ingest(talk("launch", &turns)).await;
        tokio::time::sleep(SETTLE).await;
        assert_eq!(model.calls(), 1, "nothing changed");
        assert_eq!(s.summary("plan").await["reused"], false);
        assert_eq!(model.calls(), 2, "documents wait to be asked for");

        model.failures.store(1, Ordering::SeqCst);
        s.ingest(talk("retro", &["Zephyr Hall was cold."])).await;
        model.called(4).await;
        tokio::time::sleep(SETTLE).await;
        s.reused("retro").await;
        assert_eq!(
            model.calls(),
            4,
            "a failed call is repeated once it can succeed"
        );
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_forgotten_or_changed_during_the_call_leaves_no_summary() {
    for storage in Storage::all("sum_race").await {
        let model = Model::start().await;
        let s = model.serve(&storage, AUTO);

        model.open.send_replace(false);
        s.ingest(talk("secret", &["Marigold is the code."])).await;
        model.called(1).await;
        let args = json!({ "scope": scope(), "source_id": "secret" });
        let (asked, ()) = tokio::join!(s.call(ADMIN, "knowledge/summarize", args), async {
            model.called(2).await;
            s.forget("secret").await;
            model.open.send_replace(true);
        });
        assert_eq!(asked.0, 404, "{}", asked.1);
        assert!(!asked.1.to_string().contains("Marigold"), "{}", asked.1);
        tokio::time::sleep(SETTLE).await;
        assert_eq!(model.calls(), 2);
        assert_eq!(storage.rows_with("Marigold").await, [""; 0]);

        model.open.send_replace(false);
        s.ingest(talk("move", &["Priya lives in Porto."])).await;
        model.called(3).await;
        s.ingest(talk("move", &["Priya lives in Lisbon."])).await;
        model.open.send_replace(true);
        model.called(4).await;
        tokio::time::sleep(SETTLE).await;
        assert_eq!(model.calls(), 4);
        let now = s.reused("move").await;
        assert!(says(&now, "Lisbon") && !says(&now, "Porto"), "{now}");

        s.ingest(talk("diary", &["Marigold again."])).await;
        s.summary("diary").await;
        s.forget("diary").await;
        assert_eq!(storage.rows_with("Marigold").await, [""; 0]);
        s.ingest(talk("diary", &["Marigold once more."])).await;
        s.summary("diary").await;
        s.ok(
            "scope/delete",
            json!({ "scope": scope(), "confirm": "user:priya/project:notes" }),
        )
        .await;
        assert_eq!(storage.rows_with("Marigold").await, [""; 0]);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_summaries_survive_a_restart_and_servers_share_them() {
    for storage in Storage::all("sum_shared").await {
        if storage.postgres.is_none() {
            continue;
        }
        let model = Model::start().await;
        let s = model.serve(&storage, AUTO);
        for n in 0..12 {
            let said = format!("Priya {n} works at Zephyr.");
            s.ingest(talk(&format!("chat-{n}"), &[&said])).await;
        }
        drop(s);
        let before = model.calls();
        assert!(before < 12);
        let (a, _b) = (model.serve(&storage, AUTO), model.serve(&storage, AUTO));
        model.called(12).await;
        tokio::time::sleep(SETTLE).await;
        let interrupted = model.calls() - 12;
        assert!(interrupted <= 1, "{interrupted} extra calls");
        for n in 0..12 {
            a.reused(&format!("chat-{n}")).await;
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_summaries_need_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_keep"))
        .env_remove("KEEP_MODEL_ENDPOINT")
        .env("KEEP_STORAGE", "in-memory")
        .env("KEEP_EMBEDDER", "hash")
        .env("KEEP_DATA_DIR", dir.path())
        .env("KEEP_AUTO_SUMMARIZE", "true")
        .args(["mcp"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains("KEEP_MODEL_ENDPOINT"), "{said}");
}
