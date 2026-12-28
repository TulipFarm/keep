# ADR 0009: Interactive Work Before Bulk Imports

## Status

Accepted

## Context

Every Knowledge job waited in one queue per user, in the order it was created. After a large import, a new document waited behind the whole import before its vectors and facts existed. The local embedding model had the same problem: a search waited for the batch of texts already running on its session.

## Decision

1. **There are two lanes, `interactive` and `bulk`.** The caller chooses with `priority` on `knowledge_ingest`. Keep does not guess from volume, because a guess would sometimes delay work a person is waiting for.
2. **Bulk gets every fifth turn while both lanes wait.** Strict priority could stop an import for ever on a busy server. An idle lane gives up its turns.
3. **The lane is stored on the job.** It survives a restart, and jobs created by a bulk extraction are bulk too.
4. **Users take turns within a lane.** The worker remembers the last user it served in each lane, so one user's backlog does not hold up the others.
5. **The local model is lent out for one text at a time**, by the same rule as the worker.
6. **A bulk ingest runs nothing in the call and returns no job counts.** Counting per document would make an import's cost grow with the square of its size.
7. **A caller that waits is always served at interactive priority**, even if the source's jobs were queued as bulk.

## Consequences

- An import finishes later on a server that is busy with other work.
- A text already being embedded is not interrupted, so a search can still wait for one text per session.
- Servers of an older version sharing the database ignore the lane when claiming. Jobs they create are interactive.
- `keep_jobs` and `keep_job_oldest_due_age_seconds` have a `lane` label. Queries that expect one series per state must sum over it.
