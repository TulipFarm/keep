# ADR 0003: Memory Revisions, CAS Merges, Forgetting, and Portable Import

## Status

Accepted

## Context

Keep's Memory primitive exposes plain Markdown files to people and agents while storing immutable structured revisions with entry-level lineage, compare-and-swap (CAS) concurrency control, undo, permanent forgetting, and portable export/import.

## Decision

1. **Byte-for-byte Markdown fidelity with protected lineage.** Every save parses Markdown into structured entries while preserving exact bytes on round-trip. Plain-text rewrites (including adversarial or fake front matter) never strip protected entry lineage.
2. **Monotonic revision identity across undo.** Undoing a file (`A -> B -> undo`) restores `A`'s text under a brand-new revision ID so a client still holding `A`'s head revision conflicts on CAS rather than silently winning.
3. **Disjoint-entry merge on stale edits.** When a caller passes a stale `expected_revision_id` with `merge: true`, the edit is replayed onto the current head only if the two sides touched disjoint entries and rejoining entries does not shift entry boundaries (for example, when the final entry lacks a trailing newline). Overlapping or boundary-shifting edits fail with `MergeConflict`.
4. **Idempotent creation.** `memory_write` on a new path with an `idempotency_key` replays the prior result on retry; without an idempotency key, writing to an existing path without `expected_revision_id` fails with a conflict.
5. **Two-pass text forgetting.** `memory_forget` by exact text first scrubs entries individually so surviving entry identities remain intact, then removes any remaining occurrences that span entry boundaries. If the forgotten text appears inside a file's path, the entire file is erased because the text cannot be removed without renaming it.
6. **Untrusted portable manifests.** During portable import (`crates/keep-memory/src/portable.rs`), a manifest's `memory_id` is preferred over path so moved files are recognized, but manifests are treated as untrusted: an ID may only ever resolve to a live file within the target tree.

## Consequences

- Concurrent agents can safely edit distinct sections of a Memory file without clobbering each other or corrupting Markdown formatting.
- Undo and forgetting preserve auditability and hard-erasure guarantees.
- Importing an external bundle cannot address or overwrite files outside the target tree.
