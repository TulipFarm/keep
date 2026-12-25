mod common;

use std::time::Instant;

use common::live::{ADMIN, Server, Storage, WAIT};
use serde_json::{Value, json};

const QUEUED: &[(&str, &str)] = &[
    ("KEEP_INGEST_JOB_BUDGET_MS", "0"),
    ("KEEP_JOB_PAUSE_MS", "200"),
];

fn scope(project: &str) -> Value {
    json!({ "user": "priya", "project": project })
}

fn doc(project: &str, n: usize, priority: Option<&str>) -> Value {
    let mut args = json!({ "scope": scope(project), "source_id": format!("{project}-{n}"),
                           "text": format!("Priya {n} works at Zephyr {n} in Lisbon.") });
    if let Some(p) = priority {
        args["priority"] = json!(p);
    }
    args
}

async fn ingest(s: &Server, project: &str, docs: usize, priority: Option<&str>) {
    for n in 0..docs {
        let body = s.ok("knowledge/ingest", doc(project, n, priority)).await;
        assert_eq!(body["enrichment"]["state"], "pending", "{body}");
    }
}

async fn waiting(s: &Server, project: &str) -> i64 {
    let args = json!({ "scope": scope(project) });
    let body = s.ok("knowledge/status", args).await;
    let jobs = &body["enrichment"]["jobs"];
    assert_eq!(jobs["failed"], 0, "{body}");
    ["pending", "running", "retryScheduled"]
        .iter()
        .map(|state| jobs[*state].as_i64().unwrap())
        .sum()
}

async fn finish(s: &Server, project: &str) {
    let end = Instant::now() + WAIT;
    while waiting(s, project).await > 0 {
        assert!(Instant::now() < end, "{project} still has work waiting");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn new_work_overtakes_a_bulk_import_even_after_a_restart() {
    for storage in Storage::all("priority").await {
        let s = Server::start(&storage, "", QUEUED);
        ingest(&s, "archive", 200, Some("bulk")).await;
        ingest(&s, "roadmap", 4, None).await;
        finish(&s, "roadmap").await;
        let left = waiting(&s, "archive").await;
        assert!(left > 0, "the import finished before newer work");

        if storage.survives_a_restart() {
            drop(s);
            let s = Server::start(&storage, "", QUEUED);
            ingest(&s, "budget", 4, Some("interactive")).await;
            finish(&s, "budget").await;
            let left = waiting(&s, "archive").await;
            assert!(left > 0, "a restart lost the import's priority");
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bulk_import_finishes_while_other_work_keeps_waiting() {
    for storage in Storage::all("share").await {
        let s = Server::start(&storage, "", QUEUED);
        ingest(&s, "notes", 250, None).await;
        ingest(&s, "archive", 12, Some("bulk")).await;
        finish(&s, "archive").await;
        let left = waiting(&s, "notes").await;
        assert!(left > 0, "the import only ran once nothing else was left");
        drop(s);
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bulk_ingest_answers_before_it_is_indexed() {
    for storage in Storage::all("answers").await {
        let s = Server::start(&storage, "", &[("KEEP_JOB_PAUSE_MS", "2000")]);
        let body = s.ok("knowledge/ingest", doc("notes", 1, None)).await;
        assert_eq!(body["enrichment"]["state"], "complete", "{body}");

        ingest(&s, "archive", 40, Some("bulk")).await;
        let query = json!({ "scope": scope("archive"), "query": "Priya 39 Zephyr 39" });
        let found = s.ok("knowledge/search", query).await;
        assert!(
            found.to_string().contains("archive-39"),
            "stored text is searchable: {found}"
        );

        let before = waiting(&s, "archive").await;
        let body = s.ok("knowledge/ingest", doc("archive", 39, None)).await;
        assert_eq!(body["report"]["episodes_unchanged"], 1, "{body}");
        assert!(body["jobs"]["succeeded"].as_i64().unwrap() > 0, "{body}");
        assert!(waiting(&s, "archive").await < before);

        let (status, body) = s
            .call(ADMIN, "knowledge/ingest", doc("notes", 2, Some("urgent")))
            .await;
        assert_eq!((status, &body["error"]["code"]), (400, &json!("invalid")));
        drop(s);
        storage.drop_all().await;
    }
}
