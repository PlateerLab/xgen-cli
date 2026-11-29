#!/bin/bash
# Quota-aware driver: runs Terminal-Bench tasks one at a time through Harbor and the agy
# bridge. Before each task it probes the bridge with a tiny request; on HTTP 429 (agy quota)
# it waits and probes again. A task that ended with rate_limited is queued again (max 3).
# Usage: bench/harbor/rerun.sh <task-list-file> <jobs-dir> [port]
LIST=$1 OUT=$2 PORT=${3:-18765}
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT"
probe() {
  curl -s -o /dev/null -w '%{http_code}' -m 200 "http://127.0.0.1:$PORT/v1/chat/completions" \
    -H 'content-type: application/json' \
    -d '{"model":"gemini-3.8-flash-low","messages":[{"role":"system","content":"Return JSON {\"ok\":true}."},{"role":"user","content":"ping"}]}'
}
wait_quota() {
  while :; do
    code=$(probe)
    [ "$code" = 200 ] && return
    echo "$(date '+%F %T') probe=$code, waiting 10m" >&2
    sleep 600
  done
}
declare -A tries
mapfile -t queue < "$LIST"
while [ ${#queue[@]} -gt 0 ]; do
  task=${queue[0]}; queue=("${queue[@]:1}")
  tries[$task]=$(( ${tries[$task]:-0} + 1 ))
  wait_quota
  name="$task-try${tries[$task]}"
  echo "$(date '+%F %T') start $name" >&2
  PYTHONPATH="$HERE" harbor run -d terminal-bench/terminal-bench-2-1 \
    --agent-import-path xgen_agent:XgenAgent -m gemini-3.8-flash-low \
    -i "terminal-bench/$task" -n 1 -y -o "$OUT" --job-name "$name" >"$OUT/$name.log" 2>&1
  if cat "$OUT/$name"/*/agent/xgen.*.std* 2>/dev/null | grep -q 'rate_limited'; then
    echo "$(date '+%F %T') $name hit quota" >&2
    [ "${tries[$task]}" -lt 3 ] && queue+=("$task")
  fi
done
echo "$(date '+%F %T') done" >&2
