#!/bin/sh
# Repo checks. The plugin needs WebKitGTK to build on Linux; without it, it is checked for
# Windows (PLUGIN_TARGET), like the example app and the Windows code of
# tauri-plugin-ui-sdk-core (with its tests).
set -eu
cd "$(dirname "$0")/.."
PLUGIN_TARGET=${PLUGIN_TARGET:-x86_64-pc-windows-msvc}

# Each package carries its own copy of LICENSE and NOTICE (crates.io and npm don't see the root).
for d in crates/*/ guest-js/; do cmp -s LICENSE "$d/LICENSE" && cmp -s NOTICE "$d/NOTICE" || { echo "$d: LICENSE or NOTICE differ from the root"; exit 1; }; done
cargo fmt --all --check
cargo clippy -p ui-sdk-mcp -p tauri-plugin-ui-sdk-core --all-targets -- -D warnings
cargo test -p tauri-plugin-ui-sdk-core -p ui-sdk-mcp
(cd guest-js && npm ci --prefer-offline --no-audit --no-fund && npx tsc --noEmit && npm test)
# The example's three frontends (the app embeds the Vue one unless TAURI_CONFIG says otherwise, see live.sh).
for f in vue react svelte; do (cd examples/tauri-$f && npm ci --prefer-offline --no-audit --no-fund && npm run build); done
cargo clippy -p tauri-plugin-ui-sdk-core -p tauri-plugin-ui-sdk -p ui-sdk-tauri-vue-example --all-targets --all-features --target "$PLUGIN_TARGET" -- -D warnings
echo "check.sh: all green"
