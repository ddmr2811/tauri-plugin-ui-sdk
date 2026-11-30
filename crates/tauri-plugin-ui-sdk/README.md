# tauri-plugin-ui-sdk

> **Unofficial.** Not affiliated with, endorsed by, or sponsored by Vercel or Vercel Labs.

Tauri 2 plugin that lets a local MCP agent (Claude Code, Codex…) drive the UI of an app built with [UI SDK](https://github.com/vercel-labs/ui), without screenshots. The page connects its UI SDK `agent` with [`tauri-plugin-ui-sdk-api`](https://www.npmjs.com/package/tauri-plugin-ui-sdk-api), and [`ui-sdk-mcp`](https://crates.io/crates/ui-sdk-mcp) exposes its `snapshot`, `query`, `act` and `changes` tools over MCP.

```toml
[dependencies]
tauri-plugin-ui-sdk = "0.1"

[features]
# Off by default: build with `--features agent` only where you want the bridge.
agent = ["tauri-plugin-ui-sdk/agent"]
```

```rust
tauri::Builder::default()
    .plugin(tauri_plugin_ui_sdk::init()) // the "main" webview
```

Without the `agent` feature the plugin does nothing. With it, the local transport only opens when the app starts with `UI_SDK_AGENT=1`. Grant `"ui-sdk:default"` in the capability of that window.

Setup, the security model and its limits: see the [repository](https://github.com/ddmr2811/tauri-plugin-ui-sdk).

Licensed under [Apache-2.0](LICENSE). See [NOTICE](NOTICE).
