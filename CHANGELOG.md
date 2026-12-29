# Changelog

All notable changes to Keep. Versions follow [Semantic Versioning](https://semver.org), and each release is
published as `ghcr.io/tulipfarm/keep:<version>`.

## [0.5.1](https://github.com/TulipFarm/keep/releases/tag/v0.5.1) - 2026-12-29

### Performance

- **knowledge:** Give mid-size namespaces their own vector index and cancel dropped searches ([#60](https://github.com/TulipFarm/keep/pull/60))

## [0.5.0](https://github.com/TulipFarm/keep/releases/tag/v0.5.0) - 2026-12-29

### Performance

- **knowledge:** Check for pending jobs without counting every job ([#58](https://github.com/TulipFarm/keep/pull/58))
- **knowledge:** Stop counting the backlog after every ingest ([#59](https://github.com/TulipFarm/keep/pull/59))

### Other changes

- Graph dev mode and a Harry Potter demo graph on the home page ([#15](https://github.com/TulipFarm/keep/pull/15))

## [0.4.0](https://github.com/TulipFarm/keep/releases/tag/v0.4.0) - 2026-12-26

### Features

- Erase a whole scope with scope_delete ([#43](https://github.com/TulipFarm/keep/pull/43))
- Add content-free metrics and OpenTelemetry export ([#41](https://github.com/TulipFarm/keep/pull/41))
- **server:** Accept up to 20,000 source ids in knowledge_search ([#45](https://github.com/TulipFarm/keep/pull/45))
- **mcp:** Start a stopped local Keep, and add keep_init ([#46](https://github.com/TulipFarm/keep/pull/46))
- Run interactive work before bulk imports ([#47](https://github.com/TulipFarm/keep/pull/47))
- Import documents in bulk as one operation ([#48](https://github.com/TulipFarm/keep/pull/48))
- Keep a source's summary and reuse it until the source changes ([#49](https://github.com/TulipFarm/keep/pull/49))
- Build cited context for a question ([#52](https://github.com/TulipFarm/keep/pull/52))
- Save one memory at a time, with a kind, sources and an expiry ([#53](https://github.com/TulipFarm/keep/pull/53))
- Keep everything in one SQLite file ([#54](https://github.com/TulipFarm/keep/pull/54))
- Add keep doctor and keep backup ([#55](https://github.com/TulipFarm/keep/pull/55))
- Install Keep without Docker or Rust ([#56](https://github.com/TulipFarm/keep/pull/56))
- **sdk:** Cover the 0.4.0 tools in Rust, TypeScript and Python ([#57](https://github.com/TulipFarm/keep/pull/57))

### Bug fixes

- **knowledge:** Index an item once when several jobs name it ([#39](https://github.com/TulipFarm/keep/pull/39))
- **postgres:** Return every requested vector match ([#40](https://github.com/TulipFarm/keep/pull/40))
- **knowledge:** Erase facts whose source is forgotten mid-extraction ([#42](https://github.com/TulipFarm/keep/pull/42))
- **deploy:** Stop a timed-out health check from restarting Postgres ([#44](https://github.com/TulipFarm/keep/pull/44))
- Keep the batch limit when claiming jobs ([#51](https://github.com/TulipFarm/keep/pull/51))

### Performance

- Find entities by name through the indexes ([#50](https://github.com/TulipFarm/keep/pull/50))

### Other changes

- License Keep and its SDKs under MIT ([#37](https://github.com/TulipFarm/keep/pull/37))
- Reword sample text ([#38](https://github.com/TulipFarm/keep/pull/38))

## [0.3.2](https://github.com/TulipFarm/keep/releases/tag/v0.3.2) - 2026-12-15

### Features

- **sdk:** Bring TypeScript SDK to parity with keep-rs ([#31](https://github.com/TulipFarm/keep/pull/31))

### Bug fixes

- **server:** Default to ledger lexical search on Postgres storage ([#36](https://github.com/TulipFarm/keep/pull/36))

### Documentation

- Rewrite AGENTS.md into concise hub with workspace map ([#32](https://github.com/TulipFarm/keep/pull/32))
- Add TulipFarm footer banner and full SDK READMEs ([#35](https://github.com/TulipFarm/keep/pull/35))

### Other changes

- Strip code comments ([#29](https://github.com/TulipFarm/keep/pull/29))
- **site:** Migrate astro.config.mjs to TypeScript ([#30](https://github.com/TulipFarm/keep/pull/30))
- **sdk:** Use pnpm for TypeScript SDK ([#33](https://github.com/TulipFarm/keep/pull/33))
- Add root pnpm release scripts for server and SDKs ([#34](https://github.com/TulipFarm/keep/pull/34))

## [0.3.1](https://github.com/TulipFarm/keep/releases/tag/v0.3.1) - 2026-12-01

### Bug fixes

- Avoid DDL in vector readiness probe ([#27](https://github.com/TulipFarm/keep/pull/27))

## [0.3.0](https://github.com/TulipFarm/keep/releases/tag/v0.3.0) - 2026-12-01

### Features

- **keep-rs:** Add standalone Rust HTTP client SDK ([#23](https://github.com/TulipFarm/keep/pull/23))
- Postgres pooling, server retrieval parity, OpenAI embedder, auto-curate, and TS/Python SDKs ([#25](https://github.com/TulipFarm/keep/pull/25))

### Documentation

- Add CLAUDE.md symlink to AGENTS.md ([#22](https://github.com/TulipFarm/keep/pull/22))
- Add CLAUDE.md symlink to AGENTS.md ([#22](https://github.com/TulipFarm/keep/pull/22))

### Other changes

- Ban non-directive code comments and add ADR + ratchet check ([#24](https://github.com/TulipFarm/keep/pull/24))
- Harden pgvector indexing, entity vector cache, retrieval, and auto-curate ([#26](https://github.com/TulipFarm/keep/pull/26))

## [0.2.0](https://github.com/TulipFarm/keep/releases/tag/v0.2.0) - 2026-11-28

### Features

- **install:** Agentic setup, auto-ports, background service, uninstall and landing page ([#16](https://github.com/TulipFarm/keep/pull/16))
- **install:** Add agentic uninstall.md prompt and link from site ([#17](https://github.com/TulipFarm/keep/pull/17))
- **site:** Redesign landing page with interactive timeline and animated diagrams ([#19](https://github.com/TulipFarm/keep/pull/19))
- **knowledge:** Forget many sources in one pass ([#20](https://github.com/TulipFarm/keep/pull/20))

### Performance

- **knowledge:** Prune finished jobs and index unfinished ones ([#18](https://github.com/TulipFarm/keep/pull/18))

### Documentation

- **site:** Align landing page copy with model extraction, releases, and batch forgetting ([#21](https://github.com/TulipFarm/keep/pull/21))

## [0.1.1](https://github.com/TulipFarm/keep/releases/tag/v0.1.1) - 2026-11-26

### Performance

- Bound ingest work, reuse stored vectors and cap ONNX CPU ([#14](https://github.com/TulipFarm/keep/pull/14))

### Documentation

- **readme:** Add release and container badges, point to releases ([#13](https://github.com/TulipFarm/keep/pull/13))

## [0.1.0](https://github.com/TulipFarm/keep/releases/tag/v0.1.0) - 2026-11-25

### Features

- Host integration: source allowlists, revisions, model extraction, image release ([#2](https://github.com/TulipFarm/keep/pull/2))
- **memory:** Place /you/<slug>.md files in the You category ([#5](https://github.com/TulipFarm/keep/pull/5))

### Bug fixes

- **knowledge:** Keep readiness answering during a long source purge ([#7](https://github.com/TulipFarm/keep/pull/7))
- **release:** Match the exact repository remote ([#12](https://github.com/TulipFarm/keep/pull/12))

### Performance

- **knowledge:** Skip finished jobs when counting on ingest ([#4](https://github.com/TulipFarm/keep/pull/4))
- Budget ingest jobs, cache local embeddings, clamp ONNX threads ([#9](https://github.com/TulipFarm/keep/pull/9))

### Documentation

- Make agent install via install.md the primary install path ([#6](https://github.com/TulipFarm/keep/pull/6))

### Build and CI

- Release semver versions with scripts/release.sh ([#11](https://github.com/TulipFarm/keep/pull/11))

### Dependencies

- Upgrade all dependencies ([#10](https://github.com/TulipFarm/keep/pull/10))

### Other changes

- Open-source memory and knowledge for AI agents
- Add the Keep landing page ([#1](https://github.com/TulipFarm/keep/pull/1))
- Add banner, badges and project links ([#3](https://github.com/TulipFarm/keep/pull/3))
- **rust:** Upgrade to Rust 1.100.0 ([#8](https://github.com/TulipFarm/keep/pull/8))

