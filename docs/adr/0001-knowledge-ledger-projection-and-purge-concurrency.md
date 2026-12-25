# ADR 0001: Knowledge Ledger, Vector Projection, and Purge Concurrency

## Status

Accepted

## Context

Keep's Knowledge engine stores authoritative records (sources, episodes, chunks, entities, aliases, facts, and enrichment jobs) in a ledger (in-memory or Postgres) while maintaining derived dense vector projections in either pgvector (`postgres-vector`) or Qdrant (`postgres-qdrant`). Ingestion, background embedding, source replacement, and permanent forgetting (`knowledge_forget_source`) can execute concurrently, and the vector index may be temporarily unavailable.

## Decision

1. **Ledger as sole authority.** Postgres (or the in-memory ledger) is the single source of truth for records, permissions, and deletion. Vector indexes (pgvector or Qdrant) hold only derived vectors and the minimum payload needed to filter by namespace and map hits back to caller IDs, and can always be rebuilt from the ledger.
2. **Share-locking against concurrent purge/replacement.** When Postgres transactions write facts or stored chunk vectors (`crates/keep-knowledge/src/pg_ledger.rs`), they acquire row-level share locks on the cited episodes or chunks. A concurrent purge or replacement either waits for the write transaction and then deletes what it wrote, or has already removed the parent rows so nothing is stored. Content hashes catch replacements that already completed. Locks are always taken in the same order: episodes, then facts, each by ID.
   - A purge locks its episodes `FOR UPDATE` before it reads which facts they support, so it sees every fact committed before it. It then locks those facts, and the facts whose versions they caused, before deciding which have no evidence left.
   - A transaction that adds evidence to an existing fact, or cites one as the cause of a version, holds that fact `FOR KEY SHARE`. If the fact is gone, it writes nothing and the work is planned again.
   - Cascades can still lock rows outside this order, so a purge or ingest that Postgres stops as a deadlock victim runs again, up to five times.
3. **Post-embedding revalidation.** Before upserting freshly computed embeddings (`crates/keep-knowledge/src/engine.rs`), the engine rechecks the ledger: if a purge ran during embedding, those vectors are discarded; if a replacement changed an item's text or sources, it is re-embedded so a stale vector never wins.
4. **Deferred vector deletion on outage.** During a purge, if the vector index is unreachable, stale point deletions are recorded as deferred background jobs rather than failing or silently leaking vectors. Facts still supported by another surviving source are re-projected; facts kept by one source and deleted by a later one do not require re-projection.
5. **Job fencing tokens.** Every job claim carries a monotonically increasing fencing token (`crates/keep-knowledge/src/model.rs`) so a stale worker whose lease expired cannot complete or overwrite a job claimed by another worker.
6. **Book index write-generation check.** While building a book-index view, the engine checks the partition's write generation before returning; if any write occurred concurrently, it rebuilds rather than serving a view that could include newly erased data.
7. **Postgres query planner invariants.** Primary-key batch lookups use `id = ANY(ARRAY(..))` instead of `id IN (..)` so generic plans preserve index lookups rather than hash-joining a full table scan. Finished-job pruning uses a literal state predicate so the planner walks the partial index `knowledge_jobs_finished` oldest-first and stops at the limit.
8. **Qdrant projection invariants.** Qdrant searches request exact (non-HNSW) scoring for reproducible retrieval results. Composite point keys include an explicit separator so `("ab", "c")` and `("a", "bc")` never collide. Payload index creation is treated as idempotent so existing collections gain newly added tag indexes cleanly.
9. **pgvector search completeness.** Postgres filters by namespace after reading the HNSW index, so an index scan can return too few items, or none. Searches that match at most 10,000 items, or request more than that, therefore score every match exactly. Larger ones use the index with an iterative scan sized to the request, and fall back to exact scoring if it still returns too few. Large results may be approximate, so the adapter reports `exact_search: false`.

## Consequences

- Purged sources never resurface through stale vectors, in-flight embedding jobs or in-flight fact extraction.
- Vector indexes can be dropped and reconstructed via `knowledge_rebuild_projection` without data loss.
- Storage adapters remain interchangeable behind identical conformance tests.
