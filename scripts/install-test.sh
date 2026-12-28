#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

usage="usage: scripts/install-test.sh [--container IMAGE] [--service] [--bundled-postgres] KEEP_BINARY_OR_ARCHIVE"
image="" service=no bundled=no source=""
while [ $# -gt 0 ]; do
    case "$1" in
        --container) image="$2"; shift ;;
        --service) service=yes ;;
        --bundled-postgres) bundled=yes ;;
        -*) echo "$usage" >&2; exit 2 ;;
        *) source="$1" ;;
    esac
    shift
done
[ -f "$source" ] || { echo "$usage" >&2; exit 2; }

work=$(mktemp -d)
name="keep-install-test-$$"
server=""
cleanup() {
    [ -z "$server" ] || { kill "$server" && wait "$server"; } 2>/dev/null || true
    if [ -n "$image" ]; then
        docker rm -f "$name" "$name-www" "$name-postgres" >/dev/null 2>&1 || true
        docker network rm "$name" >/dev/null 2>&1 || true
        docker rmi "$name" >/dev/null 2>&1 || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT

sha256() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }

mkdir "$work/bin"
case "$source" in
    *.tar.gz) tar -xzf "$source" -C "$work/bin" ;;
    *) cp "$source" "$work/bin/keep" ;;
esac

case "$image:$(uname -s)" in
    :Darwin) system=apple-darwin ;;
    *) system=unknown-linux-gnu ;;
esac
case "$(uname -m)" in
    arm64 | aarch64) archive="keep-aarch64-$system.tar.gz" ;;
    *) archive="keep-x86_64-$system.tar.gz" ;;
esac

publish() {
    local dir="$work/www/$1/latest/download" from="$2"
    mkdir -p "$dir"
    tar -czf "$dir/$archive" -C "$from" keep
    (cd "$dir" && sha256 "$archive" >SHA256SUMS)
}
mkdir "$work/broken" "$work/other"
printf '#!/bin/sh\nexit 1\n' >"$work/broken/keep"
printf '#!/bin/sh\necho changed\n' >"$work/other/keep"
chmod +x "$work/broken/keep" "$work/other/keep"
publish good "$work/bin"
publish broken "$work/broken"
publish tampered "$work/bin"
tar -czf "$work/www/tampered/latest/download/$archive" -C "$work/other" keep
publish unlisted "$work/bin"
echo "0000  something-else.tar.gz" >"$work/www/unlisted/latest/download/SHA256SUMS"
mkdir -p "$work/www/missing"

if [ -z "$image" ]; then
    port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
    python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/www" >/dev/null 2>&1 &
    server=$!
    sleep 1
    [ "$service" = yes ] || export HOME="$work/home"
    mkdir -p "$HOME"
    KEEP_TEST_WWW="http://127.0.0.1:$port" KEEP_TEST_SITE="$PWD/site/public" \
        KEEP_TEST_SERVICE=$service KEEP_TEST_BUNDLED_POSTGRES=$bundled sh scripts/install-scenarios.sh
    exit
fi

docker build -q -t "$name" - >/dev/null <<D
FROM $image
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl procps && rm -rf /var/lib/apt/lists/*
RUN useradd --create-home person
USER person
WORKDIR /home/person
D
docker network create "$name" >/dev/null
docker run -d --name "$name-www" --network "$name" -v "$work/www:/www:ro" busybox:1.37 httpd -f -p 80 -h /www >/dev/null
docker run -d --name "$name-postgres" --network "$name" -e POSTGRES_USER=keep -e POSTGRES_PASSWORD=test -e POSTGRES_DB=keep \
    pgvector/pgvector:0.8.7-pg18 >/dev/null
until docker exec "$name-postgres" pg_isready -q -h 127.0.0.1 -U keep; do sleep 0.5; done
docker run --rm --init --name "$name" --network "$name" \
    -v "$PWD/site/public:/site:ro" -v "$PWD/scripts/install-scenarios.sh:/scenarios.sh:ro" \
    -e KEEP_TEST_WWW="http://$name-www" -e KEEP_TEST_SITE=/site \
    -e KEEP_TEST_EXTERNAL_POSTGRES="postgres://keep:test@$name-postgres:5432/keep?sslmode=disable&application_name=keep" \
    "$name" sh -c 'for t in docker cargo python3 git; do ! command -v $t >/dev/null || { echo "$t is installed; this machine is not clean"; exit 1; }; done; exec sh /scenarios.sh'
