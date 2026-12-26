#!/bin/sh
set -eu

: "${KEEP_TEST_WWW:?}" "${KEEP_TEST_SITE:?}"
SERVICE="${KEEP_TEST_SERVICE:-no}"
POSTGRES="${KEEP_TEST_EXTERNAL_POSTGRES:-}"
BUNDLED="${KEEP_TEST_BUNDLED_POSTGRES:-no}"
MAIN="$HOME"
WORK="$(mktemp -d)"
OUT="$WORK/out"
PORT=7399
PRIMARY=yes
unset KEEP_API_TOKEN KEEP_SERVER_URL KEEP_HOME KEEP_POSTGRES_URL KEEP_QDRANT_URL KEEP_MODEL_CACHE

[ ! -e "$HOME/.keep" ] || { echo "$HOME/.keep exists; refusing to touch it" >&2; exit 1; }

ok() { printf 'ok    %s\n' "$*"; }
fail() {
  printf 'FAIL  %s\n' "$*"
  sed 's/^/      | /' "$OUT" 2>/dev/null || true
  tail -20 "$HOME/.keep/keep.log" 2>/dev/null | sed 's/^/      log | /' || true
  exit 1
}
expect() { what="$1"; shift; if "$@" >/dev/null 2>&1; then ok "$what"; else fail "$what"; fi; }
says() { expect "says: $1" grep -qiF -- "$1" "$OUT"; }

install() {
  case "$1" in http*) www="$1" ;; *) www="$KEEP_TEST_WWW/$1" ;; esac
  shift
  [ "$SERVICE" = yes ] && [ "$PRIMARY" = yes ] || set -- --no-service "$@"
  KEEP_DOWNLOAD_URL="$www" sh "$KEEP_TEST_SITE/install.sh" --yes --agents codex "$@" >"$OUT" 2>&1
}
installs() { what="$1"; shift; if install "$@"; then ok "$what"; else fail "$what"; fi; }
refuses() { what="$1"; shift; if install "$@"; then fail "$what"; else ok "$what"; fi; }
uninstall() { sh "$KEEP_TEST_SITE/uninstall.sh" --yes "$@" >"$OUT" 2>&1; }

setting() { sed -n "s/^$1=//p" "$HOME/.keep/env" | sed "s/^'\(.*\)'\$/\1/"; }
url() { setting KEEP_SERVER_URL; }
call() {
  curl -fsS -H "authorization: Bearer $(setting KEEP_API_TOKEN)" -H 'content-type: application/json' \
    -d "$2" "$(url)/v1/$1"
}
remember() { call memory/write "{\"scope\":{\"user\":\"$(setting KEEP_USER)\"},\"path\":\"/topics/$1.md\",\"text\":\"- $2\\n\"}" >/dev/null; }
recalls() { call memory/read "{\"scope\":{\"user\":\"$(setting KEEP_USER)\"},\"path\":\"/topics/$1.md\"}" | grep -qF "$2"; }
forgot() { ! recalls "$1" "$2" 2>/dev/null; }
up() { curl -fsS "$(url)/v1/health/ready"; }
down() { ! up; }
pid() { pgrep -f "^$HOME/[.](local|cargo)/bin/keep serve\$" | head -1; }
stopped() { [ -z "$(pid)" ]; }
sum() { cksum <"$1"; }
wait_up() { i=0; until up >/dev/null 2>&1; do i=$((i + 1)); [ $i -lt 100 ] || return 1; sleep 0.2; done; }

another_home() {
  PRIMARY=no
  HOME="$MAIN/$1"
  mkdir -p "$HOME/.codex"
  KEEP_MODEL_CACHE="$WORK/models"
  export HOME KEEP_MODEL_CACHE
}
main_home() { PRIMARY=yes; HOME="$MAIN"; export HOME; unset KEEP_MODEL_CACHE; }

mkdir -p "$HOME/.codex"

echo "== a dry run"
installs "runs" good --dry-run --port $PORT
expect "nothing was written" [ ! -e "$HOME/.keep" ]

echo "== a download that cannot be trusted"
refuses "a wrong checksum is refused" tampered --port $PORT
says "checksum"
expect "nothing was installed" [ ! -e "$HOME/.local/bin/keep" ]
expect "no settings were written" [ ! -e "$HOME/.keep/env" ]
refuses "a missing checksum is refused" unlisted --port $PORT
expect "nothing was installed" [ ! -e "$HOME/.local/bin/keep" ]

echo "== a clean machine"
installs "installs" good --port $PORT --user alex
KEEP="$HOME/.local/bin/keep"
expect "the binary is in ~/.local/bin" [ -x "$KEEP" ]
expect "memory is kept in one file" [ "$(setting KEEP_STORAGE)" = sqlite ]
expect "the file is there" [ -s "$HOME/.keep/keep.db" ]
expect "settings are private" [ "$(ls -l "$HOME/.keep/env" | cut -c1-10)" = "-rw-------" ]
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) says "PATH" ;; esac
expect "Keep answers" up
"$KEEP" doctor >"$OUT" 2>&1 || fail "doctor finds no problem"
ok "doctor finds no problem"
remember tea "Alex drinks green tea."
expect "remembers" recalls tea "green tea"

if [ "$SERVICE" = yes ]; then
  echo "== the background service"
  kill -9 "$(pid)"
  sleep 1
  expect "starts Keep again after a crash" wait_up
  expect "remembers" recalls tea "green tea"
fi

echo "== an upgrade"
echo "KEEP_OPERATION_RETENTION_DAYS=14" >>"$HOME/.keep/env"
token="$(setting KEEP_API_TOKEN)"
before="$(pid)"
installs "installs again without any choice" good
expect "the running Keep was replaced" [ "$(pid)" != "$before" ]
expect "storage is unchanged" [ "$(setting KEEP_STORAGE)" = sqlite ]
expect "the token is unchanged" [ "$(setting KEEP_API_TOKEN)" = "$token" ]
expect "the user is unchanged" [ "$(setting KEEP_USER)" = alex ]
expect "the port is unchanged" [ "$(url)" = "http://127.0.0.1:$PORT" ]
expect "other settings are kept" [ "$(setting KEEP_OPERATION_RETENTION_DAYS)" = 14 ]
expect "remembers" recalls tea "green tea"

echo "== an upgrade while Keep is stopped"
"$HOME/.keep/stop.sh" >"$OUT" 2>&1 || fail "stops"
installs "installs" good
expect "the port is unchanged" [ "$(url)" = "http://127.0.0.1:$PORT" ]
expect "remembers" recalls tea "green tea"

echo "== an upgrade that fails"
before="$(pid)"
binary="$(sum "$KEEP")"
env="$(sum "$HOME/.keep/env")"
refuses "a wrong checksum is refused" tampered
refuses "a program that does not run is refused" broken
says "does not run on this computer"
expect "the old program is kept" [ "$(sum "$KEEP")" = "$binary" ]
expect "the settings are kept" [ "$(sum "$HOME/.keep/env")" = "$env" ]
expect "the old Keep still runs" [ "$(pid)" = "$before" ]

echo "== changing where memory is kept"
refuses "needs an extra flag" good --db memory
says "--switch-storage"
expect "the settings are kept" [ "$(sum "$HOME/.keep/env")" = "$env" ]
expect "the old Keep still runs" [ "$(pid)" = "$before" ]
installs "switches when told to" good --db memory --switch-storage
expect "storage changed" [ "$(setting KEEP_STORAGE)" = in-memory ]
expect "the new storage is empty" forgot tea "green tea"
expect "other settings are kept" [ "$(setting KEEP_OPERATION_RETENTION_DAYS)" = 14 ]
installs "an upgrade keeps memory storage" good
expect "storage is unchanged" [ "$(setting KEEP_STORAGE)" = in-memory ]
installs "switches back" good --db sqlite
expect "remembers" recalls tea "green tea"

echo "== backup and restore"
"$KEEP" backup "$WORK/copy.db" >"$OUT" 2>&1 || fail "backs up"
ok "backs up"
remember coffee "Alex tried coffee."
"$HOME/.keep/stop.sh" >"$OUT" 2>&1 || fail "stops"
expect "Keep has exited when stop.sh returns" stopped
cp "$WORK/copy.db" "$HOME/.keep/keep.db"
"$HOME/.keep/start.sh" >"$OUT" 2>&1 || fail "starts"
expect "starts" wait_up
expect "remembers what was backed up" recalls tea "green tea"
expect "forgets what came later" forgot coffee "tried coffee"

echo "== saved memories that disappeared"
"$HOME/.keep/stop.sh" >"$OUT" 2>&1 || fail "stops"
mv "$HOME/.keep/keep.db" "$WORK/away.db"
env="$(sum "$HOME/.keep/env")"
refuses "an upgrade does not start empty" good
says "--fresh"
expect "the settings are kept" [ "$(sum "$HOME/.keep/env")" = "$env" ]
installs "starts empty when told to" good --fresh
expect "Keep answers" up
expect "Keep is empty" forgot tea "green tea"
"$HOME/.keep/stop.sh" >"$OUT" 2>&1 || fail "stops"
mv "$WORK/away.db" "$HOME/.keep/keep.db"
"$HOME/.keep/start.sh" >"$OUT" 2>&1 || fail "starts"
expect "starts with the file put back" wait_up
expect "remembers" recalls tea "green tea"

echo "== uninstall and install again"
uninstall || fail "uninstalls"
expect "Keep has exited" stopped
expect "the program is gone" [ ! -e "$KEEP" ]
expect "the settings are gone" [ ! -e "$HOME/.keep/env" ]
expect "the saved memories are kept" [ -s "$HOME/.keep/keep.db" ]
says "keep.db"
installs "installs" good --port $PORT --user alex
expect "remembers" recalls tea "green tea"

echo "== a remote Keep"
remote="$(url)"
token="$(setting KEEP_API_TOKEN)"
another_home remote
KEEP_API_TOKEN="$token"; export KEEP_API_TOKEN
installs "connects" good --server "$remote" --user alex
unset KEEP_API_TOKEN
env="$(sum "$HOME/.keep/env")"
installs "an upgrade stays connected" good
expect "the settings are kept" [ "$(sum "$HOME/.keep/env")" = "$env" ]
expect "no local Keep was made" [ ! -e "$HOME/.keep/run.sh" ]
refuses "a local Keep needs an extra flag" good --db sqlite
main_home

echo "== an install made with cargo"
another_home cargo
mkdir -p "$HOME/.cargo/bin"
printf '#!/bin/sh\nexit 1\n' >"$HOME/.cargo/bin/keep"
chmod +x "$HOME/.cargo/bin/keep"
installs "installs" good --db memory
expect "the old program was replaced" "$HOME/.cargo/bin/keep" --version
expect "there is only one" [ ! -e "$HOME/.local/bin/keep" ]
uninstall --purge || fail "uninstalls"

echo "== no ready-made program"
mkdir -p "$WORK/stubs"
cat >"$WORK/stubs/cargo" <<'C'
#!/bin/sh
echo "$*" >>"$STUB_LOG"
while [ $# -gt 0 ]; do [ "$1" = --root ] && root="$2"; shift; done
mkdir -p "$root/bin" && cp "$STUB_KEEP" "$root/bin/keep"
C
printf '#!/bin/sh\nexit 0\n' >"$WORK/stubs/git"
chmod +x "$WORK/stubs/cargo" "$WORK/stubs/git"
another_home source
STUB_LOG="$WORK/cargo.log" STUB_KEEP="$KEEP"; export STUB_LOG STUB_KEEP
path="$PATH"
PATH="$WORK/stubs:$PATH"
installs "builds from source" missing --db memory
says "from source"
expect "cargo built the server" grep -q "keep-server --locked --features local-embeddings" "$STUB_LOG"
uninstall --purge || fail "uninstalls"
: >"$STUB_LOG"
installs "builds from source when asked" good --db memory --source
expect "cargo built the server" [ -s "$STUB_LOG" ]
uninstall --purge || fail "uninstalls"
PATH="$path"
refuses "an unreachable download is an error" http://127.0.0.1:9 --db memory
main_home

if [ -n "$POSTGRES" ]; then
  echo "== an existing Postgres of your own"
  another_home external
  installs "installs" good --db external --postgres-url "$POSTGRES" --user alex
  remember milk "Alex buys oat milk."
  installs "an upgrade" good
  expect "keeps Postgres" [ "$(setting KEEP_STORAGE)" = postgres-vector ]
  expect "keeps its address" [ "$(setting KEEP_POSTGRES_URL)" = "$POSTGRES" ]
  expect "makes no database file" [ ! -e "$HOME/.keep/keep.db" ]
  expect "remembers" recalls milk "oat milk"
  refuses "SQLite needs an extra flag" good --db sqlite
  expect "remembers" recalls milk "oat milk"
  uninstall --purge || fail "uninstalls"
  main_home
fi

if [ "$BUNDLED" = yes ]; then
  echo "== an existing Postgres in Docker"
  another_home bundled
  installs "installs" good --db vector --user alex
  remember bread "Alex bakes rye bread."
  address="$(setting KEEP_POSTGRES_URL)"
  installs "an upgrade" good
  expect "keeps Postgres" [ "$(setting KEEP_STORAGE)" = postgres-vector ]
  expect "keeps its address" [ "$(setting KEEP_POSTGRES_URL)" = "$address" ]
  expect "remembers" recalls bread "rye bread"
  uninstall || fail "uninstalls"
  installs "installs after an uninstall" good --user alex
  expect "finds the earlier Postgres" [ "$(setting KEEP_STORAGE)" = postgres-vector ]
  expect "remembers" recalls bread "rye bread"
  uninstall --purge || fail "uninstalls"
  main_home
fi

echo "== uninstall and delete everything"
uninstall --purge || fail "uninstalls"
expect "Keep has exited" stopped
expect "nothing is left" [ ! -e "$HOME/.keep" ]

rm -rf "$WORK"
echo "All installer checks passed."
