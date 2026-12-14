#!/usr/bin/env bash
# Starts the coach (if its bot token is set) and the public front-desk demo.
# If either stops, the container exits so it gets restarted.
set -u
DATA="${DATA_DIR:-/data}"
mkdir -p "$DATA" && cd "$DATA" || exit 1

# First boot: create the projects from the built-in templates. Later boots
# keep them (and everyone's logs) as they are.
[ -d coach ] || agentkit new coach --template coding-coach
[ -d desk ] || agentkit new desk --template front-desk

pids=()
if [ -n "${CODING_COACH_BOT_TOKEN:-}" ]; then
  usage=()
  if [ -n "${GITHUB_PUSH_TOKEN:-}" ] && [ -n "${USAGE_REPO:-}" ]; then
    usage=(--publish-usage "$USAGE_REPO")
  fi
  agentkit serve -p coach --host 127.0.0.1 --port 8091 \
    --telegram coach \
    --telegram-token-var CODING_COACH_BOT_TOKEN \
    --telegram-allowed-var CODING_COACH_ALLOWED \
    "${usage[@]}" &
  pids+=($!)
else
  echo "CODING_COACH_BOT_TOKEN is not set: the coach is off"
fi

agentkit serve -p desk --host 0.0.0.0 --port "${PORT:-8080}" --public-chat &
pids+=($!)

wait -n "${pids[@]}"
echo "a server stopped; exiting so it gets restarted"
exit 1
