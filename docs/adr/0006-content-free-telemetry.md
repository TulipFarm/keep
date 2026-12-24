# ADR 0006: Content-Free Telemetry

## Status

Accepted

## Context

Operators need latency, error and queue data. Keep stores private text, and its paths, source IDs and queries can be private too, so an ordinary tracing setup that records arguments would leak what Keep exists to protect.

## Decision

1. **Labels come from closed sets.** Every label is a tool name, error code, HTTP status, phase, job state, storage profile, version or token direction defined in the code. An unknown tool name is recorded as `unknown`. No label or span attribute holds a user, project, source, path, query, provider message or stored text.
2. **Off by default, on a separate listener.** Prometheus metrics need `--metrics-bind`, which serves only `/metrics`, without a token. The API address never serves metrics, so exposing the API cannot expose them.
3. **One definition for both outputs.** A single table defines each metric for Prometheus and OpenTelemetry. Prometheus text comes from a small registry in the server, because there is no need for a second metrics framework.
4. **OTLP over HTTP with protobuf only.** It reuses the HTTP and TLS stack Keep already ships. Another protocol setting stops start-up instead of being ignored.
5. **Every call is counted once.** The call's guard records its result when dropped, so a call the client abandoned is `cancelled` and a panic is `panicked`.
6. **Telemetry never affects a call.** Export runs on its own threads. Keep reports the first failure and the recovery to stderr, without the endpoint, which may hold credentials.

## Consequences

- Metrics cannot answer which user or project is slow. Hosts that need that must join the caller's trace through `traceparent`.
- A new metric or label needs a change to the golden file in `crates/keep-server/tests/golden/`, so reviewers see it.
- Work moved to other threads is timed in metrics but has no span.
