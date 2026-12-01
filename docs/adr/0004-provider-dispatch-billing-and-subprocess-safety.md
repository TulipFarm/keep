# ADR 0004: Provider Dispatch Billing, Subprocess I/O, and Ingest Durability

## Status

Accepted

## Context

Keep integrates with external OpenAI-compatible chat endpoints, the local Copilot CLI subprocess (for development benchmarks), and on-device `fastembed` embedding models, while `knowledge_ingest` performs inline enrichment up to a deadline before handing off to background jobs.

## Decision

1. **Settle provider spend before model validation.** In `crates/keep-providers/src/openai.rs`, token spend is settled against the budget ledger before verifying that the response's reported model matches the pinned model, because a reply from the wrong model was still billed by the provider. When a provider omits usage counts, worst-case output tokens are charged.
2. **Concurrent stdin/stdout for subprocess providers.** The Copilot CLI provider (`crates/keep-providers/src/copilot.rs`) writes the prompt to stdin concurrently with reading stdout so large prompts cannot deadlock against a full OS pipe buffer; if the child exits before reading all input, the failure surfaces through its exit status.
3. **Batched local embeddings.** `fastembed` pads each batch to the longest input in the batch; vectors match single-text invocations within floating-point tolerance (`crates/keep-providers/src/local_embed.rs`).
4. **Commit-first Knowledge ingest.** `knowledge_ingest` commits the source text to the ledger first, then runs only that source's enrichment jobs up to the inline deadline, leaving remaining work (and other sources' jobs) to the background worker. Enrichment failures after commit leave the text captured and searchable, reporting pending/failed enrichment status rather than failing the ingest call.

## Consequences

- Budget caps cannot be bypassed by mismatched-model responses or omitted usage headers.
- Large benchmark prompts never deadlock the CLI runner.
- Source text is durable even when downstream extraction or embedding transiently fails.
