#!/bin/sh
set -eu

cd "$(dirname "$0")/.."

keep=${1:-target/debug/keep}
if [ ! -x "$keep" ]; then
  echo "Usage: scripts/sdk-e2e.sh [KEEP_PROGRAM]" >&2
  echo "No Keep program at $keep. Build one with: cargo build -p keep-server --locked" >&2
  exit 2
fi

out=target/sdk-e2e
rm -rf "$out"
mkdir -p "$out"
data=$(mktemp -d)
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')

env -i PATH="$PATH" HOME="$data" "$keep" --storage in-memory --embedder hash \
  --data-dir "$data" --user demo serve --bind "127.0.0.1:$port" >"$out/server.log" 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true; wait "$server" 2>/dev/null || true; rm -rf "$data"' EXIT INT TERM

KEEP_E2E_URL="http://127.0.0.1:$port"
export KEEP_E2E_URL
tries=0
until "$keep" healthcheck --url "$KEEP_E2E_URL/v1/health/ready" 2>/dev/null; do
  tries=$((tries + 1))
  if [ "$tries" -ge 100 ] || ! kill -0 "$server" 2>/dev/null; then
    cat "$out/server.log" >&2
    exit 1
  fi
  sleep 0.1
done

run() {
  name=$1
  shift
  if "$@" >"$out/$name.txt" 2>&1; then
    cat "$out/$name.txt"
  else
    cat "$out/$name.txt"
    return 1
  fi
}

failed=0
run typescript node --test --test-reporter=spec sdks/typescript/test/server.test.ts || failed=1
run python uv run --isolated --directory sdks/python --extra dev pytest -v tests/test_server.py || failed=1
exit "$failed"
