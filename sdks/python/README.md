# keep-sdk

Synchronous and asynchronous Python HTTP client SDK for [Keep](https://github.com/TulipFarm/keep) (`keep serve`).

## Requirements

- Python `>=3.10`
- `httpx>=0.27` (installed automatically; `KeepClient` also falls back to stdlib `urllib` if `httpx` is not installed, while `AsyncKeepClient` requires `httpx`)
- A running `keep serve` instance

## Install

```sh
pip install keep-sdk
```

```sh
uv add keep-sdk
```

## Quick start

### Synchronous

```python
import os
from keep_sdk import KeepClient

with KeepClient(
    endpoint=os.environ.get("KEEP_ENDPOINT", "http://127.0.0.1:7357"),
    token=os.environ.get("KEEP_TOKEN"),
) as keep:
    scoped = keep.for_scope({"user": "alex", "project": "demo"})

    scoped.memory.write(
        path="/you/profile.md",
        text="# Alex\n\nPrefers concise answers.\n",
    )
    file = scoped.memory.read(path="/you/profile.md")
    print(file["text"])

    scoped.knowledge.ingest(
        source_id="notes-1",
        title="Project notes",
        collection="docs",
        text="Alex works on Keep in Lisbon.",
        replace=True,
    )
    results = scoped.knowledge.search(
        query="Where does Alex work?",
        budget_tokens=2000,
        limit=5,
    )
    print(results["hits"])
```

### Asynchronous

```python
import asyncio
import os
from keep_sdk import AsyncKeepClient


async def main() -> None:
    async with AsyncKeepClient(
        endpoint=os.environ.get("KEEP_ENDPOINT", "http://127.0.0.1:7357"),
        token=os.environ.get("KEEP_TOKEN"),
    ) as keep:
        scoped = keep.for_scope({"user": "alex", "project": "demo"})
        results = await scoped.knowledge.search(query="Where does Alex work?")
        print(results["hits"])


asyncio.run(main())
```

## Configuration

`KeepClient(endpoint, *, token=None, timeout=60.0, default_scope=None, transport=None)` and `AsyncKeepClient(endpoint, *, token=None, timeout=60.0, default_scope=None)` accept:

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `endpoint` | `str` | required | HTTP(S) origin of `keep serve` (no credentials, query, fragment, or path). |
| `token` | `str \| None` | `None` | Optional Bearer token sent in `Authorization: Bearer <token>`. |
| `timeout` | `float` | `60.0` | Request timeout in seconds. |
| `default_scope` | `dict[str, Any] \| None` | `None` | Default scope (for example `{"user": "alex", "project": "demo"}`) injected when a request omits `scope`. |
| `transport` | `SyncTransport \| None` | `None` | (`KeepClient` only) Custom callable `(method, url, headers, body, timeout) -> (status, text)` for testing. |

`keep-sdk` does not read environment variables automatically; pass `os.environ.get("KEEP_ENDPOINT")` and `os.environ.get("KEEP_TOKEN")` explicitly.

Both clients support context managers (`with` / `async with`) as well as explicit `close()` / `await aclose()`.

## API Reference

### `KeepClient` / `AsyncKeepClient`

All methods below are synchronous on `KeepClient` and `async` on `AsyncKeepClient` (except `for_scope`, which is synchronous on both).

| Method | Return type | Description |
| --- | --- | --- |
| `for_scope(scope)` | `KeepClient` / `AsyncKeepClient` | Returns a new client bound to `default_scope=scope`. |
| `health()` | `dict[str, Any]` | `GET /v1/health`. |
| `live()` | `dict[str, Any]` | `GET /v1/health/live`. |
| `ready()` | `dict[str, Any]` | `GET /v1/health/ready`. |
| `tools()` | `list[dict[str, Any]]` | `GET /v1/tools`. Lists server tools and schemas. |
| `delete_scope(**kwargs)` | `dict[str, Any]` | Permanently erase one user and project (`scope`), or every project of a user (`all_projects=True`). `confirm` must repeat the scope, such as `user:alex/project:demo` or `user:alex`. Needs an administrator token when the server uses tokens. |
| `get_json(path)` | `Any` | Low-level `GET` request. |
| `post_json(path, body)` | `Any` | Low-level `POST` request (`None` values are omitted and `default_scope` is injected when `scope` is absent). |
| `close()` / `aclose()` | `None` | Close the underlying `httpx` client. |

Attributes: `keep.endpoint`, `keep.memory`, `keep.knowledge`.

### Memory (`keep.memory`)

All methods accept keyword arguments matching the Keep HTTP API fields (`None` values are stripped before sending) and return the decoded JSON `dict[str, Any]`.

| Method | Common keyword arguments | Description |
| --- | --- | --- |
| `context(**kwargs)` | `budget_tokens`, `query`, `referenced_paths`, `include_knowledge`, `include_personal`, `scope` | Assemble standing memory context within a token budget. |
| `list(**kwargs)` | `category`, `include_trashed`, `after`, `limit`, `scope` | List memory files and directory tree. |
| `read(**kwargs)` | `path` or `memory_id`, `revision_id`, `include_entries`, `scope` | Read a file at head or a past `revision_id`. |
| `write(**kwargs)` | `path`, `text` or `edit`, `description`, `expected_revision_id`, `merge`, `idempotency_key`, `scope` | Create or update a memory file with compare-and-swap or targeted edits. |
| `update_metadata(**kwargs)` | `path` or `memory_id`, `expected_revision_id`, `description`, `display_name`, `scope` | Update file metadata with compare-and-swap. |
| `history(**kwargs)` | `path` or `memory_id`, `scope` | List revisions newest first. |
| `undo(**kwargs)` | `path` or `memory_id`, `expected_revision_id`, `target_revision_id`, `scope` | Revert to a previous revision. |
| `delete(**kwargs)` | `path` or `memory_id`, `expected_revision_id`, `scope` | Move a file to trash. |
| `restore(**kwargs)` | `path` or `memory_id`, `scope` | Restore a trashed file. |
| `forget(**kwargs)` | `path` or `memory_id`, `entry_id`, `text`, `scope` | Permanently erase a file, entry, or exact text across revisions and trash. |
| `add_entry(**kwargs)` | `path` or `memory_id`, `text`, `kind`, `fields`, `sources`, `expires_at`, `keep_newest`, `description`, `idempotency_key`, `scope` | Add one entry to a file. An entry that says the same thing is merged instead of repeated. |
| `list_entries(**kwargs)` | `path` or `memory_id`, `kind`, `include_expired`, `scope` | List a file's entries, newest first. |
| `update_entry(**kwargs)` | `path` or `memory_id`, `entry_id`, `text`, `kind`, `fields`, `sources`, `expires_at`, `expected_revision_id`, `scope` | Change one entry. An empty `kind` or `expires_at` removes it. |
| `remove_entries(**kwargs)` | `path` or `memory_id`, `entry_ids`, `expected_revision_id`, `scope` | Remove up to 128 entries. |
| `export(**kwargs)` | `instruction_files` (`"refuse"`, `"skip"`, `"allow_marked"`), `scope` | Export live memory files with SHA-256 hashes. |

```python
written = scoped.memory.write(
    path="/topics/deploy.md",
    text="# Deploy\n\nUse blue-green rollouts.\n",
    description="Deployment conventions",
)

scoped.memory.write(
    path="/topics/deploy.md",
    expected_revision_id=written["revisionId"],
    merge=True,
    edit={
        "command": "str_replace",
        "old": "blue-green",
        "new": "canary",
    },
)

ctx = scoped.memory.context(query="deployment strategy", budget_tokens=4096)
```

### Knowledge (`keep.knowledge`)

All methods accept keyword arguments matching the Keep HTTP API fields and return the decoded JSON `dict[str, Any]`.

| Method | Common keyword arguments | Description |
| --- | --- | --- |
| `ingest(**kwargs)` | `source_id`, `title`, `collection`, `kind`, `text`, `occurred_at`, `episodes`, `metadata`, `replace`, `priority` (`"interactive"` or `"bulk"`), `scope` | Ingest a document or conversation episodes. |
| `ingest_batch(**kwargs)` | `documents`, `idempotency_key` or `operation_id`, `final`, `scope` | Import up to 1,000 documents. Send more with the same `operation_id`, and `final=True` on the last call. |
| `operation(**kwargs)` | `operation_id`, `state`, `after`, `limit`, `scope` | Follow an import: its state, counts and documents. |
| `context(**kwargs)` | `query`, `budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`, `include`, `scope` | Build ready-to-use text for a prompt with its sources, or `status` `"nothing_relevant"`. |
| `search(**kwargs)` | `query`, `limit`, `budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`, `scope` | Hybrid search with optional bi-temporal and source filters. |
| `fetch(**kwargs)` | `id`, `budget_tokens`, `as_of`, `valid_at`, `source_ids`, `collections`, `scope` | Fetch full evidence for a `chunk_...` or `fact_...` id. |
| `cite(**kwargs)` | `id`, `source_ids`, `collections`, `scope` | Resolve stable citations for a hit or evidence id. |
| `index(**kwargs)` | `level`, `collection`, `prefix`, `cursor`, `budget_tokens`, `source_ids`, `collections`, `scope` | Browse the Knowledge book index (levels 0, 1, 2). |
| `traverse(**kwargs)` | `start`, `depth`, `fanout`, `as_of`, `valid_at`, `source_ids`, `collections`, `scope` | Traverse the knowledge graph around an entity. |
| `status(**kwargs)` | `scope` | Inspect background enrichment job status. |
| `summarize(**kwargs)` | `source_id`, `text`, `episodes`, `source_ids`, `collections`, `scope` | Summarize a source, raw text, or episodes. |
| `forget_source(**kwargs)` | `source_id`, `scope` | Permanently erase one ingested source and derived data. |
| `forget_sources(**kwargs)` | `source_ids`, `scope` | Permanently erase up to 1,000 sources in one call. |
| `rebuild_projection(**kwargs)` | `scope` | Re-project chunks and facts in the scope into the vector index. |

Exported constants: `FORGET_SOURCES_LIMIT` (`1000`), `INGEST_BATCH_LIMIT` (`1000`), `SEARCH_SOURCE_LIMIT` (`20000`, the most `source_ids` for `search` and `context`), `SOURCE_ALLOWLIST_LIMIT` (`1000`, for the other calls).

`delete_scope`, the entry methods, `ingest_batch`, `operation`, `context`, `priority` and the `SEARCH_SOURCE_LIMIT` need Keep 0.4.0 or later.

```python
scoped.knowledge.ingest(
    source_id="standup-2026-04-01",
    collection="meetings",
    kind="conversation",
    episodes=[
        {
            "speaker": "Alex",
            "text": "We cut p99 latency to 40ms.",
            "occurred_at": "2026-04-01T09:00:00Z",
        }
    ],
)

search = scoped.knowledge.search(
    query="p99 latency",
    collections=["meetings"],
    budget_tokens=1500,
)

if search["hits"]:
    citations = scoped.knowledge.cite(id=search["hits"][0]["item"]["id"])
    print(citations["citations"])
```

Import many documents and wait until they can be searched:

```python
import time

started = scoped.knowledge.ingest_batch(
    idempotency_key="handbook-2026-04",
    documents=[
        {"source_id": "handbook-travel", "text": "Book trains two weeks ahead."},
        {"source_id": "handbook-leave", "text": "Ask for leave a month ahead."},
    ],
    final=True,
)
while (
    scoped.knowledge.operation(operation_id=started["operationId"])["state"] != "complete"
):
    time.sleep(1)

context = scoped.knowledge.context(query="How early do I book a train?")
if context["status"] == "ok":
    print(context["text"], context["sources"])
```

## Error handling

All API and transport errors raise `KeepError`:

- `err.status`: HTTP status code (`int | None`)
- `err.code`: `ErrorCode | None` (`INVALID`, `UNAUTHORIZED`, `PERMISSION_DENIED`, `NOT_FOUND`, `CONFLICT`, `PAYLOAD_TOO_LARGE`, `LIMIT_EXCEEDED`, `BUDGET_EXCEEDED`, `UNAVAILABLE`, `INTERNAL`, `UNKNOWN`)
- `err.reason`: optional server error reason (`str | None`)
- `err.details`: optional structured error payload
- `err.unavailable_reason`: `UnavailableReason | None` (`TIMEOUT`, `UNREACHABLE`, `NOT_READY`, `INVALID_RESPONSE`)
- `err.is_retryable`: `True` when `err.code == ErrorCode.UNAVAILABLE` or `err.unavailable_reason is not None`

```python
from keep_sdk import ErrorCode, KeepError

try:
    scoped.memory.write(
        path="/topics/deploy.md",
        text="# Updated\n",
        expected_revision_id=stale_revision_id,
    )
except KeepError as err:
    if err.code == ErrorCode.CONFLICT:
        current = (err.details or {}).get("current", {})
        print("Write conflict; current revision:", current.get("revisionId"))
    elif err.is_retryable:
        print("Transient failure:", err.unavailable_reason or err.code)
    else:
        raise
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
