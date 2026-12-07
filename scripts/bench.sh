#!/usr/bin/env bash
# Compare context editing (the normal mode) with a no-edit baseline on the tasks in bench/tasks.
#
#   scripts/bench.sh [--runs N] [--provider P] [--model M] [task ...]
#
# Each run gets a fresh copy of the task in a temp directory: setup.sh builds it, `one -p` works on it,
# check.sh decides pass/fail. Results go to bench/results-<timestamp>.csv.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
runs=1
flags=()
tasks=()
while [ $# -gt 0 ]; do
  case "$1" in
    --runs) runs="$2"; shift 2 ;;
    --provider|--model) flags+=("$1" "$2"); shift 2 ;;
    --demo) flags+=(--demo); shift ;;
    *) tasks+=("$1"); shift ;;
  esac
done
[ ${#tasks[@]} -eq 0 ] && tasks=($(ls "$root/bench/tasks"))
one="$root/target/release/one"
[ -x "$one" ] || (cd "$root" && cargo build --release -q)
out="$root/bench/results-$(date +%Y%m%d-%H%M%S).csv"
echo "task,mode,run,pass,turns,input_tokens,cached_tokens,output_tokens,cost_usd,elapsed_s" > "$out"

for task in "${tasks[@]}"; do
  for mode in edits baseline; do
    for run in $(seq 1 "$runs"); do
      work="$(mktemp -d)"
      (cd "$work" && bash "$root/bench/tasks/$task/setup.sh")
      extra=()
      [ "$mode" = baseline ] && extra+=(--no-context-edits)
      log="$work/.one-stderr.log"
      "$one" -p "$(cat "$root/bench/tasks/$task/task.md")" --cwd "$work" ${flags[@]+"${flags[@]}"} ${extra[@]+"${extra[@]}"} \
        > /dev/null 2> "$log" || true
      pass=0
      (cd "$work" && bash "$root/bench/tasks/$task/check.sh") && pass=1
      session="$(sed -n 's/.* · session \(.*\)$/\1/p' "$log" | head -1 | sed 's/\x1b\[[0-9;]*m//g')"
      meter="$(python3 - "$session/meta.json" <<'PY'
import json, sys
try:
    m = json.load(open(sys.argv[1]))["meter"]
    print(",".join(str(m.get(k, 0)) for k in ["turns", "input_tokens", "cached_tokens", "output_tokens", "cost_usd", "elapsed_s"]))
except Exception:
    print(",,,,,")
PY
)"
      echo "$task,$mode,$run,$pass,$meter" | tee -a "$out"
      rm -rf "$work"
    done
  done
done
echo "results: $out"
python3 - "$out" <<'PY'
import csv, sys, collections
rows = list(csv.DictReader(open(sys.argv[1])))
agg = collections.defaultdict(lambda: [0, 0, 0.0, 0.0])
for r in rows:
    a = agg[r["mode"]]
    a[0] += 1; a[1] += int(r["pass"] or 0)
    a[2] += float(r["input_tokens"] or 0); a[3] += float(r["cost_usd"] or 0)
for mode, (n, p, tok, cost) in agg.items():
    print(f"{mode:9} pass {p}/{n} · input tokens/run {tok/max(n,1):,.0f} · cost/run ${cost/max(n,1):.3f}")
PY
