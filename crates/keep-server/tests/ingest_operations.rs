mod common;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::routing::post;
use axum::{Json, Router};
use common::live::{ADMIN, Server, Storage, WAIT};
use keep_server::auth::hash_hex;
use serde_json::{Value, json};

const FAST: &[(&str, &str)] = &[("KEEP_JOB_PAUSE_MS", "0")];
const SLOW: &[(&str, &str)] = &[("KEEP_JOB_PAUSE_MS", "2000")];

fn scope(project: &str) -> Value {
    json!({ "user": "priya", "project": project })
}

fn doc(id: &str, text: &str) -> Value {
    json!({ "source_id": id, "text": text })
}

fn docs(from: usize, to: usize) -> Vec<Value> {
    (from..to)
        .map(|n| {
            doc(
                &format!("doc-{n:04}"),
                &format!("Priya {n} works at Zephyr {n} in Lisbon."),
            )
        })
        .collect()
}

fn states(body: &Value) -> BTreeMap<String, String> {
    body["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            let text = |k: &str| d[k].as_str().unwrap().to_owned();
            (text("sourceId"), text("state"))
        })
        .collect()
}

impl Server {
    async fn batch(&self, args: Value) -> Value {
        self.ok("knowledge/ingest_batch", args).await
    }

    async fn operation(&self, project: &str, id: &Value) -> Value {
        let args = json!({ "scope": scope(project), "operation_id": id, "limit": 1000 });
        self.ok("knowledge/operation", args).await
    }

    async fn finished(&self, project: &str, id: &Value) -> Value {
        let end = Instant::now() + WAIT;
        loop {
            let body = self.operation(project, id).await;
            if body["state"] == "complete" {
                return body;
            }
            assert!(Instant::now() < end, "still not complete: {body}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

async fn number(storage: &Storage, sql: &str) -> i64 {
    let (client, schema) = storage.client().await.unwrap();
    let sql = sql.replace("knowledge_", &format!("{schema}.knowledge_"));
    client.query_one(&sql, &[]).await.unwrap().get(0)
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_documents_are_reported_and_the_rest_are_indexed() {
    for storage in Storage::all("op_bad").await {
        let s = Server::start(&storage, "", FAST);
        let mut taken = doc("taken", "Zephyr has an office in Porto.");
        taken["scope"] = scope("other");
        s.ok("knowledge/ingest", taken).await;
        for (id, text) in [("same", "Lena leads the Zephyr team."), ("old", "Before.")] {
            let mut args = doc(id, text);
            args["scope"] = scope("notes");
            s.ok("knowledge/ingest", args).await;
        }

        let mut undated = doc("undated", "Priya moved to Lisbon.");
        undated["occurred_at"] = json!("last Tuesday");
        let mut odd = doc("odd", "Priya moved to Lisbon.");
        odd["kind"] = json!("spreadsheet");
        let mut heavy = doc("heavy", "Priya moved to Lisbon.");
        heavy["metadata"] = json!({ "url": "x".repeat(2000) });
        let mut talk = json!({ "source_id": "talk", "title": "Standup", "episodes": [
            { "speaker": "Priya", "text": "I work at Zephyr." },
            { "speaker": "Lena", "text": "I lead the Zephyr team." }
        ]});
        talk["collection"] = json!("meetings");
        let body = s
            .batch(json!({ "scope": scope("notes"), "documents": [
                doc("first", "Priya works at Zephyr."),
                doc("empty", "   "),
                undated,
                odd,
                heavy,
                doc("taken", "Zephyr has an office in Porto."),
                doc("same", "Lena leads the Zephyr team."),
                doc("old", "After."),
                talk,
                doc("last", "Tomas works at Zephyr."),
            ]}))
            .await;
        let sent = states(&body);
        assert_eq!(sent.len(), 10, "{body}");
        for id in ["first", "talk", "last"] {
            assert_eq!(sent[id], "stored", "{body}");
        }
        let id = &body["operationId"];
        let open = s.operation("notes", id).await;
        assert_eq!(open["state"], "open", "{open}");

        s.batch(json!({ "scope": scope("notes"), "operation_id": id, "final": true }))
            .await;
        let done = s.finished("notes", id).await;
        assert_eq!(
            done["counts"],
            json!({ "total": 10, "stored": 0, "indexed": 3, "unchanged": 1, "failed": 6 })
        );
        let reasons: BTreeMap<&str, (&str, &str)> = done["documents"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["state"] == "failed")
            .map(|d| {
                let e = &d["error"];
                assert!(!e["message"].as_str().unwrap().is_empty());
                let field = |k: &str| e[k].as_str().unwrap_or_default();
                (
                    d["sourceId"].as_str().unwrap(),
                    (field("code"), field("reason")),
                )
            })
            .collect();
        assert_eq!(
            reasons,
            BTreeMap::from([
                ("empty", ("invalid", "")),
                ("undated", ("invalid", "")),
                ("odd", ("invalid", "")),
                ("heavy", ("invalid", "INVALID")),
                ("taken", ("conflict", "SOURCE_IN_OTHER_SCOPE")),
                ("old", ("conflict", "CONFLICT")),
            ])
        );

        let mut seen = Vec::new();
        let mut after = Value::Null;
        loop {
            let args = json!({ "scope": scope("notes"), "operation_id": id,
                               "after": after, "limit": 4 });
            let page = s.ok("knowledge/operation", args).await;
            assert_eq!(page["counts"], done["counts"]);
            seen.extend(page["documents"].as_array().unwrap().clone());
            after = page["nextAfter"].clone();
            if after.is_null() {
                break;
            }
        }
        assert_eq!(&json!(seen), &done["documents"], "pages lost or repeated");
        let args = json!({ "scope": scope("notes"), "operation_id": id, "state": "failed" });
        let failed = s.ok("knowledge/operation", args).await;
        assert_eq!(states(&failed).len(), 6, "{failed}");

        let find = json!({ "scope": scope("notes"), "query": "Tomas Zephyr" });
        let found = s.ok("knowledge/search", find).await;
        assert!(found.to_string().contains("\"last\""), "{found}");
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_server_loses_and_repeats_nothing() {
    for storage in Storage::all("op_kill").await {
        if storage.postgres.is_none() {
            continue;
        }
        let first = json!({ "scope": scope("notes"), "idempotency_key": "import-1",
                            "documents": docs(0, 50) });
        let s = Server::start(&storage, "", SLOW);
        let id = s.batch(first.clone()).await["operationId"].clone();
        let calls: Vec<Value> = (1..8)
            .map(|n| {
                json!({ "scope": scope("notes"), "operation_id": id,
                        "documents": docs(n * 50, n * 50 + 50) })
            })
            .collect();
        let (http, url, sent) = (s.http.clone(), s.url.clone(), calls.clone());
        let import = tokio::spawn(async move {
            let mut answered = 0;
            for args in &sent {
                let call = http
                    .post(format!("{url}/v1/knowledge/ingest_batch"))
                    .bearer_auth(ADMIN)
                    .json(args)
                    .send();
                match call.await {
                    Ok(r) if r.status().is_success() => answered += 1,
                    _ => break,
                }
            }
            answered
        });
        while s.operation("notes", &id).await["counts"]["total"]
            .as_i64()
            .unwrap()
            < 120
        {}
        drop(s);
        let answered = import.await.unwrap();
        assert!(answered < 7, "the import finished before the kill");
        let expire = "WITH held AS (UPDATE knowledge_jobs SET next_attempt_at = now()
                      WHERE state = 'running' RETURNING 1) SELECT count(*) FROM held";
        number(&storage, expire).await;

        let s = Server::start(&storage, "", FAST);
        let kept = s.operation("notes", &id).await;
        assert!(
            kept["counts"]["total"].as_i64().unwrap() >= 50 * (answered + 1),
            "an answered call was lost: {kept}"
        );
        assert_eq!(s.batch(first).await["operationId"], id);
        for args in calls {
            let body = s.batch(args).await;
            assert!(states(&body).values().all(|v| v != "failed"), "{body}");
        }
        s.batch(json!({ "scope": scope("notes"), "operation_id": id, "final": true }))
            .await;
        let done = s.finished("notes", &id).await;
        assert_eq!(
            done["counts"],
            json!({ "total": 400, "stored": 0, "indexed": 400, "unchanged": 0, "failed": 0 })
        );
        let want: Vec<Value> = docs(0, 400)
            .iter()
            .map(|d| d["source_id"].clone())
            .collect();
        let mut got: Vec<Value> = done["documents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["sourceId"].clone())
            .collect();
        got.sort_by_key(|v| v.to_string());
        assert_eq!(got, want);
        for table in ["knowledge_sources", "knowledge_episodes"] {
            let rows = number(&storage, &format!("SELECT count(*) FROM {table}")).await;
            assert_eq!(rows, 400, "{table}");
        }
        let jobs = "SELECT count(*) FROM knowledge_jobs WHERE kind = 'extract'";
        assert_eq!(number(&storage, jobs).await, 400, "a document ran twice");
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_call_stores_nothing_twice() {
    for storage in Storage::all("op_again").await {
        let s = Server::start(&storage, "", SLOW);
        let call = json!({ "scope": scope("notes"), "idempotency_key": "import-1",
                           "documents": docs(0, 30), "final": true });
        let open = json!({ "scope": scope("notes"), "idempotency_key": "import-1",
                           "documents": docs(0, 30) });
        let (a, b) = tokio::join!(s.batch(open.clone()), s.batch(open.clone()));
        assert_eq!(a["operationId"], b["operationId"]);
        let id = a["operationId"].clone();
        for body in [&a, &b, &s.batch(open).await, &s.batch(call.clone()).await] {
            assert_eq!(body["operationId"], id);
            assert!(states(body).values().all(|v| v == "stored"), "{body}");
        }
        let status = s
            .ok("knowledge/status", json!({ "scope": scope("notes") }))
            .await;
        let jobs = &status["enrichment"]["jobs"];
        let total: i64 = ["pending", "running", "succeeded", "retryScheduled"]
            .iter()
            .map(|k| jobs[*k].as_i64().unwrap())
            .sum();
        assert!(total >= 60, "{status}");
        if storage.postgres.is_some() {
            let jobs = "SELECT count(*) FROM knowledge_jobs WHERE kind = 'extract'";
            assert_eq!(number(&storage, jobs).await, 30);
        }

        let closed = s.batch(call.clone()).await;
        assert_eq!(states(&closed).len(), 30, "a repeat of the last call works");
        let mut changed = call.clone();
        changed["documents"][3]["text"] = json!("Priya left Zephyr.");
        let late = json!({ "scope": scope("notes"), "operation_id": id,
                           "documents": docs(30, 31) });
        for args in [changed, late] {
            let (status, body) = s.call(ADMIN, "knowledge/ingest_batch", args).await;
            let reason = &body["error"]["reason"];
            assert_eq!(
                (status, reason),
                (409, &json!("OPERATION_CLOSED")),
                "{body}"
            );
        }
        assert_eq!(s.operation("notes", &id).await["counts"]["total"], 30);

        let twice = json!({ "scope": scope("notes"), "documents": [
            doc("twin", "One."), doc("twin", "Two.")
        ]});
        let too_many = json!({ "scope": scope("notes"), "documents": docs(0, 1001) });
        let nameless = json!({ "scope": scope("notes"), "documents": [doc(" ", "One.")] });
        let nothing = json!({ "scope": scope("notes"), "documents": [] });
        let both = json!({ "scope": scope("notes"), "documents": docs(40, 41),
                           "operation_id": id, "idempotency_key": "import-1" });
        for args in [twice, too_many, nameless, nothing, both] {
            let (status, body) = s.call(ADMIN, "knowledge/ingest_batch", args).await;
            assert_eq!(status, 400, "{body}");
        }
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_operation_belongs_to_one_scope() {
    let tokens = [
        ("tok-notes", "\"notes\"", "\"read\", \"write\""),
        ("tok-reader", "\"notes\"", "\"read\""),
    ]
    .map(|(name, projects, permissions)| {
        format!(
            "[[token]]\nname = \"{name}\"\nsha256 = \"{}\"\nusers = [\"priya\"]\n\
             projects = [{projects}]\npersonal = false\npermissions = [{permissions}]\n",
            hash_hex(name)
        )
    })
    .join("\n");
    for storage in Storage::all("op_scope").await {
        let s = Server::start(&storage, &tokens, FAST);
        let body = s
            .batch(
                json!({ "scope": scope("notes"), "idempotency_key": "import-1",
                           "documents": docs(0, 3) }),
            )
            .await;
        let id = &body["operationId"];
        for other in [
            scope("web"),
            json!({ "user": "priya", "project": "" }),
            json!({ "user": "tomas", "project": "notes" }),
        ] {
            let read = json!({ "scope": other, "operation_id": id });
            let (status, body) = s.call(ADMIN, "knowledge/operation", read).await;
            assert_eq!(status, 404, "{body}");
            let add = json!({ "scope": other, "operation_id": id, "documents": docs(5, 6) });
            let (status, body) = s.call(ADMIN, "knowledge/ingest_batch", add).await;
            assert_eq!(status, 404, "{body}");
            let find = json!({ "scope": other, "query": "Priya 5 Zephyr 5" });
            let found = s.ok("knowledge/search", find).await;
            assert_eq!(found["hits"], json!([]), "a refused document was stored");
            let mine = json!({ "scope": other, "idempotency_key": "import-1",
                               "documents": [doc("mine", "Mine.")] });
            let body = s.batch(mine).await;
            assert_ne!(&body["operationId"], id, "scopes share a key");
        }
        let at = |project: &str| json!({ "scope": scope(project), "operation_id": id });
        let mut add = at("notes");
        add["documents"] = json!(docs(5, 6));
        for (token, route, args, want) in [
            ("tok-notes", "knowledge/operation", at("notes"), 200),
            ("tok-reader", "knowledge/operation", at("notes"), 200),
            ("tok-notes", "knowledge/operation", at("web"), 403),
            ("tok-reader", "knowledge/ingest_batch", add.clone(), 403),
            ("tok-notes", "knowledge/ingest_batch", add, 200),
        ] {
            let (status, body) = s.call(token, route, args).await;
            assert_eq!(status, want, "{token} {route}: {body}");
        }
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn erased_documents_leave_the_operation() {
    for storage in Storage::all("op_erase").await {
        let s = Server::start(&storage, "", FAST);
        let id = s
            .batch(json!({ "scope": scope("notes"), "documents": [
                doc("Quillon-1", "Priya works at Quillon."),
                doc("Quillon-2", "Lena works at Quillon."),
                doc("Quillon-3", "  "),
                doc("Quillon-4", "  "),
                doc("kept", "Tomas works at Zephyr."),
            ]}))
            .await["operationId"]
            .clone();
        let web = s
            .batch(json!({ "scope": scope("web"), "documents": [doc("web", "Zephyr web.")] }))
            .await["operationId"]
            .clone();

        let one = json!({ "scope": scope("notes"), "source_id": "Quillon-1" });
        s.ok("knowledge/forget_source", one).await;
        let never = json!({ "scope": scope("notes"), "source_id": "Quillon-4" });
        assert_eq!(s.call(ADMIN, "knowledge/forget_source", never).await.0, 404);
        let rest = json!({ "scope": scope("notes"), "source_ids": ["Quillon-2", "Quillon-3"] });
        let body = s.ok("knowledge/forget_sources", rest).await;
        assert_eq!(body["missing"], json!(["Quillon-3"]), "{body}");
        let left = s.operation("notes", &id).await;
        assert_eq!(states(&left).into_keys().collect::<Vec<_>>(), ["kept"]);
        let rows = storage.rows_with("Quillon").await;
        let held: Vec<_> = rows
            .iter()
            .filter(|r| r.starts_with("knowledge_operation"))
            .collect();
        assert!(held.is_empty(), "{held:?}");

        let mut newer = doc("kept", "Tomas left Zephyr.");
        newer["scope"] = scope("notes");
        newer["replace"] = json!(true);
        s.ok("knowledge/ingest", newer).await;
        assert_eq!(s.operation("notes", &id).await["counts"]["total"], 1);

        let args = json!({ "scope": scope("notes"), "confirm": "user:priya/project:notes" });
        s.ok("scope/delete", args).await;
        let gone = json!({ "scope": scope("notes"), "operation_id": id });
        assert_eq!(s.call(ADMIN, "knowledge/operation", gone).await.0, 404);
        let mut late = json!({ "scope": scope("notes"), "operation_id": id });
        late["documents"] = json!([doc("late", "Late.")]);
        assert_eq!(s.call(ADMIN, "knowledge/ingest_batch", late).await.0, 404);
        assert_eq!(s.operation("web", &web).await["counts"]["total"], 1);

        let args = json!({ "scope": scope(""), "confirm": "user:priya", "all_projects": true });
        s.ok("scope/delete", args).await;
        let gone = json!({ "scope": scope("web"), "operation_id": web });
        assert_eq!(s.call(ADMIN, "knowledge/operation", gone).await.0, 404);
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn text_the_database_refuses_does_not_stop_the_import() {
    for storage in Storage::all("op_nul").await {
        if storage.postgres.is_none() {
            continue;
        }
        let s = Server::start(&storage, "", FAST);
        let mut labelled = doc("labelled", "Priya works at Zephyr.");
        labelled["metadata"] = json!({ "url": "a\u{0}b" });
        let body = s
            .batch(
                json!({ "scope": scope("notes"), "final": true, "documents": [
                    doc("nul", "Priya\u{0} works at Zephyr."),
                    labelled,
                    doc("after", "Lena works at Zephyr."),
                ]}),
            )
            .await;
        let sent = states(&body);
        assert_eq!(sent["nul"], "failed", "{body}");
        assert_eq!(sent["labelled"], "failed", "{body}");
        assert_eq!(sent["after"], "stored", "{body}");
        assert_eq!(body["documents"][0]["error"]["code"], "invalid", "{body}");
        let done = s.finished("notes", &body["operationId"]).await;
        assert_eq!(states(&done)["after"], "indexed", "{done}");
        drop(s);
        storage.drop_all().await;
    }
}

async fn broken_model() -> String {
    let reply = |Json(req): Json<Value>| async move {
        let facts = if req.to_string().contains("ZephyrBroken") {
            json!({ "facts": "not a list" })
        } else {
            json!({ "facts": [] })
        };
        Json(json!({
            "model": "small-model",
            "choices": [{ "message": { "role": "assistant", "content": facts.to_string() },
                          "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
        }))
    };
    let app = Router::new().route("/v1/chat/completions", post(reply));
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", tcp.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
    url
}

#[tokio::test(flavor = "multi_thread")]
async fn a_document_that_cannot_be_indexed_is_failed_not_complete() {
    let url = broken_model().await;
    for storage in Storage::all("op_index").await {
        let s = Server::start(
            &storage,
            "",
            &[
                ("KEEP_JOB_PAUSE_MS", "0"),
                ("KEEP_MODEL_ENDPOINT", &url),
                ("KEEP_MODEL_NAME", "small-model"),
            ],
        );
        let id = s
            .batch(
                json!({ "scope": scope("notes"), "final": true, "documents": [
                    doc("fine", "Priya works at Zephyr."),
                    doc("broken", "ZephyrBroken text."),
                ]}),
            )
            .await["operationId"]
            .clone();
        let done = s.finished("notes", &id).await;
        let by_id = states(&done);
        assert_eq!(by_id["fine"], "indexed", "{done}");
        assert_eq!(by_id["broken"], "failed", "{done}");
        let error = &done["documents"][1]["error"];
        assert_eq!(error["reason"], "INDEXING_FAILED", "{done}");
        assert!(!error.to_string().contains("not a list"), "{done}");
        let find = json!({ "scope": scope("notes"), "query": "ZephyrBroken" });
        let found = s.ok("knowledge/search", find).await;
        assert!(found.to_string().contains("ZephyrBroken"), "{found}");
        drop(s);
        storage.drop_all().await;
    }
}
