#!/usr/bin/env bash
# Sample used space on the workspace volume, including temporary compiler files.
set -eu
file="$RUNNER_TEMP/space-kib"
case "$1" in
  start)
    date +%s > "$RUNNER_TEMP/start-time"
    df -Pk "$GITHUB_WORKSPACE" | awk 'END {print $3}' > "$file"
    (while sleep 5; do df -Pk "$GITHUB_WORKSPACE" | awk 'END {print $3}'; done) >> "$file" 2>/dev/null </dev/null &
    echo $! > "$RUNNER_TEMP/monitor-pid"
    ;;
  stop)
    kill "$(cat "$RUNNER_TEMP/monitor-pid")" 2>/dev/null || true
    df -Pk "$GITHUB_WORKSPACE" | awk 'END {print $3}' >> "$file"
    {
      echo "Revision $GITHUB_SHA · $GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"
      echo "Elapsed $(( $(date +%s) - $(cat "$RUNNER_TEMP/start-time") )) seconds"
      awk 'NR==1 {start=$1} $1>peak {peak=$1} END {printf "Peak extra disk usage (5 s samples) %.1f MiB\n", (peak-start)/1024}' "$file"
    } | tee -a "$GITHUB_STEP_SUMMARY"
    ;;
esac
