# @tulipfarm/keep-sdk

Zero-dependency TypeScript HTTP client SDK for [Keep](https://github.com/TulipFarm/keep) (`keep serve`), built on native `fetch`.

## Requirements

- Node.js `>=20` (ESM, native `fetch` and `AbortSignal.timeout`)
- A running `keep serve` instance

## Install

```sh
pnpm add @tulipfarm/keep-sdk
```

```sh
npm install @tulipfarm/keep-sdk
```

```sh
yarn add @tulipfarm/keep-sdk
```

## Quick start

```ts
import { KeepClient } from "@tulipfarm/keep-sdk";

const keep = new KeepClient({
  endpoint: process.env.KEEP_ENDPOINT ?? "http://127.0.0.1:7357",
  token: process.env.KEEP_TOKEN,
});

const scoped = keep.forScope({ user: "alex", project: "demo" });

await scoped.memory.write({
  path: "/you/profile.md",
  text: "# Alex\n\nPrefers concise answers.\n",
});

const file = await scoped.memory.read({ path: "/you/profile.md" });
console.log(file.text);

await scoped.knowledge.ingest({
  source_id: "notes-1",
  title: "Project notes",
  collection: "docs",
  text: "Alex works on Keep in Lisbon.",
  replace: true,
});

const results = await scoped.knowledge.search({
  query: "Where does Alex work?",
  budget_tokens: 2000,
  limit: 5,
});
console.log(results.hits);
```

## Configuration

`new KeepClient(options: KeepClientOptions)` accepts:

| Option | Type | Default | Description |
| --- | --- | --- | --- |
| `endpoint` | `string \| URL` | required | HTTP(S) origin of `keep serve` (no credentials, query, fragment, or path). |
| `token` | `string` | `undefined` | Optional Bearer token sent in `Authorization: Bearer <token>` on authenticated requests. |
| `timeoutMs` | `number` | `60000` | Request timeout in milliseconds. |
| `defaultScope` | `Scope` | `undefined` | Default `{ user?: string; project?: string }` applied when a request omits `scope`. |
| `fetch` | `typeof globalThis.fetch` | `globalThis.fetch` | Custom `fetch` implementation for testing or instrumentation. |

`@tulipfarm/keep-sdk` does not read environment variables automatically; pass `process.env.KEEP_ENDPOINT` and `process.env.KEEP_TOKEN` explicitly when constructing `KeepClient`.

Use `keep.forScope({ user, project })` to derive a scoped client sharing the same `endpoint`, `token`, `timeoutMs`, and `fetch`.

## API Reference

### `KeepClient`

| Method | Signature | Description |
| --- | --- | --- |
| `forScope` | `(scope: Scope) => KeepClient` | Returns a new client with `defaultScope` set to `scope`. |
| `health` | `() => Promise<HealthInfo>` | `GET /v1/health` (unauthenticated). |
| `live` | `() => Promise<HealthInfo>` | `GET /v1/health/live` (unauthenticated). |
| `ready` | `() => Promise<HealthInfo>` | `GET /v1/health/ready` (unauthenticated). |
| `tools` | `() => Promise<ToolDescriptor[]>` | `GET /v1/tools` (authenticated). Lists available server tools and input schemas. |
| `deleteScope` | `(req: ScopeDeleteRequest) => Promise<ScopeDeleteResult>` | Permanently erase one user and project, or every project of a user with `all_projects`. `confirm` must repeat the scope, such as `user:alex/project:demo` or `user:alex`. Needs an administrator token when the server uses tokens. |
| `getJson` | `<T>(path: string, withAuth?: boolean) => Promise<T>` | Low-level authenticated or unauthenticated `GET` request. |
| `postJson` | `<T>(path: string, body: Record<string, unknown>) => Promise<T>` | Low-level authenticated `POST` request with `defaultScope` injection. |

Properties: `keep.endpoint`, `keep.memory` (`MemoryClient`), `keep.knowledge` (`KnowledgeClient`).

### `MemoryClient` (`keep.memory`)

| Method | Request | Response | Description |
| --- | --- | --- | --- |
| `context` | `MemoryContextRequest` (optional) | `Promise<MemoryContext>` | Assemble standing memory context within `budget_tokens` (`query`, `referenced_paths`, `include_knowledge`, `include_personal`). |
| `list` | `MemoryListRequest` (optional) | `Promise<MemoryList>` | List files (`category`, `include_trashed`, `after`, `limit`). |
| `read` | `MemoryReadRequest` | `Promise<MemoryFile>` | Read by `path` or `memory_id`, optionally at `revision_id` or with `include_entries`. |
| `write` | `MemoryWriteRequest` | `Promise<WriteOutcome>` | Write full `text` or apply a targeted `edit` (`str_replace` or `insert`), with `expected_revision_id`, `merge`, `description`, and `idempotency_key`. |
| `updateMetadata` | `MemoryUpdateMetadataRequest` | `Promise<MetadataOutcome>` | Update `description` or `display_name` with compare-and-swap (`expected_revision_id`). |
| `history` | `MemoryHistoryRequest` | `Promise<MemoryHistory>` | List revisions for a file by `path` or `memory_id`. |
| `undo` | `MemoryUndoRequest` | `Promise<WriteOutcome>` | Revert to the previous revision or `target_revision_id` using `expected_revision_id`. |
| `delete` | `MemoryDeleteRequest` | `Promise<WriteOutcome>` | Move a file to trash using `expected_revision_id`. |
| `restore` | `MemoryRestoreRequest` | `Promise<WriteOutcome>` | Restore a trashed file by `path` or `memory_id`. |
| `forget` | `MemoryForgetRequest` | `Promise<MemoryForgetResult>` | Permanently erase a file, `entry_id`, or exact `text` across revisions and trash. |
| `addEntry` | `MemoryEntryAddRequest` | `Promise<MemoryEntryAddResult>` | Add one entry to a file, with optional `kind`, `fields`, `sources`, `expires_at`, `keep_newest`, `description` and `idempotency_key`. An entry that says the same thing is merged instead of repeated. |
| `listEntries` | `MemoryEntryListRequest` | `Promise<MemoryEntryList>` | List a file's entries, newest first (`kind`, `include_expired`). |
| `updateEntry` | `MemoryEntryUpdateRequest` | `Promise<MemoryEntryUpdateResult>` | Change one entry by `entry_id`. An empty `kind` or `expires_at` removes it. |
| `removeEntries` | `MemoryEntryRemoveRequest` | `Promise<MemoryEntryRemoveResult>` | Remove up to 128 entries by `entry_ids`. |
| `export` | `MemoryExportRequest` (optional) | `Promise<MemoryExport>` | Export live memory files with SHA-256 hashes (`instruction_files`: `"refuse" \| "skip" \| "allow_marked"`). |

```ts
const written = await scoped.memory.write({
  path: "/topics/deploy.md",
  text: "# Deploy\n\nUse blue-green rollouts.\n",
  description: "Deployment conventions",
});

await scoped.memory.write({
  path: "/topics/deploy.md",
  expected_revision_id: written.revisionId,
  merge: true,
  edit: {
    command: "str_replace",
    old: "blue-green",
    new: "canary",
  },
});

const ctx = await scoped.memory.context({
  query: "deployment strategy",
  budget_tokens: 4096,
});
```

Save one preference or fact as an entry, so later calls can find, change or remove just that one:

```ts
const { entry } = await scoped.memory.addEntry({
  path: "/topics/deploy.md",
  text: "Deploy on weekday mornings only.",
  kind: "rule",
  sources: ["standup-2026-04-01"],
});

await scoped.memory.updateEntry({
  path: "/topics/deploy.md",
  entry_id: entry.entryId,
  text: "Deploy on Tuesday and Thursday mornings only.",
});
```

### `KnowledgeClient` (`keep.knowledge`)

| Method | Request | Response | Description |
| --- | --- | --- | --- |
| `ingest` | `KnowledgeIngestRequest` | `Promise<KnowledgeIngestResult>` | Ingest document `text` or conversation `episodes` with `source_id`, `title`, `collection`, `kind`, `occurred_at`, `metadata`, `replace`, `priority` (`"interactive"` or `"bulk"`). |
| `ingestBatch` | `KnowledgeIngestBatchRequest` | `Promise<KnowledgeIngestBatchResult>` | Import up to `INGEST_BATCH_LIMIT` (`1000`) documents. Send more with the same `operation_id`, and `final: true` on the last call. |
| `operation` | `KnowledgeOperationRequest` | `Promise<KnowledgeOperation>` | Follow an import: its state, counts and documents (`state`, `after`, `limit`). |
| `context` | `KnowledgeContextRequest` | `Promise<KnowledgeContext>` | Build ready-to-use text for a prompt with its sources, or `status: "nothing_relevant"` (`budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`, `include`). |
| `search` | `KnowledgeSearchRequest` | `Promise<KnowledgeSearchResult>` | Hybrid search with `query`, `limit`, `budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`. |
| `fetch` | `KnowledgeFetchRequest` | `Promise<Record<string, unknown>>` | Fetch full evidence for a `chunk_...` or `fact_...` `id`. |
| `cite` | `KnowledgeCiteRequest` | `Promise<KnowledgeCitations>` | Resolve stable citations for an `id` (`chunk_...`, `fact_...`, or `ev_...`). |
| `index` | `KnowledgeIndexRequest` (optional) | `Promise<Record<string, unknown>>` | Browse the book index (`level` 0/1/2, `collection`, `prefix`, `cursor`, `budget_tokens`, `source_ids`, `collections`). |
| `traverse` | `KnowledgeTraverseRequest` | `Promise<Record<string, unknown>>` | Traverse the knowledge graph around `start` (`depth`, `fanout`, `as_of`, `valid_at`, `source_ids`, `collections`). |
| `status` | `KnowledgeStatusRequest` (optional) | `Promise<KnowledgeStatus>` | Check background enrichment job status. |
| `summarize` | `KnowledgeSummarizeRequest` | `Promise<KnowledgeSummary>` | Summarize an ingested `source_id`, raw `text`, or `episodes`. |
| `forgetSource` | `KnowledgeForgetSourceRequest` | `Promise<KnowledgeForgetSourceResult>` | Permanently erase one `source_id` and derived data. |
| `forgetSources` | `KnowledgeForgetSourcesRequest` | `Promise<KnowledgeForgetSourcesResult>` | Permanently erase up to `FORGET_SOURCES_LIMIT` (`1000`) sources in one call. |
| `rebuildProjection` | `KnowledgeRebuildProjectionRequest` (optional) | `Promise<KnowledgeRebuildResult>` | Re-project all chunks and facts in the scope into the vector index. |

Exported constants: `FORGET_SOURCES_LIMIT` (`1000`), `INGEST_BATCH_LIMIT` (`1000`), `SEARCH_SOURCE_LIMIT` (`20000`, the most `source_ids` for `search` and `context`), `SOURCE_ALLOWLIST_LIMIT` (`1000`, for the other calls).

`deleteScope`, the entry methods, `ingestBatch`, `operation`, `context`, `priority` and the `SEARCH_SOURCE_LIMIT` need Keep 0.4.0 or later.

```ts
await scoped.knowledge.ingest({
  source_id: "standup-2026-04-01",
  collection: "meetings",
  kind: "conversation",
  episodes: [
    { speaker: "Alex", text: "We cut p99 latency to 40ms.", occurred_at: "2026-04-01T09:00:00Z" },
  ],
});

const search = await scoped.knowledge.search({
  query: "p99 latency",
  collections: ["meetings"],
  budget_tokens: 1500,
});

if (search.hits[0]) {
  const citations = await scoped.knowledge.cite({ id: search.hits[0].item.id });
  console.log(citations.citations);
}
```

Import many documents and wait until they can be searched:

```ts
const { operationId } = await scoped.knowledge.ingestBatch({
  idempotency_key: "handbook-2026-04",
  documents: [
    { source_id: "handbook-travel", text: "Book trains two weeks ahead." },
    { source_id: "handbook-leave", text: "Ask for leave a month ahead." },
  ],
  final: true,
});

let operation = await scoped.knowledge.operation({ operation_id: operationId });
while (operation.state !== "complete") {
  await new Promise((resolve) => setTimeout(resolve, 1000));
  operation = await scoped.knowledge.operation({ operation_id: operationId });
}

const context = await scoped.knowledge.context({ query: "How early do I book a train?" });
if (context.status === "ok") {
  console.log(context.text, context.sources);
}
```

## Error handling

All API and transport failures throw `KeepError`:

- `err.status`: HTTP status code (when available)
- `err.code`: one of `ERROR_CODES` (`"invalid"`, `"unauthorized"`, `"permission_denied"`, `"not_found"`, `"conflict"`, `"payload_too_large"`, `"limit_exceeded"`, `"budget_exceeded"`, `"unavailable"`, `"internal"`) or `"unknown"`
- `err.reason`: optional server-provided error reason
- `err.details`: optional structured error payload
- `err.unavailableReason`: `"timeout" | "unreachable" | "not_ready" | "invalid_response"` for transport/availability errors
- `err.isNotFound`, `err.isConflict`, `err.isRetryable`: convenience getters
- `err.conflictHead()`: returns `{ revisionId, version }` on `"conflict"` errors when present

```ts
import { KeepError } from "@tulipfarm/keep-sdk";

try {
  await scoped.memory.write({
    path: "/topics/deploy.md",
    text: "# Updated\n",
    expected_revision_id: staleRevisionId,
  });
} catch (err) {
  if (err instanceof KeepError && err.isConflict) {
    const current = err.conflictHead();
    console.error("Write conflict; current revision:", current?.revisionId);
  } else if (err instanceof KeepError && err.isRetryable) {
    console.error("Transient failure:", err.unavailableReason ?? err.code);
  } else {
    throw err;
  }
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
