# Keep — Agent Guide

`CLAUDE.md` symlinks `AGENTS.md` — always edit `AGENTS.md`.

Open-source Rust Memory and Knowledge server (`keep serve` / MCP) with Postgres + Qdrant adapters, benchmark harness, and Rust/TypeScript/Python SDKs. Design docs live in `docs/memory.md`, `docs/knowledge.md`, `docs/server.md`, and `docs/adr/`.

## Architectural Invariants

- **Byte-exact Memory round-trip:** Memory text must round-trip byte for byte, and Markdown edits must never drop protected lineage. Every ledger implementation must pass `keep_memory::conformance::run`.
- **No silent errors or imputation:** errors and unavailable answers are explicit states in artifacts — never drop, silently retry, or impute them.
- **Dispatch guard & benchmark integrity:** never weaken the dispatch guard (remote calls require the manifest field, CLI flag, pinned models, and non-zero caps). Changing a manifest after seeing results requires a new manifest version.
- **Offline tests only:** tests never download models/data or call real LLMs; use `fixtures/` (invented people/projects only) and mock providers. Server tests force `KEEP_EMBEDDER=hash` and a data dir under `target/`.
- **Strict OSS & data hygiene:** never commit `data/`, `results/`, real conversations, credentials, or internal links.
- **Content-free telemetry:** metric labels and span attributes come only from closed sets in the code, never from a user, project, source, path, query or stored text (`docs/adr/0006-content-free-telemetry.md`).
- **No code comments:** `python3 scripts/check-comments.py` (`scripts/comment-ratchet.json`) bans non-directive comments across `.rs`, `.sh`, `.py`, `.ts`, `.js`, `.mjs` (including `///`, `//!`, `//`, `/* ... */`). Keep only shebangs, compiler/linter directives, and `#[schemars(description = ...)]` / `#[arg(help = ...)]` / `#[command(about = ...)]` runtime metadata. Record architectural decisions in `docs/adr/`.

## Repository Layout

```
crates/
  keep-core/        Domain types (no I/O)
  keep-providers/   Model, embedding & tokenizer traits, mocks, OpenAI-compatible client, budgets
  keep-store/       Index contracts & in-memory implementations
  keep-postgres/    Postgres storage adapter
  keep-qdrant/      Qdrant vector adapter
  keep-sqlite/      SQLite storage adapter: single-owner file, transactions, exact vector search
  keep-memory/      Memory primitive: codec, ops, in-memory ledger, context assembly, export/import, conformance suite
  keep-ledger/      Postgres & SQLite Memory ledgers (migrations prefixed `memory_`)
  keep-knowledge/   Knowledge primitive: ingestion, retrieval, book index, forgetting (migrations prefixed `knowledge_`)
  keep-bench/       Benchmark harness library (`src/`) & CLI (`src/main.rs`)
  keep-rs/          Standalone Rust HTTP client SDK (`keep-rs` on crates.io)
  keep-server/      `keep` binary: `Backend` (`backend.rs`) -> `KeepService` / `HttpBackend`, `mcp.rs`, `http.rs`, `auth.rs`, `recovery.rs`, `tls.rs`, `embedder.rs`, `settings.rs`, `budget.rs`, `telemetry.rs`
sdks/               TypeScript & Python client SDKs
fixtures/           Synthetic datasets & manifests for offline tests
manifests/          Templates for real-data benchmark runs
docs/               memory.md, knowledge.md, server.md, benchmarks/, adr/
scripts/            check-comments.py, release.sh, remote-profile-test.sh, compose-smoke.sh, install-test.sh, sdk-e2e.sh
```

## Commands

```sh
cargo fmt --all                                         # format (`--check` in CI)
python3 scripts/check-comments.py                       # no-comments ratchet
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p keep-server --all-targets --locked --features local-embeddings -- -D warnings
cargo test --workspace --locked                         # offline suite
cargo run -p keep-bench -- dry-run fixtures/manifests/longmemeval-mock.toml
cargo run -p keep-server -- --project demo mcp          # MCP stdio, in-memory
cargo run -p keep-server -- --project demo serve        # HTTP on 127.0.0.1:7357
cargo run -p keep-server -- --project demo mcp --server http://127.0.0.1:7357
cargo run -p keep-server -- --project demo serve --dev  # graph view on /dev/graph
(cd crates/keep-server/dev-ui && pnpm install && pnpm check && pnpm build)  # commit dist/graph.js
cargo run -p keep-server -- --storage sqlite --sqlite-path /tmp/demo.db serve  # kept in one file
```

The TypeScript and Python SDKs run against a real server with
`scripts/sdk-e2e.sh target/debug/keep`; its output and the server log go to
`target/sdk-e2e/`. A new or changed tool needs all three SDKs updated.

**Opt-in Postgres/Qdrant integration tests** (skip when env vars are unset):

```sh
docker compose --profile postgres-qdrant up -d
KEEP_TEST_POSTGRES_URL='postgres://keep:keep-local-only@127.0.0.1:15433/keep' \
KEEP_TEST_QDRANT_URL='http://127.0.0.1:16333' \
cargo test -p keep-postgres -p keep-qdrant -p keep-ledger -p keep-knowledge -p keep-bench -p keep-server
```

For TLS/remote DB testing use `scripts/remote-profile-test.sh` (ports 25433/26333); for full Docker Compose smoke testing use `scripts/compose-smoke.sh`; for `site/public/install.sh` and `uninstall.sh` use `scripts/install-test.sh target/debug/keep` (temporary home, no service). Pass `--service` or `--bundled-postgres` only on a machine without its own Keep. Release from the repo root via `pnpm release` (server/image), `pnpm release:sdk:rust`, `pnpm release:sdk:ts`, `pnpm release:sdk:python`, or `pnpm release:sdks` (all support `--dry-run` on SDKs) — never tag or edit `CHANGELOG.md` by hand.
