# ADR 0011: Stored Summaries

## Status

Accepted

## Context

`knowledge_summarize` called the model every time, even when the source had not changed since the last call. A summary is text derived from a source, so keeping one adds a place where forgotten content could survive.

## Decision

1. **A source has at most one stored summary**, the latest. It is written when a caller asks for it.
2. **A summary names what it was written from.** It holds the model, the prompt version and a digest of the source's turns. It is reused only when all three match, so a stale summary is never returned, even if an older server sharing the database changed the source without deleting it.
3. **Any added or removed turn deletes the summary in the same transaction.** The digest check alone would hide the old text but leave it in the database.
4. **A summary belongs to its source by foreign key**, so forgetting the source or its scope erases it.
5. **Saving locks the source and checks the digest again.** A model call takes seconds. If the source was forgotten meanwhile, nothing is stored and the caller gets `not_found`. If it changed, the caller gets the summary and nothing is stored.
6. **Automatic summaries are a separate switch, off by default**, because they spend money without anyone asking. The server refuses to start with the switch on and no model.
7. **A conversation is summarized once it has been quiet**, not on every turn. Each change moves its due time forward, so a long conversation costs one call instead of one per turn. Documents are left out, because a first sync would cause thousands of calls nobody may read.
8. **Servers share the waiting list through the due time.** A server claims a conversation by moving its due time past the longest possible model call, and may finish or postpone it only while that time is unchanged. A crashed server's claim runs out, and a slow one cannot remove work that a newer turn has queued.
9. **Failures wait a multiple of the quiet time**, so a short outage does not use up the three attempts.

## Consequences

- A summary's turns are ordered by when they happened if all have a time, and otherwise by when they arrived. The position within a call starts again at 0 for each `knowledge_ingest`, so it cannot order a conversation sent turn by turn.
- If a server stops during an automatic summary, that conversation waits five minutes longer than the model timeout before another server takes it.
- Turning the switch on does not summarize what is already stored.
- Locks are taken in the order operation, source, episodes, facts, jobs, results; a summary and its place in the waiting list come after the source.
