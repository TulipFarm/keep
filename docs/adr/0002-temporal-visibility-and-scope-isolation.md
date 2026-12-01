# ADR 0002: Temporal Validity, Visibility, Scope Isolation, and Transport Security

## Status

Accepted

## Context

Keep serves multiple users, projects, and coding agents from one daemon (`keep serve`) over HTTP and MCP, while supporting bitemporal Knowledge queries (`as_of`, `valid_at`), source allowlists, and remote managed Postgres/Qdrant deployments.

## Decision

1. **Scope boundaries.** A scope is `(user, optional project)`:
   - **Memory** allocates one tree per scope (`user/<u1>` vs `user/<u1>/project/<p1>`), so projects never see each other's files.
   - **Knowledge** allocates one corpus per user (the hard isolation boundary) with one visibility partition per scope. A project scope writes to its own partition and reads its own plus the user's personal partition; a personal scope reads and writes only the personal partition.
   - **Deletion ownership:** only the scope that wrote a source may erase it; other scopes receive `not_found`.
2. **Temporal windows and aliases.**
   - A single statement may hold across multiple disjoint validity windows (for example, moving away and moving back); each window is stored as its own fact.
   - Entity aliases are recorded per source, not per episode, and persist as long as any episode of that source remains.
3. **Allowlist and visibility-first retrieval.**
   - Under a source allowlist (`source_ids` / `collections`), entities exist only through allowed sources—either an alias they state or a fact they support—and graph traversal exposes only entities connected by allowed facts.
   - Hybrid vector retrieval over-fetches by the number of invisible items so post-filtering cannot empty the candidate pool.
4. **Token authentication.** Bearer tokens are never stored in plaintext. Only SHA-256 hashes are persisted, and presented tokens are hashed and compared against every entry in constant time (`crates/keep-server/src/auth.rs`).
5. **Centralized Postgres TLS policy.** Every Keep crate connects to Postgres through `keep_postgres::connect` (`crates/keep-postgres/src/connect.rs`):
   - `sslmode=disable` is plaintext (intended only for private networks such as Compose).
   - `sslmode=prefer` (and the default when `sslmode` is omitted) allows plaintext fallback only for loopback hosts and Unix sockets; for all remote hosts it upgrades to `require`.
   - Whenever TLS is used, both the server certificate and hostname are verified (stricter than libpq's `require`), using Mozilla roots plus any configured `sslrootcert`.
6. **Atomic receipt-key initialization.** Persisted receipt keys (`crates/keep-server/src/settings.rs`) are published via hard link so concurrent server startups fail cleanly instead of overwriting an existing key.
7. **MCP tool error semantics.** Tool failures in `crates/keep-server/src/mcp.rs` return structured tool error results that the model can inspect and act on, rather than JSON-RPC protocol errors.

## Consequences

- Cross-project and cross-user isolation holds consistently across both Memory and Knowledge.
- Remote Postgres connections cannot be silently downgraded to plaintext or skip certificate verification.
- Coding agents receive actionable structured errors over MCP without breaking the transport session.
