# ADR 0008: Starting a Stopped Local Keep

## Status

Accepted

## Context

Coding agents reach Keep through `keep mcp --server`, a small process that each agent starts. When the shared `keep serve` daemon or its Docker database was down, every call failed until a person noticed. Agents usually carried on without memory and said nothing. A reboot was enough to cause this, because the database container has no restart policy.

## Decision

1. **Only the local install is started.** The server address must be loopback `http`, and its port must match `KEEP_BIND` in the install's `env` file. For any other server the behaviour does not change and `keep_init` is not listed.
2. **A refused connection is repaired and the call is sent once more.** The request never reached Keep, so repeating it is safe for writes too.
3. **A failure reported by Keep is repeated only for read-only tools.** A write may have been partly processed. It returns `RECOVERED_RETRY`, so the outcome is never hidden.
4. **Only an explicit request restarts a running Keep.** A process that does not answer may be busy with other agents' work. An ordinary call reports `KEEP_NOT_READY`; `keep_init` and `keep init` restart it.
5. **Missing data stops recovery.** If the Docker volume is gone, creating an empty one would look like a repair while hiding the loss. A person has to run `keep init --fresh`. The MCP tool has no such option, and no path deletes data.
6. **A deliberate stop is respected.** `stop.sh` leaves a `paused` file and `start.sh` removes it.
7. **A file lock allows one starter at a time.** The operating system releases it if the holder dies.
8. **`keep_init` exists only in the MCP proxy.** It is not an HTTP route or an SDK method, because a server that is down cannot answer it.

## Consequences

- The first call after a reboot takes a few seconds longer.
- The bundled database is recognised by the connection URL the installer writes. An external database is never started.
- Without a login service, Keep runs as a background process that outlives the agent that started it.
- Installs with an older `stop.sh` do not leave the `paused` file until the installer runs again.
