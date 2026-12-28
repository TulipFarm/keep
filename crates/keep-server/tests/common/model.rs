use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::live::{Server, Storage, WAIT};

#[derive(Clone)]
pub struct Model {
    pub calls: Arc<Mutex<Vec<String>>>,
    pub failures: Arc<AtomicUsize>,
    pub open: watch::Sender<bool>,
    pub url: String,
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
    pub async fn start() -> Self {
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

    pub fn serve(&self, storage: &Storage, extra: &[(&str, &str)]) -> Server {
        let mut envs = vec![
            ("KEEP_MODEL_ENDPOINT", self.url.as_str()),
            ("KEEP_MODEL_NAME", "stub-model"),
            ("KEEP_NO_MODEL_EXTRACTION", "true"),
            ("KEEP_SUMMARY_QUIET_SECS", "2"),
        ];
        envs.extend(extra);
        Server::start(storage, "", &envs)
    }

    pub fn calls(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub async fn called(&self, times: usize) {
        let end = Instant::now() + WAIT;
        while self.calls() < times {
            assert!(Instant::now() < end, "{} of {times} calls", self.calls());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
