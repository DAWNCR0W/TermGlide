#!/usr/bin/env bash
# An image may need a cold Chrome launch. Retry only a timed-out startup,
# with a new isolated profile. Never retry a failed browser test here.
set -euo pipefail

cargo build --locked -p termglide
for attempt in 1 2; do
    report=$(./target/debug/termglide doctor)
    if jq -e '.external_chrome.status == "ready"' >/dev/null <<< "$report"; then
        jq -r '.external_chrome.browser_version.product' <<< "$report"
        exit 0
    fi
    error=$(jq -r '.external_chrome.error // .external_chrome.status' <<< "$report")
    printf 'Chrome preflight %d failed: %s\n' "$attempt" "$error" >&2
    if [[ "$attempt" == 2 || "$error" != *"browser startup timeout"* ]]; then
        exit 1
    fi
    sleep 2
done
