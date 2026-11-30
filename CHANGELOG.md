# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/) (before 1.0, a minor bump may break things).

## [0.1.0] - 2026-11-30

First public release: `tauri-plugin-ui-sdk`, `tauri-plugin-ui-sdk-core` and `ui-sdk-mcp` on crates.io, `tauri-plugin-ui-sdk-api` on npm. Tested with UI SDK `0.1.0-beta.20` and Tauri 2.13.

### Added

- Bridge between a local MCP client and a Tauri 2 app built with UI SDK: the agent gets the page's own `snapshot`, `query` and `act` tools, with UI SDK's schema, over stdio → loopback TCP → the WebView.
- `changes`: what changed since the agent's last call, with `since`, `wait` and per-client cursors.
- Mutual HMAC authentication with a per-launch token kept in a user-only discovery file (Unix and Windows).
- Off by default: the `agent` Cargo feature plus `UI_SDK_AGENT=1`.
- `confirm`: a native confirmation dialog (GTK on Linux, TaskDialog on Windows) for steps marked `data-agent-confirm`, safe against stray keys, one per app, with a cooldown.
- Several windows with `Builder::webviews([...])` and a required `window` argument.
- The app's log of what the agent did (`UiSdk::log` and the `log` command), with private data failing closed.
- `ui-sdk-mcp install`: adds the plugin to an existing app, showing a diff and asking first, and prints or writes the MCP configuration for Claude Code and Codex.
- `ui-sdk-mcp --record` and `ui-sdk-mcp replay`: record an agent's session and replay it as a UI test, by label, without private arguments.
- Example apps in Vue, React and Svelte, with an end-to-end test over real MCP.

[0.1.0]: https://github.com/ddmr2811/tauri-plugin-ui-sdk/releases/tag/v0.1.0
