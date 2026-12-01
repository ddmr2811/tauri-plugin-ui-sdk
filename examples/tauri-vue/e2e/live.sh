#!/bin/bash
# Live test under Xvfb, with the example app, ui-sdk-mcp and answer-dialog.
# A single command from a clean clone: `bash examples/tauri-vue/e2e/live.sh [vue|react|svelte]`.
# The app is the same (tauri-vue's src-tauri); only the embedded frontend changes, via TAURI_CONFIG.
# Don't run two at once: they share DISPLAY, /tmp and the target/debug binary.
#   b) nobody answers: the self-test (UI_SDK_SELFTEST=1, timeout 5 s); the dialog closes on its own
#      and the user says "No" to the next confirmation.
#   1-7, v, a, c, d, h, r) over real MCP: UI SDK contract, `changes`, several windows, "No",
#      MCP cancellation, "Yes" and the app's log.
#   f) `ui-sdk-mcp replay` of the recorded flow, and that it does not match the already changed app.
set -u
cd "$(dirname "$0")/../../.."
FRONTEND=${1:-vue}
case $FRONTEND in vue | react | svelte) ;; *) echo "usage: live.sh [vue|react|svelte]"; exit 2 ;; esac
export TAURI_CONFIG="{\"build\":{\"frontendDist\":\"../../tauri-$FRONTEND/dist\"}}"
APP=$PWD/target/debug/ui-sdk-tauri-vue-example
MCP=$PWD/target/debug/ui-sdk-mcp
ANSWER=$PWD/examples/tauri-vue/e2e/answer-dialog/target/debug/answer-dialog

echo "== build with the $FRONTEND frontend (log in /tmp/live-build.log)"
{
  (cd guest-js && npm ci --no-audit --no-fund) &&
    (cd examples/tauri-vue && npm ci --no-audit --no-fund) && # mcp-contract.mjs uses its @ui-sdk/core
    (cd examples/tauri-$FRONTEND && npm ci --no-audit --no-fund && npm run build) &&
    cargo build -p ui-sdk-tauri-vue-example -p ui-sdk-mcp &&
    cargo build --manifest-path examples/tauri-vue/e2e/answer-dialog/Cargo.toml
} >/tmp/live-build.log 2>&1 || { tail -30 /tmp/live-build.log; echo "result ($FRONTEND): FAIL (does not build)"; exit 1; }
# The app must embed the requested frontend and not one from another build.
BUNDLE=$(basename examples/tauri-$FRONTEND/dist/assets/index-*.js)
grep -qaF "$BUNDLE" "$APP" || { echo "result ($FRONTEND): FAIL (the app does not embed $BUNDLE)"; exit 1; }
echo "embedded frontend: $FRONTEND ($BUNDLE)"

export DISPLAY=${E2E_DISPLAY:-:99}
Xvfb "$DISPLAY" -screen 0 1280x1024x24 -nolisten tcp >/dev/null 2>&1 &
XVFB=$!
sleep 1
fail=0

# The plugin and example only build where WebKitGTK is: their tests run here, not in check.sh.
echo "== the plugin and selftest tests (log in /tmp/live-plugin-tests.log)"
{
  cargo test -p tauri-plugin-ui-sdk --features agent --lib &&
    cargo test -p ui-sdk-tauri-vue-example --bin ui-sdk-tauri-vue-example
} >/tmp/live-plugin-tests.log 2>&1 || { tail -20 /tmp/live-plugin-tests.log; fail=1; }

echo "== b) nobody answers in 5 s: the dialog closes on its own; on the next one, the user says No"
{ "$ANSWER" gone && "$ANSWER" no 1; } >/tmp/live-selftest-user.txt 2>&1 &
PERSON=$!
UI_SDK_SELFTEST=1 timeout 120 "$APP" 2>/tmp/live-selftest-app.log || fail=1
wait $PERSON || fail=1
echo "user: $(tr '\n' ' ' </tmp/live-selftest-user.txt)"

echo "== 1-7, v, a, c, d, h) real MCP"
UI_SDK_AGENT=1 UI_SDK_LOG_STDERR=1 "$APP" >/tmp/live-agent-app.log 2>&1 &
APP_PID=$!
timeout 240 node examples/tauri-vue/e2e/mcp-contract.mjs "$MCP" "$ANSWER" /tmp/live-agent-app.log || fail=1

kill "$APP_PID" 2>/dev/null
wait "$APP_PID" 2>/dev/null

echo "== f) record the flow again (record.mjs, --record) with a freshly started app: without the secret and equal to the saved one"
FLOW=examples/tauri-vue/e2e/flow.json
SECRET="API key#1=s3cr3t-flow-0815"
rm -f /tmp/flow-new.json
UI_SDK_AGENT=1 "$APP" >/tmp/live-record-app.log 2>&1 &
APP_PID=$!
(cd examples/tauri-vue && timeout 180 node e2e/record.mjs "$MCP" "$ANSWER" /tmp/flow-new.json) || fail=1
node -e 'const fs=require("fs"),u=require("util");const [a,b]=process.argv.slice(1).map(f=>fs.readFileSync(f,"utf8"));
  if(a.includes("s3cr3t")||!u.isDeepStrictEqual(JSON.parse(a),JSON.parse(b))){console.log("the new recording differs from the saved one");process.exit(1)}' \
  /tmp/flow-new.json "$FLOW" || [ "$FRONTEND" = svelte ] || fail=1
kill "$APP_PID" 2>/dev/null
wait "$APP_PID" 2>/dev/null
# The saved one comes from Vue (React gives the same). Svelte lists the tabs first, so with it
# the replay uses what was just recorded.
if [ "$FRONTEND" = svelte ]; then
  grep -q s3cr3t /tmp/flow-new.json && { echo "the new recording contains the secret"; fail=1; }
  FLOW=/tmp/flow-new.json
fi

echo "== f) replay of the flow ($FLOW) with a freshly started app; the user says Yes"
UI_SDK_AGENT=1 "$APP" >/tmp/live-replay-app.log 2>&1 &
APP_PID=$!
"$ANSWER" yes 1 >/tmp/live-replay-user.txt 2>&1 &
PERSON=$!
timeout 120 "$MCP" replay "$FLOW" --secret "$SECRET" || fail=1
wait $PERSON || fail=1
echo "user: $(tr '\n' ' ' </tmp/live-replay-user.txt)"
echo "== f) again on the already changed app: mismatch at step 0 (exit code 1)"
timeout 60 "$MCP" replay "$FLOW" --secret "$SECRET" >/tmp/live-replay-again.txt
code=$?
cat /tmp/live-replay-again.txt | cut -c1-300
[ $code = 1 ] && grep -q '"ok":false,"step":0' /tmp/live-replay-again.txt && ! grep -q s3cr3t /tmp/live-replay-again.txt ||
  { echo "the replay did not notice the difference (exit code $code)"; fail=1; }

kill "$APP_PID" "$XVFB" 2>/dev/null
wait 2>/dev/null
echo "alive: app[$(pgrep -f target/debug/ui-sdk-tauri-vue-example)] mcp[$(pgrep -f target/debug/ui-sdk-mcp)] answer[$(pgrep -f answer-dialog)] xvfb[$(pgrep -f "Xvfb $DISPLAY")]"
echo "result ($FRONTEND): $([ $fail = 0 ] && echo PASS || echo FAIL)"
exit $fail
