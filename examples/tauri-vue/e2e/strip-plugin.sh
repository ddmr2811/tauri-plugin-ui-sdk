#!/bin/bash
# Removes from the example app (in the folder passed in, a copy or the example itself) what
# `ui-sdk-mcp install` adds: the dependency, the `.plugin(...)`, `ui-sdk:default` in its capability,
# `tauri-plugin-ui-sdk-api` and `connect(agent)`. The rest (the `allow` with `confirm`, the
# self-test, the panel) still uses the plugin, so it does not build until installed. Used by install.sh.
set -eu
APP=$1
sed -i '/^tauri-plugin-ui-sdk = /d' "$APP/src-tauri/Cargo.toml"
# The `.plugin(` ... `)` block as rustfmt leaves it in main.rs.
sed -i '/^        \.plugin($/,/^        )$/d' "$APP/src-tauri/src/main.rs"
sed -i 's/"ui-sdk:default", //' "$APP/src-tauri/capabilities/default.json"
sed -i '/"tauri-plugin-ui-sdk-api"/d' "$APP/package.json"
sed -i 's/^import { confirm, connect } from "tauri-plugin-ui-sdk-api"$/import { confirm } from "tauri-plugin-ui-sdk-api"/; /^await connect(agent)$/d' "$APP/src/main.ts"
! grep -q 'tauri_plugin_ui_sdk::Builder\|^tauri-plugin-ui-sdk\|"ui-sdk:default"\|connect(agent)' \
  "$APP/src-tauri/Cargo.toml" "$APP/src-tauri/src/main.rs" "$APP/src-tauri/capabilities/default.json" "$APP/src/main.ts"
