# keep-rs

Async Rust HTTP client SDK for [Keep](https://github.com/TulipFarm/keep) (`keep serve`), providing strongly typed Memory, Knowledge, scoped clients, and structured error handling.

## Requirements

- Rust `1.100.0` or newer (edition `2024`)
- An async runtime such as `tokio`
- A running `keep serve` instance

## Install

```sh
cargo add keep-rs
```

## Quick start

```rust
use keep_rs::{
    KeepClient, KeepConfig, KnowledgeIngestRequest, KnowledgeSearchRequest,
    MemoryReadRequest, MemoryWriteRequest, Scope,
};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = KeepClient::new(
        KeepConfig::new("http://127.0.0.1:7357")?.token("your-token"),
    )?;

    let scoped = client.scope(Scope::project("alex", "billing-api"));

    scoped
        .memory()
        .write(MemoryWriteRequest::text("/topics/notes.md", "# Notes\n"))
        .await?;

    let file = scoped
        .memory()
        .read(MemoryReadRequest::path("/topics/notes.md"))
        .await?;
    println!("{}", file.text);

    scoped
        .knowledge()
        .ingest(
            KnowledgeIngestRequest::document("Keep stores cited facts and passages.")
                .source_id("doc-1")
                .collection("docs")
                .replace(true),
        )
        .await?;

    let results = scoped
        .knowledge()
        .search(KnowledgeSearchRequest::new("cited facts").limit(5))
        .await?;
    println!("{} hit(s)", results.hits.len());

    Ok(())
}
```

## Configuration & Environment variables

### `KeepConfig`

`KeepConfig::new(endpoint)` validates that `endpoint` is an HTTP(S) origin without credentials, query, fragment, or path.

| Builder method | Default | Description |
| --- | --- | --- |
| `KeepConfig::new(endpoint)` | required | Create config for an HTTP(S) origin. |
| `.token(token)` | `None` | Bearer token (redacted in `Debug` output; blank strings are ignored). |
| `.connect_timeout(Duration)` | `DEFAULT_CONNECT_TIMEOUT` (`10s`) | TCP/TLS connect timeout. |
| `.timeout(Duration)` | `DEFAULT_TIMEOUT` (`60s`) | Total request timeout. |

### Environment variables

`KeepConfig::from_env()` and `KeepClient::from_env()` return `Ok(None)` when `KEEP_ENDPOINT` is unset or blank:

| Variable | Required | Description |
| --- | --- | --- |
| `KEEP_ENDPOINT` | Yes | HTTP(S) origin of `keep serve`. |
| `KEEP_TOKEN` | No | Bearer token. Takes precedence over `KEEP_TOKEN_FILE`. |
| `KEEP_TOKEN_FILE` | No | Path to a file whose trimmed contents are used as the Bearer token when `KEEP_TOKEN` is unset or blank. |

```rust
use keep_rs::KeepClient;

let client = KeepClient::from_env()?.expect("KEEP_ENDPOINT must be set");
```

### Scopes

Construct a `Scope` and pass it to `client.scope(...)`:

- `Scope::personal(user)` — user scope (`project: None`)
- `Scope::force_personal(user)` — explicitly personal scope (`project: Some("")`)
- `Scope::project(user, project)` — project scope
- `Scope::is_empty(&self) -> bool`

## API Reference

### `KeepClient` & `ScopedClient`

| Method | Signature | Description |
| --- | --- | --- |
| `KeepClient::new` | `(config: KeepConfig) -> Result<Self, ConfigError>` | Build a client with redirects disabled and configured timeouts. |
| `KeepClient::from_env` | `() -> Result<Option<Self>, ConfigError>` | Build a client from `KEEP_ENDPOINT` and `KEEP_TOKEN` / `KEEP_TOKEN_FILE`. |
| `endpoint` | `(&self) -> &str` | Normalized endpoint origin. |
| `scope` | `(&self, scope: Scope) -> ScopedClient<'_>` | Borrow a scoped view (`scoped.scope()`, `scoped.memory()`, `scoped.knowledge()`). |
| `memory` | `(&self) -> MemoryClient<'_>` | Access unscoped Memory operations. |
| `knowledge` | `(&self) -> KnowledgeClient<'_>` | Access unscoped Knowledge operations. |
| `delete_scope` | `(&self, req: ScopeDeleteRequest) -> Result<ScopeDeleteResult>` | Permanently erase one user and project, or every project of a user with `.all_projects(true)`. The confirmation must repeat the scope, such as `user:alex/project:demo` or `user:alex`. Needs an administrator token when the server uses tokens. |
| `health` | `(&self) -> Result<HealthInfo>` | `GET /v1/health` (unauthenticated). |
| `ready` | `(&self) -> Result<HealthInfo>` | `GET /v1/health/ready` (unauthenticated). |
| `tools` | `(&self) -> Result<Vec<ToolDescriptor>>` | `GET /v1/tools` (authenticated). |

### `MemoryClient` (`client.memory()` / `scoped.memory()`)

| Method | Signature | Description |
| --- | --- | --- |
| `context` | `(&self, req: MemoryContextRequest) -> Result<MemoryContext>` | Assemble standing memory context (`budget_tokens`, `query`, `referenced_paths`, `include_knowledge`, `include_personal`). |
| `list` | `(&self, req: MemoryListRequest) -> Result<MemoryList>` | List files (`category`, `include_trashed`, `after`, `limit`). |
| `list_all` | `(&self, req: MemoryListRequest) -> Result<Vec<ListedFile>>` | Automatically paginate `list` until `next_after` is `None`. |
| `read` | `(&self, req: MemoryReadRequest) -> Result<MemoryFile>` | Read by `MemoryReadRequest::path`, `::memory_id`, or `::target`, with optional `revision_id` and `include_entries`. |
| `read_optional` | `(&self, req: MemoryReadRequest) -> Result<Option<MemoryFile>>` | Same as `read`, mapping `ErrorCode::NotFound` to `Ok(None)`. |
| `write` | `(&self, req: MemoryWriteRequest) -> Result<WriteOutcome>` | Write full `MemoryWriteRequest::text` or `MemoryWriteRequest::edit` (`MemoryEdit::StrReplace` / `MemoryEdit::Insert`), with `expected_revision_id`, `merge`, `description`, `idempotency_key`. |
| `update_metadata` | `(&self, req: MemoryUpdateMetadataRequest) -> Result<MetadataOutcome>` | Update `description` and/or `display_name` with compare-and-swap (`expected_revision_id`). |
| `history` | `(&self, target: MemoryTarget) -> Result<MemoryHistory>` | List revisions for `MemoryTarget::path(...)` or `MemoryTarget::memory_id(...)`. |
| `undo` | `(&self, req: MemoryUndoRequest) -> Result<WriteOutcome>` | Revert to the previous revision or `target_revision_id`. |
| `delete` | `(&self, req: MemoryDeleteRequest) -> Result<WriteOutcome>` | Move a file to trash using `expected_revision_id`. |
| `restore` | `(&self, target: MemoryTarget) -> Result<WriteOutcome>` | Restore a trashed file. |
| `forget` | `(&self, req: MemoryForgetRequest) -> Result<ForgetReceipt>` | Permanently erase a file (`::file`), entry (`::entry`), or exact text (`::text`, optionally scoped with `.in_file`). |
| `add_entry` | `(&self, req: MemoryEntryAddRequest) -> Result<EntryWriteOutcome>` | Add one entry to a file, with optional `kind`, `field`, `source`, `expires_at`, `keep_newest`, `description`, `idempotency_key`. An entry that says the same thing is merged instead of repeated. |
| `list_entries` | `(&self, req: MemoryEntryListRequest) -> Result<MemoryEntries>` | List a file's entries, newest first (`kind`, `include_expired`). |
| `update_entry` | `(&self, req: MemoryEntryUpdateRequest) -> Result<EntryWriteOutcome>` | Change one entry by id. `clear_kind` and `clear_expiry` remove those values. |
| `remove_entries` | `(&self, req: MemoryEntryRemoveRequest) -> Result<EntryWriteOutcome>` | Remove up to 128 entries by id. |
| `export` | `(&self, req: MemoryExportRequest) -> Result<MemoryExport>` | Export live memory files with `InstructionFilesPolicy` (`Refuse`, `Skip`, `AllowMarked`). |

```rust
use keep_rs::{MemoryContextRequest, MemoryEdit, MemoryWriteRequest};

let written = scoped
    .memory()
    .write(
        MemoryWriteRequest::text("/topics/deploy.md", "# Deploy\n\nUse blue-green rollouts.\n")
            .description("Deployment conventions"),
    )
    .await?;

scoped
    .memory()
    .write(
        MemoryWriteRequest::edit(
            "/topics/deploy.md",
            MemoryEdit::StrReplace {
                old: "blue-green".into(),
                new: "canary".into(),
                replace_all: false,
            },
        )
        .expected_revision_id(written.revision_id)
        .merge(true),
    )
    .await?;

let ctx = scoped
    .memory()
    .context(
        MemoryContextRequest::new()
            .query("deployment strategy")
            .budget_tokens(4096),
    )
    .await?;
```

### `KnowledgeClient` (`client.knowledge()` / `scoped.knowledge()`)

| Method | Signature | Description |
| --- | --- | --- |
| `ingest` | `(&self, req: KnowledgeIngestRequest) -> Result<KnowledgeIngestResult>` | Ingest `::document(text)` or `::episodes(vec)` with `source_id`, `title`, `collection`, `kind`, `occurred_at`, `metadata`, `replace`, `priority` (`IngestPriority::Interactive` or `Bulk`). |
| `ingest_batch` | `(&self, req: KnowledgeIngestBatchRequest) -> Result<KnowledgeIngestBatchResult>` | Import up to `INGEST_BATCH_LIMIT` (`1000`) documents. Send more with the same `operation_id`, and `.last(true)` on the last call. |
| `operation` | `(&self, req: KnowledgeOperationRequest) -> Result<KnowledgeOperation>` | Follow an import: its state, counts and documents (`state`, `after`, `limit`). |
| `context` | `(&self, req: KnowledgeContextRequest) -> Result<KnowledgeContext>` | Build ready-to-use text for a prompt with its sources, or `ContextStatus::NothingRelevant` (`budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`, `include`). |
| `search` | `(&self, req: KnowledgeSearchRequest) -> Result<KnowledgeSearchResult>` | Hybrid search with `limit`, `budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`. |
| `fetch` | `(&self, req: KnowledgeFetchRequest) -> Result<serde_json::Value>` | Fetch full evidence for a `chunk_...` or `fact_...` id. |
| `cite` | `(&self, req: KnowledgeCiteRequest) -> Result<KnowledgeCitations>` | Resolve citations for a hit or evidence id. |
| `index` | `(&self, req: KnowledgeIndexRequest) -> Result<serde_json::Value>` | Browse the book index (`KnowledgeIndexRequest::level(0 \| 1 \| 2)`, `collection`, `prefix`, `cursor`, `budget_tokens`, `source_ids`, `collections`). |
| `traverse` | `(&self, req: KnowledgeTraverseRequest) -> Result<serde_json::Value>` | Traverse the knowledge graph around `start` (`depth`, `fanout`, `as_of`, `valid_at`, `source_ids`, `collections`). |
| `status` | `(&self) -> Result<KnowledgeStatus>` | Check background enrichment job status. |
| `summarize` | `(&self, req: KnowledgeSummarizeRequest) -> Result<KnowledgeSummary>` | Summarize a `::source_id`, `::text`, or `::episodes`. |
| `forget_source` | `(&self, source_id: impl Into<String>) -> Result<KnowledgeForgetSourceResult>` | Permanently erase one source and derived data. |
| `forget_sources` | `(&self, source_ids: Vec<String>) -> Result<KnowledgeForgetSourcesResult>` | Permanently erase up to `FORGET_SOURCES_LIMIT` (`1000`) sources in one call. |
| `rebuild_projection` | `(&self) -> Result<KnowledgeRebuildResult>` | Re-project all chunks and facts in the scope into the vector index. |

Exported constants: `DEFAULT_CONNECT_TIMEOUT` (`10s`), `DEFAULT_TIMEOUT` (`60s`), `FORGET_SOURCES_LIMIT` (`1000`), `INGEST_BATCH_LIMIT` (`1000`), `SEARCH_SOURCE_LIMIT` (`20000`, the most `source_ids` for `search` and `context`), `SOURCE_ALLOWLIST_LIMIT` (`1000`, for the other calls).

`delete_scope`, the entry methods, `ingest_batch`, `operation`, `context`, `priority` and the `SEARCH_SOURCE_LIMIT` need Keep 0.4.0 or later.

```rust
use keep_rs::{Episode, KnowledgeCiteRequest, KnowledgeIngestRequest, KnowledgeSearchRequest};

scoped
    .knowledge()
    .ingest(
        KnowledgeIngestRequest::episodes(vec![
            Episode::new("We cut p99 latency to 40ms.")
                .speaker("Alex")
                .occurred_at("2026-04-01T09:00:00Z"),
        ])
        .source_id("standup-2026-04-01")
        .collection("meetings")
        .kind("conversation"),
    )
    .await?;

let search = scoped
    .knowledge()
    .search(
        KnowledgeSearchRequest::new("p99 latency")
            .collections(vec!["meetings".into()])
            .budget_tokens(1500),
    )
    .await?;

if let Some(hit) = search.hits.first() {
    let citations = scoped
        .knowledge()
        .cite(KnowledgeCiteRequest::new(&hit.item.id))
        .await?;
    println!("{} citation(s)", citations.citations.len());
}
```

Import many documents and wait until they can be searched:

```rust
use keep_rs::{
    BatchDocument, ContextStatus, KnowledgeContextRequest, KnowledgeIngestBatchRequest,
    KnowledgeOperationRequest, OperationState,
};

let started = scoped
    .knowledge()
    .ingest_batch(
        KnowledgeIngestBatchRequest::new(vec![
            BatchDocument::text("handbook-travel", "Book trains two weeks ahead."),
            BatchDocument::text("handbook-leave", "Ask for leave a month ahead."),
        ])
        .idempotency_key("handbook-2026-04")
        .last(true),
    )
    .await?;

loop {
    let operation = scoped
        .knowledge()
        .operation(KnowledgeOperationRequest::new(&started.operation_id))
        .await?;
    if operation.state == OperationState::Complete {
        break;
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
}

let context = scoped
    .knowledge()
    .context(KnowledgeContextRequest::new("How early do I book a train?"))
    .await?;
if context.status == ContextStatus::Ok {
    println!("{}", context.text);
}
```

## Error handling

Configuration errors return `ConfigError` (`InvalidEndpoint`, `TokenFile(std::io::Error)`, `Http(String)`).

Request errors return `KeepError`:

- `KeepError::Api { status, code, message, reason, details }` — structured server error with `ErrorCode` (`Invalid`, `Unauthorized`, `PermissionDenied`, `NotFound`, `Conflict`, `PayloadTooLarge`, `LimitExceeded`, `BudgetExceeded`, `Unavailable`, `Internal`, `Unknown`)
- `KeepError::Unavailable { reason, status, message }` — transport or readiness failure with `UnavailableReason` (`Timeout`, `Unreachable`, `NotReady`, `InvalidResponse`)

Helper methods on `KeepError`: `code()`, `reason()`, `unavailable_reason()`, `is_not_found()`, `is_conflict()`, `is_retryable()` (true for `ErrorCode::Unavailable`, `UnavailableReason::Unreachable`, and `UnavailableReason::NotReady`), and `conflict_head() -> Option<Head>`.

```rust
use keep_rs::{KeepError, MemoryWriteRequest};

let res = scoped
    .memory()
    .write(
        MemoryWriteRequest::text("/topics/deploy.md", "# Updated\n")
            .expected_revision_id(stale_revision_id),
    )
    .await;

match res {
    Ok(outcome) => println!("wrote revision {}", outcome.revision_id),
    Err(err) if err.is_conflict() => {
        if let Some(head) = err.conflict_head() {
            eprintln!("conflict; current head is {}", head.revision_id);
        }
    }
    Err(err) if err.is_retryable() => {
        eprintln!("transient error: {err}");
    }
    Err(err) => return Err(err.into()),
}
```

## License

MIT. See [LICENSE](https://github.com/TulipFarm/keep/blob/main/LICENSE).

---

## More from TulipFarm

<p align="center">
  <a href="https://tulipfarm.ai">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://tulipfarm.ai/banners/tulipfarm-readme-footer-dark.svg" />
      <img src="https://tulipfarm.ai/banners/tulipfarm-readme-footer.svg" alt="TulipFarm — Build and run business operations with agents" width="100%" />
    </picture>
  </a>
</p>

| Project | Description |
| --- | --- |
| [**TulipFarm**](https://github.com/TulipFarm/tulipfarm) | Open-source workspace for business operations with agents, records, knowledge & workflows |
| [**Keep**](https://github.com/TulipFarm/keep) | Open-source memory and knowledge server for AI agents, written in Rust |
| [**Huntsman**](https://github.com/TulipFarm/huntsman) | Self-hosted Go + Lightpanda web scraper with Firecrawl-compatible API & MCP server |
| [**Spawnbox**](https://github.com/TulipFarm/spawnbox) | Self-hosted microVM sandboxes (Firecracker & gVisor) for AI agents, written in Rust |
| [**Sprõut**](https://github.com/TulipFarm/sprout) | Accessible React 19 + Base UI + Tailwind CSS 4 component library |
