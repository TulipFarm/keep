use std::collections::BTreeMap;
use std::sync::Arc;

use keep_rs::{
    BatchDocument, ContextSection, ContextStatus, DocumentState, Episode, ErrorCode,
    IngestPriority, InstructionFilesPolicy, KeepClient, KeepConfig, KnowledgeCiteRequest,
    KnowledgeContextRequest, KnowledgeFetchRequest, KnowledgeIndexRequest,
    KnowledgeIngestBatchRequest, KnowledgeIngestRequest, KnowledgeOperationRequest,
    KnowledgeSearchRequest, MemoryContextRequest, MemoryDeleteRequest, MemoryEdit,
    MemoryEntryAddRequest, MemoryEntryListRequest, MemoryEntryRemoveRequest,
    MemoryEntryUpdateRequest, MemoryExportRequest, MemoryForgetRequest, MemoryListRequest,
    MemoryReadRequest, MemoryTarget, MemoryUndoRequest, MemoryUpdateMetadataRequest,
    MemoryWriteRequest, OperationState, SEARCH_SOURCE_LIMIT, Scope, ScopeDeleteRequest,
    SectionState,
};
use keep_server::http::{DEFAULT_MAX_BODY_BYTES, router};
use keep_server::scope::Scope as ServerScope;
use keep_server::service::{KeepService, ServiceOptions};

async fn spawn_server(token: Option<String>) -> (String, tokio::task::JoinHandle<()>) {
    let opts = ServiceOptions::new(ServerScope::new("default-user", None).unwrap());
    let service = Arc::new(KeepService::in_memory(opts));
    service.spawn_worker(std::time::Duration::from_millis(50));
    let app = router(service, token, DEFAULT_MAX_BODY_BYTES);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn health_ready_tools_and_auth() {
    let (endpoint, handle) = spawn_server(Some("secret-token".into())).await;

    let unauth = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    let health = unauth.health().await.unwrap();
    assert_eq!(health.status, "ok");
    let ready = unauth.ready().await.unwrap();
    assert_eq!(ready.status, "ready");
    let err = unauth.tools().await.unwrap_err();
    assert_eq!(err.code(), Some(ErrorCode::Unauthorized));

    let authed =
        KeepClient::new(KeepConfig::new(&endpoint).unwrap().token("secret-token")).unwrap();
    let tools = authed.tools().await.unwrap();
    assert!(tools.len() >= 20);
    assert!(tools.iter().any(|t| t.name == "memory_write"));
    assert!(tools.iter().any(|t| t.name == "knowledge_search"));

    handle.abort();
}

#[tokio::test]
async fn memory_full_lifecycle_and_pagination() {
    let (endpoint, handle) = spawn_server(None).await;
    let client = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    let scoped = client.scope(Scope::personal("alice"));
    let mem = scoped.memory();

    assert!(
        mem.read_optional(MemoryReadRequest::path("/you/profile.md"))
            .await
            .unwrap()
            .is_none()
    );

    let created = mem
        .write(
            MemoryWriteRequest::text("/you/profile.md", "# Alice\n\nLikes Rust.\n")
                .description("Alice profile"),
        )
        .await
        .unwrap();
    assert!(created.changed);

    let read = mem
        .read(MemoryReadRequest::path("/you/profile.md").include_entries(true))
        .await
        .unwrap();
    assert_eq!(read.text, "# Alice\n\nLikes Rust.\n");
    assert_eq!(read.revision_id, created.revision_id);
    assert!(read.is_head);

    let edited = mem
        .write(
            MemoryWriteRequest::edit(
                "/you/profile.md",
                MemoryEdit::StrReplace {
                    old: "Likes Rust.".into(),
                    new: "Loves Rust and Keep.".into(),
                    replace_all: false,
                },
            )
            .expected_revision_id(&created.revision_id),
        )
        .await
        .unwrap();
    assert!(edited.changed);

    let conflict = mem
        .write(
            MemoryWriteRequest::text("/you/profile.md", "stale write\n")
                .expected_revision_id(&created.revision_id),
        )
        .await
        .unwrap_err();
    assert!(conflict.is_conflict());
    assert_eq!(
        conflict.conflict_head().map(|h| h.revision_id),
        Some(edited.revision_id.clone())
    );

    let meta = mem
        .update_metadata(
            MemoryUpdateMetadataRequest::new(
                MemoryTarget::path("/you/profile.md"),
                &edited.revision_id,
            )
            .description("Updated bio")
            .display_name("Profile"),
        )
        .await
        .unwrap();
    assert_eq!(meta.description, "Updated bio");

    let hist = mem
        .history(MemoryTarget::path("/you/profile.md"))
        .await
        .unwrap();
    assert!(hist.revisions.len() >= 2);

    let undone = mem
        .undo(
            MemoryUndoRequest::new(MemoryTarget::path("/you/profile.md"), &meta.revision_id)
                .target_revision_id(&created.revision_id),
        )
        .await
        .unwrap();
    let after_undo = mem
        .read(MemoryReadRequest::path("/you/profile.md"))
        .await
        .unwrap();
    assert_eq!(after_undo.text, "# Alice\n\nLikes Rust.\n");

    mem.write(MemoryWriteRequest::text("/topics/sdk.md", "SDK notes\n"))
        .await
        .unwrap();
    let all = mem
        .list_all(MemoryListRequest::new().limit(1))
        .await
        .unwrap();
    assert_eq!(all.len(), 2);

    let ctx = mem
        .context(
            MemoryContextRequest::new()
                .budget_tokens(2048)
                .query("Rust"),
        )
        .await
        .unwrap();
    assert!(ctx.text.contains("Likes Rust."));

    let exported = mem
        .export(MemoryExportRequest::new().instruction_files(InstructionFilesPolicy::Skip))
        .await
        .unwrap();
    assert_eq!(exported.files.len(), 2);

    let deleted = mem
        .delete(MemoryDeleteRequest::new(
            MemoryTarget::path("/you/profile.md"),
            &undone.revision_id,
        ))
        .await
        .unwrap();
    assert!(deleted.changed);
    assert!(
        mem.read_optional(MemoryReadRequest::path("/you/profile.md"))
            .await
            .unwrap()
            .is_none()
    );

    mem.restore(MemoryTarget::path("/you/profile.md"))
        .await
        .unwrap();
    assert!(
        mem.read_optional(MemoryReadRequest::path("/you/profile.md"))
            .await
            .unwrap()
            .is_some()
    );

    let receipt = mem
        .forget(MemoryForgetRequest::file(MemoryTarget::path(
            "/you/profile.md",
        )))
        .await
        .unwrap();
    assert_eq!(receipt.files_purged.len(), 1);

    handle.abort();
}

#[tokio::test]
async fn knowledge_full_lifecycle() {
    let (endpoint, handle) = spawn_server(None).await;
    let client = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    let scoped = client.scope(Scope::project("alice", "sdk"));
    let kb = scoped.knowledge();

    let mut meta = BTreeMap::new();
    meta.insert("url".into(), "https://keep.tulipfarm.ai/docs/sdk".into());

    let ingested = kb
        .ingest(
            KnowledgeIngestRequest::document(
                "Keep provides a Rust HTTP client SDK called keep-client for Memory and Knowledge.",
            )
            .source_id("doc-sdk")
            .title("Keep Rust SDK")
            .collection("docs")
            .metadata(meta)
            .replace(true),
        )
        .await
        .unwrap();
    assert_eq!(ingested.source_id, "doc-sdk");
    assert_eq!(ingested.report.episodes_added, 1);

    let conv = kb
        .ingest(
            KnowledgeIngestRequest::episodes(vec![
                Episode::new("Let us ship keep-client as an open-source crate.")
                    .id("m1")
                    .speaker("alice"),
            ])
            .source_id("chat-1")
            .collection("chats"),
        )
        .await
        .unwrap();
    assert_eq!(conv.source_id, "chat-1");

    let search = kb
        .search(
            KnowledgeSearchRequest::new("keep-client Rust HTTP SDK")
                .limit(5)
                .collections(vec!["docs".into()]),
        )
        .await
        .unwrap();
    assert!(!search.hits.is_empty());
    let first = &search.hits[0];
    assert_eq!(first.source_id, "doc-sdk");
    assert_eq!(
        first
            .citation
            .source_metadata
            .get("url")
            .map(String::as_str),
        Some("https://keep.tulipfarm.ai/docs/sdk")
    );

    let fetched = kb
        .fetch(KnowledgeFetchRequest::new(&first.item.id))
        .await
        .unwrap();
    assert!(fetched.is_object());

    let cited = kb
        .cite(KnowledgeCiteRequest::new(&first.item.id))
        .await
        .unwrap();
    assert!(!cited.citations.is_empty());

    let idx = kb.index(KnowledgeIndexRequest::level(0)).await.unwrap();
    assert!(idx.is_object());

    let status = kb.status().await.unwrap();
    assert!(status.enrichment.is_object());

    let rebuilt = kb.rebuild_projection().await.unwrap();
    assert!(rebuilt.jobs.is_object());

    let forgotten_one = kb.forget_source("doc-sdk").await.unwrap();
    assert_eq!(forgotten_one.source_id, "doc-sdk");
    assert_eq!(forgotten_one.receipt.episodes, 1);

    let forgotten_batch = kb
        .forget_sources(vec!["chat-1".into(), "does-not-exist".into()])
        .await
        .unwrap();
    assert_eq!(forgotten_batch.forgotten.len(), 1);
    assert_eq!(forgotten_batch.missing, vec!["does-not-exist".to_string()]);

    handle.abort();
}

#[tokio::test]
async fn bulk_import_is_followed_to_the_end() {
    let (endpoint, handle) = spawn_server(None).await;
    let client = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    let scoped = client.scope(Scope::project("priya", "harbour"));
    let kb = scoped.knowledge();

    let first = kb
        .ingest_batch(
            KnowledgeIngestBatchRequest::new(vec![
                BatchDocument::text("berths", "Berth 4 is closed for dredging until May.")
                    .title("Berths")
                    .collection("ops"),
                BatchDocument::episodes(
                    "radio",
                    vec![Episode::new("The pilot boat leaves at six.").speaker("Tomas")],
                ),
                BatchDocument::new("empty"),
            ])
            .idempotency_key("harbour-import"),
        )
        .await
        .unwrap();
    assert!(!first.closed);
    let states: Vec<_> = first.documents.iter().map(|d| d.state).collect();
    assert_eq!(
        states,
        [
            DocumentState::Stored,
            DocumentState::Stored,
            DocumentState::Failed
        ]
    );
    let error = first.documents[2].error.as_ref().unwrap();
    assert_eq!(error.code, "invalid");
    assert!(!error.message.is_empty());

    let open = kb
        .operation(KnowledgeOperationRequest::new(&first.operation_id))
        .await
        .unwrap();
    assert_eq!(open.state, OperationState::Open);

    let last = kb
        .ingest_batch(
            KnowledgeIngestBatchRequest::new(vec![])
                .operation_id(&first.operation_id)
                .last(true),
        )
        .await
        .unwrap();
    assert!(last.closed);
    assert_eq!(last.operation_id, first.operation_id);

    let mut done = kb
        .operation(KnowledgeOperationRequest::new(&first.operation_id))
        .await
        .unwrap();
    for _ in 0..100 {
        if done.state == OperationState::Complete {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        done = kb
            .operation(KnowledgeOperationRequest::new(&first.operation_id))
            .await
            .unwrap();
    }
    assert_eq!(done.state, OperationState::Complete);
    assert_eq!(
        (done.counts.total, done.counts.indexed, done.counts.failed),
        (3, 2, 1)
    );

    let page = kb
        .operation(
            KnowledgeOperationRequest::new(&first.operation_id)
                .state(DocumentState::Indexed)
                .limit(1),
        )
        .await
        .unwrap();
    assert_eq!(page.documents[0].source_id, "berths");
    let rest = kb
        .operation(
            KnowledgeOperationRequest::new(&first.operation_id)
                .state(DocumentState::Indexed)
                .after(page.next_after.unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(rest.documents[0].source_id, "radio");
    assert_eq!(rest.next_after, None);

    let bulk = kb
        .ingest(
            KnowledgeIngestRequest::document("Fuel deliveries arrive on Tuesdays.")
                .source_id("fuel")
                .priority(IngestPriority::Bulk),
        )
        .await
        .unwrap();
    assert_eq!(bulk.enrichment["state"], "pending");

    handle.abort();
}

#[tokio::test]
async fn context_answers_with_sources_or_says_there_is_nothing() {
    let (endpoint, handle) = spawn_server(None).await;
    let client = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    let scoped = client.scope(Scope::project("priya", "harbour"));
    let kb = scoped.knowledge();
    kb.ingest(
        KnowledgeIngestRequest::document("Berth 4 is closed for dredging until May.")
            .source_id("berths")
            .title("Berths")
            .collection("ops"),
    )
    .await
    .unwrap();

    let mut source_ids: Vec<String> = (1..SEARCH_SOURCE_LIMIT).map(|n| format!("s{n}")).collect();
    source_ids.push("berths".into());
    let found = kb
        .context(
            KnowledgeContextRequest::new("Why is berth 4 closed?")
                .budget_tokens(500)
                .source_ids(source_ids)
                .collections(vec!["ops".into()])
                .include(vec![ContextSection::Excerpts]),
        )
        .await
        .unwrap();
    assert_eq!(found.status, ContextStatus::Ok);
    assert!(found.text.contains("closed for dredging"));
    assert!(found.tokens > 0 && found.tokens <= 500);
    assert_eq!(found.sources[0].source_id, "berths");
    assert_eq!(found.sources[0].section, ContextSection::Excerpts);
    assert_eq!(
        found.sections[&ContextSection::Excerpts].state,
        SectionState::Included
    );
    assert_eq!(
        found.sections[&ContextSection::Facts].state,
        SectionState::NotRequested
    );
    assert!(found.allowance.unwrap().used > 0);

    let nothing = kb
        .context(KnowledgeContextRequest::new("Why is berth 4 closed?").source_ids(vec![]))
        .await
        .unwrap();
    assert_eq!(nothing.status, ContextStatus::NothingRelevant);
    assert!(nothing.sources.is_empty());

    handle.abort();
}

#[tokio::test]
async fn typed_entries_keep_their_kind_fields_and_sources() {
    let (endpoint, handle) = spawn_server(None).await;
    let client = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    let scoped = client.scope(Scope::project("priya", "harbour"));
    let mem = scoped.memory();
    let file = || MemoryTarget::path("/topics/rules.md");

    let added = mem
        .add_entry(
            MemoryEntryAddRequest::new(file(), "Never schedule a tug after ten at night.")
                .kind("rule")
                .field("run", "r1")
                .source("chat-1")
                .description("Harbour rules")
                .idempotency_key("rule-1"),
        )
        .await
        .unwrap();
    assert!(added.created && added.changed);
    let entry = added.entry.unwrap();
    assert_eq!(entry.kind.as_deref(), Some("rule"));
    assert_eq!(entry.fields["run"], "r1");
    assert_eq!(entry.sources, ["chat-1"]);

    let again = mem
        .add_entry(
            MemoryEntryAddRequest::new(file(), "Never schedule a tug after ten at night!")
                .kind("rule")
                .source("chat-2"),
        )
        .await
        .unwrap();
    assert!(again.merged && !again.created);
    assert_eq!(again.entry.unwrap().entry_id, entry.entry_id);

    let updated = mem
        .update_entry(
            MemoryEntryUpdateRequest::new(file(), &entry.entry_id)
                .text("Never schedule a tug after nine at night.")
                .kind("policy")
                .fields([("run", "r2")])
                .sources(["chat-3"])
                .expires_at("2099-01-01"),
        )
        .await
        .unwrap();
    let changed = updated.entry.unwrap();
    assert_eq!(changed.text, "Never schedule a tug after nine at night.");
    assert_eq!(changed.kind.as_deref(), Some("policy"));
    assert_eq!(changed.fields["run"], "r2");
    assert_eq!(changed.sources, ["chat-3"]);
    assert!(changed.expires_at.unwrap().starts_with("2099-01-01"));

    let listed = mem
        .list_entries(MemoryEntryListRequest::new(file()).kind("policy"))
        .await
        .unwrap();
    assert_eq!(listed.entries.len(), 1);
    assert_eq!(listed.entries[0].entry_id, entry.entry_id);
    assert_eq!(listed.revision_id, updated.revision_id);

    let read = mem
        .read(MemoryReadRequest::path("/topics/rules.md").include_entries(true))
        .await
        .unwrap();
    assert!(
        read.entries
            .iter()
            .any(|e| e.kind.as_deref() == Some("policy"))
    );

    let stale = mem
        .remove_entries(
            MemoryEntryRemoveRequest::new(file(), [&entry.entry_id])
                .expected_revision_id("rev_gone"),
        )
        .await
        .unwrap_err();
    assert!(stale.is_conflict() || stale.is_not_found());

    let removed = mem
        .remove_entries(MemoryEntryRemoveRequest::new(file(), [&entry.entry_id]))
        .await
        .unwrap();
    assert_eq!(removed.removed, [entry.entry_id]);
    let left = mem
        .list_entries(MemoryEntryListRequest::new(file()).include_expired(true))
        .await
        .unwrap();
    assert!(left.entries.is_empty());

    handle.abort();
}

#[tokio::test]
async fn deleting_a_scope_leaves_the_others() {
    let (endpoint, handle) = spawn_server(None).await;
    let client = KeepClient::new(KeepConfig::new(&endpoint).unwrap()).unwrap();
    for project in ["harbour", "lighthouse"] {
        let scoped = client.scope(Scope::project("priya", project));
        scoped
            .memory()
            .write(MemoryWriteRequest::text("/topics/a.md", "# A\n"))
            .await
            .unwrap();
        scoped
            .knowledge()
            .ingest(KnowledgeIngestRequest::document("The lamp turns at dusk.").source_id(project))
            .await
            .unwrap();
    }

    let refused = client
        .delete_scope(ScopeDeleteRequest::new(
            Scope::project("priya", "harbour"),
            "harbour",
        ))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some(ErrorCode::Invalid));

    let gone = client
        .delete_scope(ScopeDeleteRequest::new(
            Scope::project("priya", "harbour"),
            "user:priya/project:harbour",
        ))
        .await
        .unwrap();
    assert!(!gone.all_projects);
    assert_eq!((gone.memory.files, gone.knowledge.sources), (1, 1));

    let left = client
        .scope(Scope::project("priya", "lighthouse"))
        .memory()
        .list(MemoryListRequest::new())
        .await
        .unwrap();
    assert_eq!(left.files.len(), 1);

    let all = client
        .delete_scope(
            ScopeDeleteRequest::new(Scope::personal("priya"), "user:priya").all_projects(true),
        )
        .await
        .unwrap();
    assert!(all.all_projects);
    assert_eq!((all.memory.files, all.knowledge.sources), (1, 1));

    handle.abort();
}
