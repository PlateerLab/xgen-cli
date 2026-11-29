#!/bin/bash
# Runs inside the task container.
# Args: <bin-dir> <logs-dir> <port> <model> <turns> <shell 0|1> <resumes> [prompt-limit]
BIN=$1 LOGS=$2 PORT=$3 MODEL=$4 TURNS=$5 SHELL_EXEC=$6 RESUMES=$7 PROMPT_LIMIT=${8:-}
"$BIN/forward" "$PORT" "gateway:$PORT" 2>"$LOGS/forward.log" &
sleep 1
export XGEN_CONFIG_HOME=/tmp/xgen-bench-config
mkdir -p "$XGEN_CONFIG_HOME" && chmod 700 "$XGEN_CONFIG_HOME"
export XGEN_OPENAI_INFERENCE_TIMEOUT=300 XGEN_OPENAI_MAX_OUTPUT_TOKENS=4096
# Builds with ADR-0097 fit the planning context to the bridge's agy prompt limit.
if [ -n "$PROMPT_LIMIT" ]; then export XGEN_OPENAI_MAX_PROMPT_BYTES=$PROMPT_LIMIT; fi
COMMON=(--workspace "$PWD" --base-url "http://127.0.0.1:$PORT/v1" --response-format json_object
  --allow-dir . --allow-read --allow-write --allow-execute --allow-path-executables
  --allow-remote-model-egress --max-ticks 1024)
if [ "$SHELL_EXEC" = 1 ]; then
  for s in bash sh; do p=$(command -v $s) && COMMON+=(--allow-executable "$s=$p"); done
fi
"$BIN/xgen" run "${COMMON[@]}" --model "$MODEL" --max-model-turns "$TURNS" "$(cat "$LOGS/goal.txt")" \
  >"$LOGS/xgen.0.stdout" 2>"$LOGS/xgen.0.stderr"
rc=$?
echo "attempt=0 rc=$rc" >>"$LOGS/xgen.exits"
run_id=$(cat "$LOGS/xgen.0.stdout" "$LOGS/xgen.0.stderr" | grep -o "run_id=run-[0-9a-f]*" | head -1 | cut -d= -f2)
i=0
while [ "$rc" = 30 ] && [ -n "$run_id" ] && [ "$i" -lt "$RESUMES" ]; do
  i=$((i + 1))
  # A transport-unknown model call is a durable recovery boundary: inspect it, discard the
  # exact call (as a user would with `xgen recover`), then resume. Effect recovery is left alone.
  report=$("$BIN/xgen" recover "$run_id" 2>>"$LOGS/xgen.recover.log")
  echo "$report" >>"$LOGS/xgen.recover.log"
  case "$report" in *'"effect_recovery_required":true'*) break ;; esac
  call=$(echo "$report" | grep -o '"active_call":{"call_id":"[^"]*","status":{"status":"unknown"' | grep -o 'model-call-[0-9a-f]*')
  head=$(echo "$report" | grep -o '"journal_head_digest":"[^"]*"' | cut -d'"' -f4)
  [ -n "$call" ] && [ -n "$head" ] || break
  "$BIN/xgen" recover "$run_id" --discard-model-call "$call" --expected-journal-head "$head" \
    >>"$LOGS/xgen.recover.log" 2>&1 || break
  "$BIN/xgen" resume "${COMMON[@]}" "$run_id" >"$LOGS/xgen.$i.stdout" 2>"$LOGS/xgen.$i.stderr"
  rc=$?
  echo "attempt=$i rc=$rc" >>"$LOGS/xgen.exits"
done
cp -r "${XDG_STATE_HOME:-$HOME/.local/state}/xgen-cli" "$LOGS/state" 2>/dev/null
exit 0
