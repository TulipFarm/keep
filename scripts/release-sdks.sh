#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

dry_run=false
args=()

for arg in "$@"; do
  case "$arg" in
    --) ;;
    --dry-run)
      dry_run=true
      args+=("--dry-run")
      ;;
    -y | --yes) args+=("--yes") ;;
    -h | --help)
      cat <<USAGE
Usage: scripts/release-sdks.sh [--dry-run] [--yes]

Runs the Rust (keep-rs), TypeScript (@tulipfarm/keep-sdk), and Python (keep-sdk) SDK releases.
USAGE
      exit 0
      ;;
    *)
      echo "Unknown argument: $arg" >&2
      exit 2
      ;;
  esac
done

if $dry_run; then
  cargo publish -p keep-rs --dry-run --locked
else
  ./scripts/release-sdk.sh "${args[@]}"
fi

./scripts/release-sdk-ts.sh "${args[@]}"
./scripts/release-sdk-python.sh "${args[@]}"
