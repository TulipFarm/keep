# ADR 0005: No Code Comments Policy

## Status

Accepted

## Context

Inline code comments frequently drift out of sync with implementation, restate what clear names and types already express, or accumulate as excuses for workarounds. Architectural invariants that genuinely need prose belong in versioned documentation rather than scattered across source files.

## Decision

1. **Ban non-directive comments in source code.** All `.rs`, `.sh`, `.py`, `.ts`, `.js`, and `.mjs` files tracked in the repository must contain zero non-directive comments—including Rust `//`, `///`, `//!`, and `/* ... */` block comments.
2. **Permitted exceptions.**
   - Executable shebangs on line 1 (`#!`).
   - Compiler, type-checker, and linter directives (`shellcheck disable=`, `noqa`, `type: ignore`, `pylint:`, `pragma:`, `fmt:`, `ruff:`, `mypy:`, `pyright:`, `@ts-expect-error`, `@ts-ignore`, `@ts-nocheck`, `oxlint-disable`, `eslint-disable`, `biome-ignore`, `prettier-ignore`, `c8 ignore`, `v8 ignore`).
   - Runtime-consumed Rust attributes such as `#[schemars(description = "...")]`, `#[command(about = "...")]`, `#[arg(help = "...")]`, and `#[value(help = "...")]` (which generate MCP tool schemas and CLI `--help` output rather than comments).
3. **Where decisions live.** Record non-obvious architectural, concurrency, security, and storage invariants in `docs/adr/` (or the relevant design doc in `docs/`).
4. **CI enforcement.** `scripts/check-comments.py` validates every tracked source file against `scripts/comment-ratchet.json` (initialized at `{}`) in CI using Python 3 stdlib only, requiring no Node.js runtime.

## Consequences

- CI blocks new comments from entering the codebase.
- Design rationale is centralized in `docs/adr/` and `docs/` instead of decaying inline.
- Runtime MCP schemas and CLI help text remain intact via explicit attributes.
