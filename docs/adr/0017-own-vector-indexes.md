# ADR 0017: Own Vector Indexes for Mid-Size Namespaces

## Status

Accepted

## Context

All users and projects share one table of vectors and one HNSW index. The index knows nothing about namespaces, so a search walks it and drops every row that belongs to someone else. A namespace that holds a small part of a large table can meet tens of thousands of pages before its request is full. When the index does not fit in memory, almost every one of those pages is a disk read.

Two more things made such searches slower. Each one first counted up to 10,001 matching rows to choose between the index and an exact comparison. And when a client gave up, its query kept running, and its connection went back to the pool while still busy.

## Decision

1. **A namespace gets a partial HNSW index of its own when it has more than 10,000 items and less than half of the table.** A smaller one is compared exactly and needs no index. A larger one is what the shared index mostly holds.
2. **Sizes come from the statistics Postgres already keeps.** Keep counts nothing. Autovacuum refreshes them, so a new index can come some time after an import.
3. **The server looks every ten minutes.** It builds one index at a time with `CREATE INDEX CONCURRENTLY` and one process, so reads and writes continue. An advisory lock keeps a second server from building too. A build that was interrupted is dropped and started again.
4. **An index is dropped when its namespace falls below 5,000 items or passes 70% of the table.** The gap between building and dropping keeps an index from coming and going.
5. **A table has at most 64 of these indexes,** for its largest namespaces. Every index adds a little to each insert and to query planning.
6. **The same statistics replace the count before a search.** With a long source list, Keep checks how many of the namespace's first 256 items match. Those are passages, whose ids are digests, so they are a random sample of the passages. Facts are not sampled. It is the same sample every time, so it stays in memory. A wrong estimate costs time, not results: a search that comes back short is compared exactly, as before.
7. **A search that is dropped is cancelled in Postgres,** and its connection is closed instead of reused, so the cancel cannot reach another query.
8. **Opening a collection that is complete changes nothing.** `ALTER TABLE` and `CREATE INDEX`, even with `IF NOT EXISTS`, would wait for a running build and hold up every search behind them.

## Consequences

- Vectors in such a namespace are stored in two indexes. Imports into it do more work, and the second index takes disk space.
- A table that was never analyzed has no statistics. Searches then count as before and no index is built.
- A namespace that holds more than half of the table still depends on the shared index fitting in memory.
- Cancelling opens one short extra connection to Postgres.
