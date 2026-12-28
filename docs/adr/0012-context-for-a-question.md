# ADR 0012: Context for a Question

## Status

Accepted

## Context

Callers used `knowledge_search` and then merged, dated and trimmed the hits themselves. Search also returns its closest matches for a question the scope knows nothing about, and a model given unrelated notes may use them.

## Decision

1. **`knowledge_context` returns finished text with a source for every line.** A host can put it in a prompt as it is. The first line says the notes are data, and line breaks inside stored text are indented, so a document cannot forge a numbered line.
2. **It never calls a model.** It uses rule-based facts, excerpts and summaries that are already stored, and says which parts were unavailable.
3. **It ranks with the storage profile's own search.** Loading a snapshot for Postgres would reload the whole scope after every write. The order of weak matches can therefore differ between in-memory and Postgres storage.
4. **A replaced fact is always marked with when it stopped**, and never appears in the profile.
5. **Space is shared before it is filled.** The profile, facts and summaries are each capped on a first pass, so none can crowd out the excerpts. A second pass gives away what is left. The finished text is then counted, and items are dropped from the end if it is over.
6. **It says `nothing_relevant` below a cut-off**, instead of returning unrelated text. The best score of any fact or excerpt decides. With a reranker its score is used, otherwise vector similarity.
7. **Cut-offs are measured for each model, never guessed.** An unmeasured embedder has none. An operator's own value replaces both.

## Evidence for the cut-offs

`keep-bench cutoff` scored 80 LongMemEval-S development questions, all 22 without an answer among them, against the turns of their own history, and again against another person's. The held-out questions were not read.

| Score | Group | Questions | p5 | p25 | p50 | p75 | p95 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| similarity | answerable | 58 | 0.657 | 0.720 | 0.765 | 0.785 | 0.854 |
| similarity | near-miss | 22 | 0.587 | 0.630 | 0.668 | 0.734 | 0.825 |
| similarity | unrelated | 80 | 0.547 | 0.590 | 0.627 | 0.655 | 0.720 |
| reranker | answerable | 58 | -6.102 | -1.132 | 1.753 | 4.440 | 8.586 |
| reranker | near-miss | 22 | -6.466 | -5.187 | -1.711 | 3.647 | 6.435 |
| reranker | unrelated | 80 | -11.150 | -10.316 | -9.289 | -7.286 | -1.443 |

| Score | Cut-off | Answerable kept | Unrelated stopped |
| --- | --- | --- | --- |
| similarity | 0.58 (chosen) | 58 of 58 | 13 of 80 |
| similarity | 0.60 | 58 of 58 | 26 of 80 |
| similarity | 0.62 | 57 of 58 | 38 of 80 |
| similarity | 0.64 | 56 of 58 | 48 of 80 |
| reranker | -8 (chosen) | 57 of 58 | 55 of 80 |

The similarity cut-off is low on purpose. Turning away a question whose answer is stored does more harm than returning some unrelated text, and short questions score below the full sentences measured here: against a four-message workspace, "What broke?" scored 0.591 with its answer stored, while four unrelated questions scored 0.40 to 0.51.

The hash embedder does not separate the groups (medians 0.430 and 0.398 over 345 questions), so it has no cut-off.

## Consequences

- A near-miss, a question about known people whose answer was never stored, usually passes. The caller's model still has to say when the notes do not answer.
- With similarity alone, most unrelated questions over a long history still return something. The reranker stops far more of them.
- Some stored answers are still missed. In the same small workspace, "Why are we late with the release?" scored 0.480 although the answer was there.
- The measurement covers conversation turns only, not facts or documents.
- Changing the embedding model or reranker needs a new measurement.
