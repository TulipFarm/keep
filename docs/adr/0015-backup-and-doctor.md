# ADR 0015: Backup and Doctor

## Status

Accepted

## Context

A SQLite Keep is one file, but copying that file by hand is not safe. Recent writes are in `keep.db-wal`, so a copy of `keep.db` alone can miss them. The reverse is worse: SQLite accepts any log beside a database whose own checksums are right. A log left from before a restore is applied to the restored file and damages it.

A broken install also has many possible causes: a stopped server, a stopped database, a missing file, an old server after an upgrade, or an agent with the wrong address or token. `keep init` repairs some of them. The others looked the same to the user: memory did not work.

## Decision

1. **`keep backup` writes one complete file while Keep runs.** It uses `VACUUM INTO` from a second connection, so it sees one moment of the data and does not stop writes. The copy is checked and synced before it gets its name. An existing file is never replaced.
2. **A restored backup is recognised, and an old log beside it is removed.** Keep's own file always has write-ahead logging set in its header. A file from `VACUUM INTO` does not. When Keep starts on such a file, no log can belong to it, so Keep deletes `keep.db-wal` and `keep.db-shm` before it opens the file.
3. **Postgres is not wrapped.** `keep backup` prints the `pg_dump` command and exits with an error, so a script cannot take it for a backup.
4. **`keep doctor` only looks.** Repairs stay in `keep init`. Every failure names the command or the file that fixes it.
5. **`doctor` asks the server instead of guessing.** It sends one search with the configured token. The answer shows whether the token works and whether the embedding model does. If nothing is saved for the user, Keep does not call the model, and `doctor` says that it was not checked.
6. **Tokens are never printed.** An agent's token is compared with the install's token, and tried against the server only if they differ, because a scoped token is a valid choice.

## Consequences

- A backup reads the whole file, and the log grows with the writes made during it.
- Text forgotten during a backup is removed from the log after the backup ends. Text forgotten later stays in the backup.
- A `keep.db` copied by hand is not recognised as a backup, so an old log beside it is not removed.
- `doctor` knows only the settings files that the installer writes. It does not read project settings or OpenCode settings with comments.
