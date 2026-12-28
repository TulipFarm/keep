mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use common::live::{ADMIN, Server, Storage};
use keep_server::auth::hash_hex;
use serde_json::{Value, json};

const FILE: &str = "/areas/lessons.md";
const HANDMADE: &str = "# Notes\n\nKept by hand.\n\n## Lessons\n- Ask before a refund\n\n## Ideas\n* A shorter form\n* A weekly digest";
const HANDMADE_VERSION: &str =
    "sha256:d5bb3edaa87b0814d48cee5949fb9687f8fd562de1ccac9eaff81fae86dd546d";

fn reader() -> String {
    format!(
        "[[token]]\nname = \"reader\"\nsha256 = \"{}\"\nusers = [\"alex\"]\n\
         projects = [\"shop\"]\npermissions = [\"read\"]\n",
        hash_hex("tok-reader")
    )
}

fn scope() -> Value {
    json!({ "user": "alex", "project": "shop" })
}

fn at(path: &str, extra: Value) -> Value {
    let mut args = json!({ "scope": scope(), "path": path });
    for (key, value) in extra.as_object().unwrap() {
        args[key] = value.clone();
    }
    args
}

fn soon(seconds: i64) -> String {
    (Utc::now() + chrono::Duration::seconds(seconds)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn texts(list: &Value) -> Vec<&str> {
    list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["text"].as_str().unwrap())
        .collect()
}

fn entry<'a>(list: &'a Value, text: &str) -> &'a Value {
    list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["text"] == text)
        .unwrap_or_else(|| panic!("no entry {text:?} in {list}"))
}

impl Server {
    async fn add(&self, path: &str, extra: Value) -> Value {
        self.ok("memory/entry_add", at(path, extra)).await
    }

    async fn list(&self, path: &str, extra: Value) -> Value {
        self.ok("memory/entry_list", at(path, extra)).await
    }

    async fn text(&self, path: &str) -> String {
        let file = self.ok("memory/read", at(path, json!({}))).await;
        file["text"].as_str().unwrap().to_owned()
    }

    async fn head(&self, path: &str) -> Value {
        self.ok("memory/read", at(path, json!({}))).await["revisionId"].clone()
    }

    async fn write(&self, path: &str, text: &str) -> Value {
        self.ok("memory/write", at(path, json!({ "text": text })))
            .await
    }

    async fn fails(&self, route: &str, args: Value, status: u16) -> Value {
        let (got, body) = self.call(ADMIN, route, args.clone()).await;
        assert_eq!(got, status, "{route} {args}: {body}");
        body
    }

    async fn context(&self) -> String {
        let args = json!({ "scope": scope(), "include_knowledge": false });
        let body = self.ok("memory/context", args).await;
        body["text"].as_str().unwrap().to_owned()
    }
}

struct Names(BTreeMap<String, String>);

impl Names {
    fn clean(&mut self, v: &Value) -> Value {
        match v {
            Value::Object(o) => o
                .iter()
                .filter(|(k, _)| !k.ends_with("At") && *k != "treeRevision")
                .map(|(k, v)| (k.clone(), self.clean(v)))
                .collect(),
            Value::Array(a) => a.iter().map(|v| self.clean(v)).collect(),
            Value::String(s) => {
                let made = ["rev_", "ent_", "mem_", "sha256:"]
                    .into_iter()
                    .find(|p| s.starts_with(p));
                let Some(prefix) = made else {
                    return v.clone();
                };
                let n = self.0.keys().filter(|k| k.starts_with(prefix)).count() + 1;
                let name = format!("{}{n}", prefix.replace([':', '_'], "-"));
                json!(self.0.entry(s.clone()).or_insert(name))
            }
            _ => v.clone(),
        }
    }
}

fn check_golden(now: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/typed_memories.json");
    let now = serde_json::to_string_pretty(now).unwrap() + "\n";
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &now).unwrap();
    }
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(now, before, "run again with UPDATE_GOLDEN=1 to accept");
}

#[tokio::test(flavor = "multi_thread")]
async fn replaying_a_lessons_file_keeps_its_markdown_fields_and_history() {
    for storage in Storage::all("typed_replay").await {
        {
            let s = Server::start(&storage, "", &[]);
            let mut names = Names(BTreeMap::new());
            let mut steps = Vec::new();
            for (kind, text, run) in [
                ("rejection", "Never promise a delivery date", "run-1"),
                (
                    "correction",
                    "Wait 5 minutes after a deploy before you check the error rate",
                    "run-1",
                ),
                ("suggestion", "Add a step that checks stock first", "run-1"),
                (
                    "correction",
                    "  Wait 10 minutes after a deploy\n before you check the error rate ",
                    "run-2",
                ),
                ("rejection", "never promise a delivery date.", "run-2"),
                ("approval", "Never promise a delivery date", "run-2"),
                ("rejection", "Do not send two reminders in one day", "run-3"),
                ("rejection", "Leave the discount column empty", "run-4"),
            ] {
                let added = s
                    .add(
                        FILE,
                        json!({ "text": text, "kind": kind, "fields": { "run": run },
                                "sources": [run], "keep_newest": 2,
                                "description": "Lessons from earlier runs" }),
                    )
                    .await;
                steps.push(names.clean(&added));
            }
            let list = s.list(FILE, json!({})).await;
            let edited = s
                .ok(
                    "memory/entry_update",
                    at(
                        FILE,
                        json!({ "entry_id": entry(&list, "Add a step that checks stock first")["entryId"],
                                "text": "Check stock before you quote", "fields": { "area": "tools" } }),
                    ),
                )
                .await;
            let approval = &s.list(FILE, json!({ "kind": "approval" })).await["entries"][0];
            let removed = s
                .ok(
                    "memory/entry_remove",
                    at(FILE, json!({ "entry_ids": [approval["entryId"]] })),
                )
                .await;
            let after = s.list(FILE, json!({})).await;
            let history = s.ok("memory/history", at(FILE, json!({}))).await;
            let markdown = s.text(FILE).await;
            check_golden(&json!({
                "added": steps,
                "updated": names.clean(&edited),
                "removed": names.clean(&removed),
                "entries": names.clean(&after["entries"]),
                "markdown": markdown.lines().collect::<Vec<_>>(),
                "history": names.clean(&history["revisions"]),
            }));
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_keeps_every_source_and_the_newest_wording() {
    for storage in Storage::all("typed_merge").await {
        {
            let s = Server::start(&storage, "", &[]);
            let old = "Send the weekly report to the finance team before Friday noon";
            let new = "Do not send the weekly report to the finance team before Friday noon";
            let first = s
                .add(
                    FILE,
                    json!({ "text": old, "kind": "rule", "sources": ["chat-1", "chat-2"],
                            "fields": { "by": "Priya", "team": "finance" } }),
                )
                .await;
            assert_eq!(
                (&first["created"], &first["merged"]),
                (&json!(true), &json!(false))
            );
            let second = s
                .add(
                    FILE,
                    json!({ "text": new, "kind": "rule", "sources": ["chat-2", "chat-3"],
                            "fields": { "by": "Tomas" } }),
                )
                .await;
            assert_eq!(
                (&second["created"], &second["merged"]),
                (&json!(false), &json!(true))
            );
            let merged = &second["entry"];
            assert_eq!(merged["entryId"], first["entry"]["entryId"]);
            assert_eq!(merged["text"], new);
            assert_eq!(merged["sources"], json!(["chat-1", "chat-2", "chat-3"]));
            assert_eq!(
                merged["fields"],
                json!({ "by": "Tomas", "team": "finance" })
            );
            assert_eq!(s.text(FILE).await, format!("- {new}\n"));

            let before = s
                .ok(
                    "memory/read",
                    at(FILE, json!({ "revision_id": first["revisionId"] })),
                )
                .await;
            assert_eq!(before["text"], format!("- {old}\n"), "history keeps it");
            s.ok(
                "memory/undo",
                at(
                    FILE,
                    json!({ "expected_revision_id": second["revisionId"] }),
                ),
            )
            .await;
            let undone = s.list(FILE, json!({})).await;
            assert_eq!(
                entry(&undone, old)["sources"],
                json!(["chat-1", "chat-2"]),
                "{undone}"
            );

            for n in 0..20 {
                s.add(
                    "/areas/many.md",
                    json!({ "text": "Count the crates twice", "sources": [format!("run-{n}")] }),
                )
                .await;
            }
            let many = s
                .add(
                    "/areas/many.md",
                    json!({ "text": "Count the crates twice", "sources": ["run-20"] }),
                )
                .await;
            assert_eq!(many["droppedSources"], 1, "{many}");
            let kept: Vec<String> = (5..21).map(|n| format!("run-{n}")).collect();
            assert_eq!(many["entry"]["sources"], json!(kept));
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn saying_it_again_makes_a_memory_new_again() {
    for storage in Storage::all("typed_again").await {
        {
            let s = Server::start(&storage, "", &[]);
            for text in ["Alpha crates go first", "Bravo vans leave at nine"] {
                s.add(FILE, json!({ "text": text, "kind": "rule" })).await;
            }
            let again = s
                .add(
                    FILE,
                    json!({ "text": "Alpha crates go first", "kind": "rule" }),
                )
                .await;
            assert_eq!(again["merged"], true, "{again}");
            let list = s.list(FILE, json!({})).await;
            assert_eq!(
                texts(&list),
                ["Alpha crates go first", "Bravo vans leave at nine"]
            );
            let third = s
                .add(
                    FILE,
                    json!({ "text": "Charlie signs the slip", "kind": "rule", "keep_newest": 2 }),
                )
                .await;
            assert_eq!(third["trimmed"].as_array().unwrap().len(), 1, "{third}");
            assert_eq!(
                texts(&s.list(FILE, json!({})).await),
                ["Charlie signs the slip", "Alpha crates go first"]
            );
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_markdown_edit_keeps_the_hidden_fields() {
    for storage in Storage::all("typed_edit").await {
        {
            let s = Server::start(&storage, "", &[]);
            let lines = [
                ("Alpha crates go on the first van", "a"),
                ("Bravo vans leave at nine sharp", "b"),
                ("Charlie signs every delivery slip", "c"),
                ("Delta stock is counted on Mondays", "d"),
            ];
            for (text, run) in lines {
                s.add(
                    FILE,
                    json!({ "text": text, "kind": "rule", "fields": { "run": run }, "sources": [run] }),
                )
                .await;
            }
            let before = s.list(FILE, json!({})).await;
            let text = "# Rules\n- Delta stock is counted on Mondays\n- Alpha crates go on the second van\n- Bravo vans leave at ten sharp\n- Charlie signs each delivery slip\n";
            s.ok(
                "memory/write",
                at(
                    FILE,
                    json!({ "text": text, "expected_revision_id": s.head(FILE).await }),
                ),
            )
            .await;
            assert_eq!(s.text(FILE).await, text);
            let after = s.list(FILE, json!({})).await;
            for (old, new) in [
                (lines[0].0, "Alpha crates go on the second van"),
                (lines[1].0, "Bravo vans leave at ten sharp"),
                (lines[2].0, "Charlie signs each delivery slip"),
                (lines[3].0, lines[3].0),
            ] {
                let (old, new) = (entry(&before, old), entry(&after, new));
                for key in ["entryId", "kind", "fields", "sources"] {
                    assert_eq!(old[key], new[key], "{key}: {after}");
                }
            }

            let swapped = "# Rules\n- Delta stock is counted on Mondays\n- Order paint from the harbour shop\n- Water the plants near the window\n";
            s.ok(
                "memory/write",
                at(
                    FILE,
                    json!({ "text": swapped, "expected_revision_id": s.head(FILE).await }),
                ),
            )
            .await;
            let list = s.list(FILE, json!({})).await;
            for text in [
                "Order paint from the harbour shop",
                "Water the plants near the window",
            ] {
                assert!(
                    entry(&list, text)["fields"].is_null(),
                    "an unrelated line takes nothing over: {list}"
                );
            }

            let gate = "/areas/gate.md";
            s.add(
                gate,
                json!({ "text": "The harbour gate is closed", "kind": "notice", "expires_at": soon(3600) }),
            )
            .await;
            for (text, stays) in [
                ("The harbour gate is still closed", true),
                ("Ring Tomas before noon", false),
            ] {
                s.ok(
                    "memory/write",
                    at(
                        gate,
                        json!({ "text": format!("- {text}\n"), "expected_revision_id": s.head(gate).await }),
                    ),
                )
                .await;
                let list = s.list(gate, json!({})).await;
                let e = entry(&list, text);
                assert_eq!(e["kind"], "notice", "{list}");
                assert_eq!(e["expiresAt"].is_string(), stays, "{list}");
            }
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_memories_never_reach_an_agent() {
    for storage in Storage::all("typed_expiry").await {
        {
            let s = Server::start(&storage, "", &[]);
            let ends = soon(3);
            let brief = s
                .add(
                    FILE,
                    json!({ "text": "The harbour gate is closed", "kind": "notice",
                            "expires_at": ends, "sources": ["old-chat"] }),
                )
                .await;
            assert!(brief["entry"]["expiresAt"].is_string(), "{brief}");
            s.add(
                FILE,
                json!({ "text": "Use the east door", "kind": "notice" }),
            )
            .await;
            let personal = json!({ "scope": { "user": "alex" }, "path": "/topics/me.md",
                                   "text": "Alex is away this week", "expires_at": ends });
            s.ok("memory/entry_add", personal).await;
            let seen = s.context().await;
            assert!(
                seen.contains("harbour gate") && seen.contains("Alex is away"),
                "{seen}"
            );

            tokio::time::sleep(Duration::from_millis(3200)).await;
            let seen = s.context().await;
            assert!(seen.contains("east door"), "{seen}");
            assert!(
                !seen.contains("harbour gate") && !seen.contains("Alex is away"),
                "{seen}"
            );
            let list = s.list(FILE, json!({})).await;
            assert_eq!(texts(&list), ["Use the east door"]);
            assert_eq!(list["expired"], 1);
            let all = s.list(FILE, json!({ "include_expired": true })).await;
            assert_eq!(entry(&all, "The harbour gate is closed")["expired"], true);
            let file = s.ok("memory/read", at(FILE, json!({}))).await;
            assert_eq!(file["expiredEntries"], 1, "{file}");

            let again = s
                .add(
                    FILE,
                    json!({ "text": "The harbour gate is closed", "kind": "notice" }),
                )
                .await;
            assert_eq!(again["merged"], false, "{again}");
            assert_eq!(again["expired"], json!([brief["entry"]["entryId"]]));
            assert!(again["entry"]["sources"].is_null(), "{again}");
            let past = s
                .ok(
                    "memory/read",
                    at(FILE, json!({ "revision_id": brief["revisionId"] })),
                )
                .await;
            assert!(past["text"].as_str().unwrap().contains("harbour gate"));

            let late = at(
                FILE,
                json!({ "text": "Too late", "expires_at": "2020-01-01" }),
            );
            s.fails("memory/entry_add", late, 400).await;
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handmade_file_keeps_every_line() {
    for storage in Storage::all("typed_handmade").await {
        {
            let s = Server::start(&storage, "", &[]);
            let made = s.write(FILE, HANDMADE).await;
            assert_eq!(made["head"]["version"], HANDMADE_VERSION);

            let idea = s
                .add(
                    FILE,
                    json!({ "text": "A map of the depot", "kind": "idea" }),
                )
                .await;
            assert_eq!(
                s.text(FILE).await,
                format!("{HANDMADE}\n- A map of the depot\n")
            );
            let list = s.list(FILE, json!({})).await;
            assert_eq!(texts(&list).len(), 4, "{list}");
            let refund = &entry(&list, "Ask before a refund")["entryId"];
            s.ok(
                "memory/entry_update",
                at(FILE, json!({ "entry_id": refund, "kind": "lesson" })),
            )
            .await;
            let lesson = s
                .add(
                    FILE,
                    json!({ "text": "Quote prices in euros", "kind": "lesson", "keep_newest": 1 }),
                )
                .await;
            assert_eq!(lesson["trimmed"], json!([refund]));
            let text = s.text(FILE).await;
            let (lessons, ideas) = text.split_once("## Ideas\n").unwrap();
            assert!(lessons.contains("- Quote prices in euros\n"), "{text}");
            assert!(!text.contains("refund"), "{text}");
            assert_eq!(
                ideas,
                "* A shorter form\n* A weekly digest\n- A map of the depot\n"
            );

            let digest = &entry(&list, "A weekly digest")["entryId"];
            s.ok(
                "memory/entry_update",
                at(
                    FILE,
                    json!({ "entry_id": digest, "text": "A monthly digest" }),
                ),
            )
            .await;
            let text = s.text(FILE).await;
            assert!(text.contains("* A monthly digest\n"), "{text}");
            s.ok(
                "memory/entry_remove",
                at(FILE, json!({ "entry_ids": [idea["entry"]["entryId"]] })),
            )
            .await;
            assert!(!s.text(FILE).await.contains("depot"));

            s.write("/areas/open.md", "# Setup\n```\nnever closed\n")
                .await;
            let refused = at("/areas/open.md", json!({ "text": "Hidden in the code" }));
            s.fails("memory/entry_add", refused, 400).await;
            assert_eq!(
                s.text("/areas/open.md").await,
                "# Setup\n```\nnever closed\n"
            );
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_adding_at_once_lose_nothing() {
    for storage in Storage::all("typed_race").await {
        {
            let s = Server::start(&storage, "", &[]);
            let words = [
                "amber", "birch", "cedar", "dune", "ember", "fjord", "grove", "heron",
            ];
            let mut calls = Vec::new();
            for (n, word) in words.into_iter().cycle().take(24).enumerate() {
                let (s, run) = (&s, format!("run-{n}"));
                calls.push(async move {
                    s.add(
                        FILE,
                        json!({ "text": format!("{word} pallets"), "kind": "rule", "sources": [run] }),
                    )
                    .await
                });
            }
            let made = futures_util::future::join_all(calls).await;
            assert_eq!(made.iter().filter(|m| m["created"] == true).count(), 1);
            let list = s.list(FILE, json!({})).await;
            let mut seen = texts(&list);
            seen.sort_unstable();
            assert_eq!(seen, words.map(|w| format!("{w} pallets")));
            for e in list["entries"].as_array().unwrap() {
                assert_eq!(e["sources"].as_array().unwrap().len(), 3, "{list}");
            }
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_returns_the_first_answer() {
    for storage in Storage::all("typed_retry").await {
        {
            let s = Server::start(&storage, "", &[]);
            let args = json!({ "text": "Stack the blue boxes last", "kind": "rule",
                               "idempotency_key": "k-1" });
            let first = s.add(FILE, args.clone()).await;
            s.add(FILE, json!({ "text": "Sweep the bay", "kind": "rule" }))
                .await;
            let retry = s.add(FILE, args).await;
            assert_eq!(retry["replayed"], true, "{retry}");
            assert_eq!(retry["entry"], first["entry"]);
            assert_eq!(retry["revisionId"], first["revisionId"]);
            assert_eq!(texts(&s.list(FILE, json!({})).await).len(), 2);
            let other = at(
                FILE,
                json!({ "text": "Something else", "idempotency_key": "k-1" }),
            );
            s.fails("memory/entry_add", other, 409).await;
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn forgetting_a_word_also_clears_the_hidden_fields() {
    for storage in Storage::all("typed_forget").await {
        {
            let s = Server::start(&storage, "", &[]);
            for (text, extra) in [
                ("One", json!({ "kind": "zanzibar" })),
                (
                    "Two",
                    json!({ "fields": { "place": "zanzibar", "day": "Monday" } }),
                ),
                ("Three", json!({ "fields": { "zanzibar": "yes" } })),
                (
                    "Four",
                    json!({ "sources": ["zanzibar-chat", "other-chat"] }),
                ),
            ] {
                let mut args = extra.clone();
                args["text"] = json!(text);
                s.add(FILE, args).await;
            }
            let args = json!({ "scope": scope(), "text": "zanzibar" });
            s.ok("memory/forget", args).await;
            let list = s.list(FILE, json!({})).await;
            assert!(!list.to_string().contains("zanzibar"), "{list}");
            assert_eq!(texts(&list).len(), 4);
            assert_eq!(entry(&list, "Two")["fields"], json!({ "day": "Monday" }));
            assert_eq!(entry(&list, "Four")["sources"], json!(["other-chat"]));
            assert_eq!(storage.rows_with("zanzibar").await, Vec::<String>::new());
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_requests_change_nothing() {
    for storage in Storage::all("typed_bad").await {
        {
            let s = Server::start(&storage, &reader(), &[]);
            s.write(FILE, "- Written by hand\n- Also by hand\n").await;
            s.add(FILE, json!({ "text": "Typed", "kind": "rule" }))
                .await;
            let text = s.text(FILE).await;
            let list = s.list(FILE, json!({})).await;
            let id = &entry(&list, "Typed")["entryId"];
            let hand = &entry(&list, "Written by hand")["entryId"];
            let wide: serde_json::Map<String, Value> =
                (0..17).map(|n| (format!("k{n}"), json!("v"))).collect();
            for (route, extra, status) in [
                ("entry_add", json!({ "text": " \n " }), 400),
                ("entry_add", json!({ "text": "a\u{0}b" }), 400),
                ("entry_add", json!({ "text": "x", "kind": "" }), 400),
                (
                    "entry_add",
                    json!({ "text": "x", "kind": "k".repeat(65) }),
                    400,
                ),
                (
                    "entry_add",
                    json!({ "text": "x", "kind": "two\nlines" }),
                    400,
                ),
                ("entry_add", json!({ "text": "x", "fields": wide }), 400),
                (
                    "entry_add",
                    json!({ "text": "x", "fields": { "k": "v".repeat(1025) } }),
                    400,
                ),
                ("entry_add", json!({ "text": "x", "keep_newest": 2 }), 400),
                (
                    "entry_add",
                    json!({ "text": "x", "kind": "rule", "keep_newest": 0 }),
                    400,
                ),
                ("entry_add", json!({ "text": "x".repeat(9000) }), 422),
                ("entry_update", json!({ "entry_id": id }), 400),
                (
                    "entry_update",
                    json!({ "entry_id": "ent_none", "text": "x" }),
                    404,
                ),
                (
                    "entry_update",
                    json!({ "entry_id": id, "text": "x", "expected_revision_id": "rev_old" }),
                    409,
                ),
                ("entry_remove", json!({ "entry_ids": [] }), 400),
                (
                    "entry_remove",
                    json!({ "entry_ids": [hand, "ent_none"] }),
                    404,
                ),
            ] {
                s.fails(&format!("memory/{route}"), at(FILE, extra), status)
                    .await;
            }
            assert_eq!(s.text(FILE).await, text);

            let nowhere = at("/areas/none.md", json!({}));
            s.fails("memory/entry_list", nowhere, 404).await;
            let neighbour = json!({ "scope": { "user": "alex", "project": "other" },
                                    "memory_id": list["memoryId"], "entry_ids": [id] });
            s.fails("memory/entry_remove", neighbour, 404).await;

            let (status, _) = s
                .call("tok-reader", "memory/entry_list", at(FILE, json!({})))
                .await;
            assert_eq!(status, 200);
            for (route, extra) in [
                ("entry_add", json!({ "text": "x" })),
                ("entry_update", json!({ "entry_id": id, "text": "x" })),
                ("entry_remove", json!({ "entry_ids": [id] })),
            ] {
                let (status, body) = s
                    .call("tok-reader", &format!("memory/{route}"), at(FILE, extra))
                    .await;
                assert_eq!(status, 403, "{route}: {body}");
            }
        }
        storage.drop_all().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_changes_only_what_it_names() {
    for storage in Storage::all("typed_update").await {
        {
            let s = Server::start(&storage, "", &[]);
            let made = s
                .add(
                    FILE,
                    json!({ "text": "Label every crate", "kind": "rule", "sources": ["chat-1"],
                            "fields": { "by": "Priya" }, "expires_at": soon(3600) }),
                )
                .await;
            let id = &made["entry"]["entryId"];
            let update = async |extra: Value| {
                let mut args = at(FILE, extra);
                args["entry_id"] = id.clone();
                s.ok("memory/entry_update", args).await["entry"].clone()
            };
            let e = update(json!({ "text": "Label each crate" })).await;
            assert_eq!(e["text"], "Label each crate");
            for key in ["kind", "sources", "fields", "expiresAt", "createdAt"] {
                assert_eq!(e[key], made["entry"][key], "{key}");
            }
            let e = update(json!({ "fields": { "by": "Tomas" }, "sources": ["chat-2"] })).await;
            assert_eq!(
                (&e["fields"], &e["sources"]),
                (&json!({ "by": "Tomas" }), &json!(["chat-2"]))
            );
            let e =
                update(json!({ "kind": "", "expires_at": "", "fields": {}, "sources": [] })).await;
            for key in ["kind", "sources", "fields", "expiresAt"] {
                assert!(e[key].is_null(), "{key}: {e}");
            }
            assert_eq!(s.text(FILE).await, "- Label each crate\n");
        }
        storage.drop_all().await;
    }
}
