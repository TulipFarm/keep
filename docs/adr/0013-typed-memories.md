# ADR 0013: Typed Memories

## Status

Accepted

## Context

Agents learn one thing at a time. To save it they had to read a file, rewrite all of it and retry on a conflict. Hosts that also needed a kind, a source or an expiry hid that data in HTML comments, where any edit could break it, and wrote their own duplicate check.

## Decision

1. **A typed memory is one list item in an ordinary file.** Its kind, fields, sources and expiry live in the entry's annotation. People keep editing plain Markdown, and history, undo, forget and scopes work without a second store.
2. **An add needs no revision.** It reads and writes the file in one ledger transaction, so adds from several agents are all kept.
3. **Only an add switches a file to bullet entries.** The text does not change. Reading or listing never writes.
4. **Duplicates are found by words, not by a model.** Entries of one kind are the same when they have the same words in order, or a word overlap (shared distinct words divided by all distinct words) of at least 0.8. The result is the same on every storage profile and costs nothing.
5. **The newest wording wins.** The merged entry takes the new text and keeps the sources of both. The old wording stays in history. A correction would otherwise be swallowed by the sentence it corrects.
6. **Expiry hides, and the next add removes.** Expired entries leave the agent's context at once. `memory_read` still returns the exact text that was saved.
7. **An expiry never spreads to unrelated text.** Hidden data follows an item through a Markdown edit. When the new line shares less than half its words with the old one, the expiry is cleared.
8. **Receipts hold ids and counts, never text.** A replay loads the entry from its stored revision, so `memory_forget` has no copy to miss. This is why dropped sources are reported as a count.
9. **Empty annotation parts are not stored.** The version hash of a file without them is the same as before this change.

## Consequences

- Two long sentences of one kind that differ in a single word merge, even when that word is a name. Callers separate such facts by kind or by file.
- Sentences with the same meaning and different words are kept as two entries.
- An older server sharing the database drops the hidden data when it changes a file, so all of them must be upgraded first.
- Exports carry no hidden data, so an export and import into another scope keeps only the text.
- Byte ranges in the context count from the text without expired entries.
