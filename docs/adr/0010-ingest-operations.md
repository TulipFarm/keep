# ADR 0010: Bulk Imports as Operations

## Status

Accepted

## Context

A first sync sends thousands of documents. With one `knowledge_ingest` per document, the caller had to keep its own list of what was stored, guess what to send again after a crash, and poll job counts for the whole scope to learn when indexing ended. A document that failed was visible only as a number.

## Decision

1. **An operation groups the documents of one import and stores a result for each.** `knowledge_ingest_batch` adds documents and `knowledge_operation` reads them back. The caller may choose an `idempotency_key`, so a call whose answer was lost can be sent again without knowing the operation id. Only a digest of the key is kept.
2. **Each document commits alone, together with its result.** One bad document does not undo the others, and after a crash every document is either stored with a result or has neither.
3. **A result holds a digest of the document, not its text.** The same document sent again returns the stored result. A changed document, or one that failed before it was stored, is tried again.
4. **Only a problem with the document itself marks it `failed`.** When storage is down, the call fails and the same call can be repeated.
5. **The caller says when the import ends**, with `final`. Without it, an import that paused would look complete.
6. **`indexed` is worked out when the operation is read.** A stored document is indexed once none of its jobs are open. Updating the operation on every finished job would make all workers wait for one row.
7. **When a job gives up, its document is marked `failed` in the same transaction**, so an operation never becomes `complete` while hiding an indexing failure. The model's own error is not copied, because it can contain document text.
8. **Forgetting a source removes its results** from every operation in that scope, including results of documents that were never stored. Erasing a scope removes its operations.
9. **Text the database can never store is `invalid`, not `unavailable`.** Postgres refuses NUL characters. Reported as retryable, one such document would stop an import for ever.

## Consequences

- Operations are deleted 30 days after their last change by default. After that, a repeated `idempotency_key` starts a new operation, and documents already stored come back `unchanged`.
- A document that is `indexed` stays so in the operation, even if a later `knowledge_ingest` replaces it. The operation reports the import, not the current state of the source.
- Locks are taken in the order operation, source, episodes, facts, jobs, results.
- Servers of an older version sharing the database do not mark indexing failures in an operation and do not remove its results when a source is forgotten. Upgrade every server before using operations.
