mod common;

use std::path::Path;

use common::live::{ADMIN, Server, Storage};
use serde_json::{Value, json};

const SEARCH_LIMIT: usize = 20_000;
const READ_LIMIT: usize = 1_000;
const LONGEST_ID: usize = 128;

fn unknown_ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{i:0>LONGEST_ID$}")).collect()
}

fn ids_with(n: usize, known: &[&str]) -> Vec<String> {
    let mut ids = unknown_ids(n - known.len());
    ids.extend(known.iter().map(|id| (*id).to_owned()));
    ids
}

fn scope(user: &str) -> Value {
    json!({ "user": user })
}

async fn seed(s: &Server) {
    for (user, source, text) in [
        ("alex", "listed", "Priya works at Zephyr in Lisbon."),
        ("alex", "unlisted", "Priya works at Zephyr in Oslo."),
        ("alex2", "neighbour", "Priya works at Zephyr in Quito."),
    ] {
        let args = json!({ "scope": scope(user), "source_id": source, "title": source,
                           "collection": "docs", "text": text });
        s.ok("knowledge/ingest", args).await;
    }
}

fn found(body: &Value) -> Value {
    let mut out: Vec<String> = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| format!("{}: {}", h["source_id"], h["text"]).replace('"', ""))
        .collect();
    out.sort();
    json!({ "degraded": body["degraded"], "hits": out })
}

fn refused((status, body): (u16, Value)) -> Value {
    json!({ "status": status, "code": body["error"]["code"], "message": body["error"]["message"] })
}

async fn search(s: &Server, source_ids: &[String]) -> (u16, Value) {
    let args = json!({ "scope": scope("alex"), "query": "Where does Priya work?",
                       "source_ids": source_ids });
    s.call(ADMIN, "knowledge/search", args).await
}

async fn searched(s: &Server, known: &[&str]) -> Value {
    let (status, body) = search(s, &ids_with(SEARCH_LIMIT, known)).await;
    assert_eq!(status, 200, "{body}");
    found(&body)
}

async fn transcript(s: &Server) -> Value {
    let hit = s
        .ok(
            "knowledge/search",
            json!({ "scope": scope("alex"), "query": "Where does Priya work?",
                    "source_ids": ["listed"] }),
        )
        .await["hits"][0]
        .clone();
    let long = ids_with(READ_LIMIT + 1, &["listed"]);
    let mut reads = serde_json::Map::new();
    for (route, extra) in [
        ("knowledge/fetch", json!({ "id": hit["item"]["id"] })),
        (
            "knowledge/cite",
            json!({ "id": hit["citation"]["reference"] }),
        ),
        ("knowledge/traverse", json!({ "start": "Priya" })),
        ("knowledge/index", json!({})),
        ("knowledge/summarize", json!({ "source_id": "listed" })),
    ] {
        let mut args = extra;
        args["scope"] = scope("alex");
        args["source_ids"] = json!(long);
        reads.insert(route.into(), refused(s.call(ADMIN, route, args).await));
    }
    let collections = json!({ "scope": scope("alex"), "query": "Priya", "collections": long });
    let filler = "x".repeat(1 << 20);
    json!({
        "search": {
            "one of the listed ids holds a match": searched(s, &["listed"]).await,
            "both ids listed": searched(s, &["listed", "unlisted"]).await,
            "another scope's id listed": searched(s, &["neighbour"]).await,
            "one id over the limit": refused(search(s, &unknown_ids(SEARCH_LIMIT + 1)).await),
            "too many collections":
                refused(s.call(ADMIN, "knowledge/search", collections).await),
            "body over the search limit":
                refused(s.call(ADMIN, "knowledge/search",
                    json!({ "query": filler.repeat(4) })).await),
        },
        "other reads over their limit": reads,
        "body over the general limit":
            refused(s.call(ADMIN, "knowledge/index", json!({ "query": filler })).await),
    })
}

fn check_golden(now: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/source_lists.json");
    let now = serde_json::to_string_pretty(now).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &now).unwrap();
    }
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(now, before, "run again with UPDATE_GOLDEN=1 to accept");
}

#[tokio::test]
async fn a_search_takes_a_large_source_list_and_never_returns_a_source_outside_it() {
    for storage in Storage::all("lists").await {
        {
            let s = Server::start(&storage, "", &[]);
            seed(&s).await;
            check_golden(&transcript(&s).await);
        }
        storage.drop_all().await;
    }
}
