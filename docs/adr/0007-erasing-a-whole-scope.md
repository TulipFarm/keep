# ADR 0007: Erasing a Whole Scope

## Status

Accepted

## Context

A host application must be able to erase everything Keep holds for one project or one user when that project or person leaves. Before `scope_delete`, a caller had to list every file and source and forget them one by one, and anything written in between was missed. Memory and Knowledge have separate stores and no shared transaction. Background jobs and automatic curation may be running while the erase happens.

## Decision

1. **Knowledge first, then Memory.** Automatic curation copies facts from Knowledge into `/you/learned.md`. Erasing Knowledge first means that any curation starting later finds no old facts, and anything a running curation has already written is erased with Memory. The call can be repeated: if it stops halfway, a second call erases what is left.
2. **The erasure generation guards curation.** A Memory erase raises the tree's `erasure_generation`, even when the tree holds no files. Curation notes the generation before it reads facts, and checks it again after viewing the file and before each write. If it changed, curation reads the facts again. New files are created only at the tree revision that was checked. Edits compare the file's revision.
3. **One Memory journal record per file.** Each erased file gets its own record with the `file` selector, so the existing journal replay erases the same files from a restored backup. Files created after the erase have new ids and are not affected.
4. **Knowledge goes through the normal source purge.** Sources are erased in batches, each in one ledger transaction, with a content-free journal entry per source. `delete_corpus` is not used because it resets write generations and writes no journal.
5. **Jobs without a target are deleted, finished ones included.** A failed job's error can quote a model reply, so its row must not outlive the text it was about. Jobs that still have to remove vectors are kept. They hold ids only.
6. **Repeating the scope is the confirmation.** `confirm` must equal the scope label, and the call needs the `admin` permission. `all_projects` also needs a token that covers every project and the personal scope, because a token limited to some projects must not reach the others through it.

## Consequences

- The call is not atomic across Memory and Knowledge. A reader can see Memory without Knowledge for a moment.
- A write that arrives after the erase is a normal new write. A host that is removing a user should stop that user's writers first.
- An empty tree record with the scope's name, retired idempotency keys and content-free journal entries remain.
- If the vector index is down, its points are removed later by the background worker, and `vectorsDeferred` counts them.
