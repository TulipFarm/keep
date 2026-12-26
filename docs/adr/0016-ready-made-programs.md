# ADR 0016: Ready-Made Programs and the Installer

## Status

Accepted

## Context

Installing Keep meant installing Rust, building for several minutes, and running Postgres in Docker to keep anything after a restart. With one file for storage (ADR 0014), only the build was left.

Running the installer again was also how people upgraded, and it was not safe for that. Without `--db` it asked again, so an install on Postgres could be pointed at another storage and look empty.

## Decision

1. **Each release has one archive per platform and one `SHA256SUMS`.** The platforms are macOS arm64, Linux x64 and Linux arm64. The names carry no version, so `releases/latest/download/` always works. SDK releases are never marked as the latest.
2. **The Linux programs are copied out of the container image.** They are the same build, and no second Linux build can differ from it. They need glibc 2.38 and the C++ library of GCC 14, because the ONNX Runtime does.
3. **Nothing changes until the new program is proven.** The installer checks the checksum, runs `keep --version`, and only then replaces the old program with one rename. A wrong or missing checksum stops it. It never falls back to a source build after that, because that would hide a damaged or altered download.
4. **A source build remains for platforms without a program.** It is used when the release has no archive, or on request.
5. **An upgrade keeps what is there.** Storage, port, user, token and unknown lines in `env` stay. Changing storage needs `--switch-storage`, because data is not moved.
6. **Missing data stops the installer,** as it stops `keep init`. `--fresh` starts empty.
7. **`stop.sh` returns only when Keep has exited.** `launchctl bootout` returns earlier, and a file copied or restored in that moment could be damaged.
8. **Uninstalling keeps `keep.db`.** Only `--purge` deletes it.

## Consequences

- The checksum protects against a damaged or partial download. It comes from the same release as the program, so it does not protect against someone who can change the release.
- The macOS program is not signed by Apple. A download with `curl` is not quarantined, so it runs. The same archive downloaded with a browser is blocked until the user allows it.
- An Intel Mac builds from source. An older Linux needs the container image, because the ONNX Runtime does not link there either.
- `scripts/install-test.sh` runs the same scenarios on macOS with launchd, on Ubuntu with systemd and Docker, and in a clean Ubuntu container. CI uses a debug program, and a release uses the archives it is about to publish.
