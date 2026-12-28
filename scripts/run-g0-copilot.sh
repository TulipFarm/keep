#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

version="${KEEP_G0_VERSION:-5}"
baselines=(full-context recent-window bm25 dense bm25-6k dense-6k notes-grep)
case "$version" in
1)
	suffix=""
	candidate="${KEEP_G0_CANDIDATE:-keep-mk1}"
	;;
2)
	suffix="-v2"
	candidate="${KEEP_G0_CANDIDATE:-keep-mk2}"
	baselines+=(keep-mk1)
	;;
3)
	suffix="-v3"
	candidate="${KEEP_G0_CANDIDATE:-keep-mk3}"
	baselines+=(keep-mk2 keep-mk1)
	;;
4)
	suffix="-v4"
	candidate="${KEEP_G0_CANDIDATE:-keep-mk4}"
	baselines+=(dense-6k-v4 full-context-v4 keep-mk3 keep-mk2)
	;;
5)
	suffix="-v5"
	candidate="${KEEP_G0_CANDIDATE:-keep-mk5}"
	baselines+=(dense-6k-v5 full-context-v5 keep-mk4 keep-mk3 keep-mk2)
	;;
6)
	suffix="-v6"
	candidate="${KEEP_G0_CANDIDATE:-keep-mk6}"
	baselines+=(dense-6k-v6 full-context-v6 keep-mk5 keep-mk4 keep-mk3)
	;;
7)
	suffix="-v7"
	candidate="${KEEP_G0_CANDIDATE:-keep-mk7}"
	baselines+=(dense-6k-v7 full-context-v7 full-context-v6 keep-mk6 keep-mk5 keep-mk4)
	;;
*)
	echo "run-g0-copilot: KEEP_G0_VERSION must be 1, 2, 3, 4, 5, 6 or 7, not $version" >&2
	exit 1
	;;
esac
datasets=(locomo longmemeval-s)
prior_runs=("${KEEP_G0_LOCOMO_RUN:-}" "${KEEP_G0_LONGMEMEVAL_RUN:-}")

die() {
	echo "run-g0-copilot: $*" >&2
	exit 1
}

copilot_bin="${KEEP_COPILOT_BIN:-copilot}"
command -v "$copilot_bin" >/dev/null || die "$copilot_bin not found on PATH; install the GitHub Copilot CLI and sign in"

missing=()
for var in KEEP_POSTGRES_URL KEEP_QDRANT_URL; do
	if [[ -z "$(printenv "$var" || true)" ]]; then
		missing+=("$var")
	else
		echo "set: $var"
	fi
done
((${#missing[@]} == 0)) || die "not set: ${missing[*]} (see docs/benchmarks/running-g0.md)"

export KEEP_MODEL_CACHE="${KEEP_MODEL_CACHE:-$PWD/.keep-models}"
export KEEP_COPILOT_WORKDIR="${KEEP_COPILOT_WORKDIR:-$PWD/target/copilot-work}"
mkdir -p "$KEEP_COPILOT_WORKDIR" results

for i in "${!datasets[@]}"; do
	run="${prior_runs[$i]}"
	[[ -z "$run" || -f "$run/run.json" ]] || die "$run has no run.json"
done

cargo build --release --locked -p keep-bench --features local-embeddings
bench=target/release/keep-bench

for d in "${datasets[@]}"; do
	"$bench" validate-manifest "manifests/g0/$d-copilot$suffix.toml"
done
for i in "${!datasets[@]}"; do
	[[ -z "${prior_runs[$i]}" ]] || continue
	echo
	"$bench" dry-run "manifests/g0/${datasets[$i]}-copilot$suffix.toml"
done

echo
echo "Each run stops once its manifest's budget.max_ai_credits is reached."
read -r -p "Run the internal Copilot G0 now (spends AI credits)? [y/N] " answer
[[ "$answer" == [yY] || "$answer" == [yY][eE][sS] ]] || die "cancelled; nothing was called"

runs=()
for i in "${!datasets[@]}"; do
	d="${datasets[$i]}"
	if [[ -n "${prior_runs[$i]}" ]]; then
		echo "== reusing ${prior_runs[$i]} for $d"
		runs+=("${prior_runs[$i]}")
		continue
	fi
	echo
	echo "== manifests/g0/$d-copilot$suffix.toml"
	log="$KEEP_COPILOT_WORKDIR/run-$d.log"
	"$bench" run "manifests/g0/$d-copilot$suffix.toml" --allow-model-calls | tee "$log"
	dir="$(sed -n 's/^artifacts: //p' "$log" | tail -n 1)"
	[[ -n "$dir" && -f "$dir/run.json" ]] || die "could not find the artifacts of the $d run"
	runs+=("$dir")
done

against=()
for b in "${baselines[@]}"; do against+=(--against "$b"); done

stamp="$(date -u +%Y%m%dT%H%M%SZ)"
for i in "${!datasets[@]}"; do
	out="results/internal-g0-copilot-${datasets[$i]}$suffix-$stamp"
	echo
	echo "== internal comparison: ${datasets[$i]} -> $out"
	status=0
	"$bench" compare --allow-non-canonical --run "${runs[$i]}" \
		--candidate "$candidate" "${against[@]}" --out "$out" || status=$?
	((status == 0 || status == 2)) || die "comparison failed for ${datasets[$i]}"
done
