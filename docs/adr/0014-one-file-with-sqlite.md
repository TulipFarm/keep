# ADR 0014: One File with SQLite

## Status

Accepted

## Context

Memory that survives a restart needed Postgres, and in practice Docker. For one person with a few coding agents that is the hardest part of the installation, and the most common reason Keep is down: the container stopped, its volume was removed, or its port was taken.

## Decision

1. **The `sqlite` profile keeps Memory, Knowledge, vectors and settings in one file**, `~/.keep/keep.db` by default. SQLite is compiled in, so nothing else is installed. The file, its log and its lock are readable only by their owner.
2. **One daemon owns the file.** It holds a lock on `keep.db.lock` for as long as it runs, and a second daemon is refused at once. In-process caches and leases can then trust that nobody else writes. A job that was running when the daemon stopped is due again as soon as the file is opened.
3. **An answered write is on disk.** The file uses a write-ahead log with `synchronous=FULL`, and `fullfsync` where the system has it. A log that ends early, or is damaged, opens with the first whole transactions and nothing of the rest.
4. **Forgotten text leaves the file before the answer.** Deleted cells are overwritten (`secure_delete`, also in the word index), and every transaction that erases text copies the log into the file and empties it. Each delete that can remove a person's text must mark its transaction with `erases()`. The tests search the bytes of the files for the forgotten words.
5. **Vectors are compared exactly**, one project at a time. The SQLite extensions for vector search had only pre-release versions. A scan has no recall to measure and no index to rebuild, and its cost grows with the size of the project.
6. **Word search uses FTS5 with BM25.** FTS5 counts how rare a word is over the whole file. Counting per project would need one index for each. Rank fusion uses the order of the results and not their scores, so this changes ties and close calls, not which words match.
7. **An existing file is never replaced, and a missing one is not hidden.** A file that is not a Keep database, or that a newer Keep has used, is refused and left as it was. `keep.db.lock` stays behind and records that the file existed. If `keep.db` is then gone, Keep refuses to start until someone runs `keep init --fresh`, as in ADR 0008.

## Consequences

- Writes happen one at a time. Many agents on one computer do not notice, but a busy shared server should use Postgres.
- Search time grows with the project: about 19 ms at 10,000 passages and 107 ms at 100,000. The first search after the computer starts reads the vectors from disk, which took 3 to 4 seconds at 100,000. Past that size, use Postgres. `docs/server.md` has the measurements.
- Several daemons cannot share the file, and SQLite locking is not reliable on network shares.
- Another program that reads the file while something is being forgotten can delay emptying the log. Keep tries again after each later write and when it starts.
- Whole-file word rarity means that text in one project can slightly change the order of results in another. It never shows that text.
- Data is not moved between Postgres and SQLite.
