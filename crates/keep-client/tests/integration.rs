use std::collections::BTreeMap;
use std::sync::Arc;

use keep_client::{
    Episode, ErrorCode, InstructionFilesPolicy, KeepClient, KeepConfig, KnowledgeCiteRequest,
    KnowledgeFetchRequest, KnowledgeIndexRequest, KnowledgeIngestRequest, KnowledgeSearchRequest,
    MemoryContextRequest, MemoryDeleteRequest, MemoryEdit, MemoryExportRequest,
    MemoryForgetRequest, MemoryListRequest, MemoryReadRequest, MemoryTarget, MemoryUndoRequest,
    MemoryUpdateMetadataRequest, MemoryWriteRequest, Scope,
};
use keep_server::http::{DEFAULT_MAX_BODY_BYTES, router};
use keep_server::scope::Scope as ServerScope;
use keep_server::service::{KeepService, ServiceOptions};

async fn spawn_server(token: Option<String>) -> (String, tokio::task::JoinHandle<()>) {
    let opts = ServiceOptions::new(ServerScope::new("default-user", None).unwrap());
    let service = Arc::new(KeepService::in_memory(opts));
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
