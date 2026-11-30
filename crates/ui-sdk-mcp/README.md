# ui-sdk-mcp

> **Unofficial.** Not affiliated with, endorsed by, or sponsored by Vercel or Vercel Labs. This is not UI SDK's own MCP server.

stdio MCP server that lets a local agent (Claude Code, Codex…) drive a running Tauri app that uses [`tauri-plugin-ui-sdk`](https://crates.io/crates/tauri-plugin-ui-sdk) and [UI SDK](https://github.com/vercel-labs/ui), without screenshots.

```sh
cargo install ui-sdk-mcp
ui-sdk-mcp install path/to/my-app          # shows a diff and asks before writing
claude mcp add ui-sdk -- ui-sdk-mcp
```

- `ui-sdk-mcp`: the MCP server. It finds the app started with `UI_SDK_AGENT=1` and publishes its tools.
- `ui-sdk-mcp install <app>`: adds the plugin, the capability and `connect(agent)` to a Tauri app.
- `ui-sdk-mcp --record flow.json` and `ui-sdk-mcp replay flow.json`: record an agent session and replay it as a UI test.

Setup, the security model and its limits: see the [repository](https://github.com/ddmr2811/tauri-plugin-ui-sdk).

Licensed under [Apache-2.0](LICENSE). See [NOTICE](NOTICE).
