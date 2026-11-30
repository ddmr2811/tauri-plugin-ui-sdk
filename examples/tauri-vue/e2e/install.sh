#!/bin/bash
# Tests `ui-sdk-mcp install` the way someone installing from crates.io and npm would use it.
# Copies the example out of the repo, strips what the installer adds (strip-plugin.sh) and
# installs it without `--repo`: "n" writes nothing, a second pass changes nothing and no paths
# from this machine are left. Then it simulates the registry ([patch.crates-io] and the
# `npm pack` package), builds the copy and replays the recorded flow against it under Xvfb.
# Usage: `bash examples/tauri-vue/e2e/install.sh` from a clone (needs WebKitGTK and xvfb-run).
set -u
cd "$(dirname "$0")/../../.."
REPO=$PWD
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
APP=$T/app/examples/tauri-vue
MCP=$REPO/target/debug/ui-sdk-mcp
ANSWER=$REPO/examples/tauri-vue/e2e/answer-dialog/target/debug/answer-dialog
fail=0

echo "== copy of the example outside the repo, without the plugin"
mkdir -p "$APP" && cp -r examples/shared "$T/app/examples/"
tar cf - -C examples/tauri-vue --exclude=node_modules --exclude=dist --exclude=e2e --exclude=gen . | tar xf - -C "$APP"
# A standalone app: without the repo's workspace and with another name (crate and productName), to
# share target/ without overwriting the example and so that the replay goes to this app and not
# another open one.
sed -i 's/"productName": "[^"]*"/"productName": "ui-sdk-installed-app"/' "$APP/src-tauri/tauri.conf.json"
sed -i 's/^name = .*/name = "ui-sdk-installed-app"/; s/^version.workspace = true/version = "0.1.0"/;
  s/^edition.workspace = true/edition = "2024"/; s/^license.workspace = true/license = "Apache-2.0"/' "$APP/src-tauri/Cargo.toml"
printf '\n[workspace]\n' >>"$APP/src-tauri/Cargo.toml"
cp Cargo.lock "$APP/src-tauri/"
bash examples/tauri-vue/e2e/strip-plugin.sh "$APP" || { echo "result (install): FAIL (strip-plugin.sh)"; exit 1; }

{ cargo build -q -p ui-sdk-mcp &&
  cargo build -q --manifest-path examples/tauri-vue/e2e/answer-dialog/Cargo.toml; } || exit 1
tree() { (cd "$APP" && find . -type f -print0 | sort -z | xargs -0 md5sum | md5sum); }

echo "== answer \"n\": nothing is written"
before=$(tree)
echo n | "$MCP" install "$APP" --webviews main,overlay --write-mcp claude >/tmp/install-n.txt || fail=1
grep -q "Nothing was written" /tmp/install-n.txt && [ "$(tree)" = "$before" ] ||
  { echo "\"n\" changed something"; fail=1; }
echo "== ui-sdk-mcp install --yes, without --repo"
"$MCP" install "$APP" --webviews main,overlay --yes --write-mcp claude || fail=1
echo "== second pass: nothing to change"
"$MCP" install "$APP" --webviews main,overlay --yes >/tmp/install-2.txt || fail=1
grep -q "^app: nothing to change" /tmp/install-2.txt || { echo "the second pass changes something"; fail=1; }
echo "== from the registry and without paths from this machine"
grep -qxF 'tauri-plugin-ui-sdk = { version = "0.1.0", features = ["agent"] }' "$APP/src-tauri/Cargo.toml" &&
  grep -qF '"tauri-plugin-ui-sdk-api": "^0.1.0"' "$APP/package.json" &&
  grep -qF '"command": "ui-sdk-mcp"' "$APP/.mcp.json" && grep -qF '"UI_SDK_APP": "ui-sdk-installed-app"' "$APP/.mcp.json" ||
  { echo "does not install from the registry"; fail=1; }
! grep -nE "$REPO|$HOME|$T|/home/|/tmp/" "$APP/src-tauri/Cargo.toml" "$APP/package.json" "$APP/.mcp.json" ||
  { echo "wrote paths from this machine"; fail=1; }

echo "== the simulated registry: [patch.crates-io] and the packed npm package"
TGZ=$(cd guest-js && npm ci --no-audit --no-fund >/dev/null && npm pack --silent --pack-destination "$T" | tail -1)
[ -n "$TGZ" ] && [ -f "$T/$TGZ" ] || { echo "result (install): FAIL (npm pack of guest-js)"; exit 1; }
sed -i "s|\"tauri-plugin-ui-sdk-api\": \"^0.1.0\"|\"tauri-plugin-ui-sdk-api\": \"file:$T/$TGZ\"|" "$APP/package.json"
printf '\n[patch.crates-io]\ntauri-plugin-ui-sdk = { path = "%s" }\ntauri-plugin-ui-sdk-core = { path = "%s" }\n' \
  "$REPO/crates/tauri-plugin-ui-sdk" "$REPO/crates/tauri-plugin-ui-sdk-core" >>"$APP/src-tauri/Cargo.toml"
{ (cd "$APP" && npm install --no-audit --no-fund >/dev/null && npx vue-tsc --noEmit && npx vite build >/dev/null) &&
  CARGO_TARGET_DIR=$REPO/target cargo build -q --manifest-path "$APP/src-tauri/Cargo.toml"; } ||
  { echo "result (install): FAIL (the installed copy does not build)"; exit 1; }

echo "== the recorded flow against the installed copy; the user says Yes"
xvfb-run -a -s "-screen 0 1280x1024x24" bash -c '
  UI_SDK_AGENT=1 "$1" >/tmp/install-app.log 2>&1 & app=$!
  export UI_SDK_APP=ui-sdk-installed-app
  "$2" yes 1 >/tmp/install-user.txt 2>&1 & person=$!
  timeout 120 "$3" replay examples/tauri-vue/e2e/flow.json --secret "API key#1=s3cr3t-flow-0815"; code=$?
  wait $person || code=1
  kill $app; exit $code' _ "$REPO/target/debug/ui-sdk-installed-app" "$ANSWER" "$MCP" || fail=1
echo "result (install): $([ $fail = 0 ] && echo PASS || echo FAIL)"
exit $fail
