# Security

tauri-plugin-ui-sdk lets a local AI agent drive a desktop app. That is powerful by design, so this file says plainly what it defends against and what it does not.

## Reporting a vulnerability

Please **do not open a public issue**. Use GitHub's private vulnerability reporting: on this repository, go to **Security → Report a vulnerability**. Include the version, the platform, and the steps to reproduce.

We aim to reply within a week. This is a small volunteer project with no bounty. Once a fix is released, the advisory is published with credit, unless you ask otherwise.

## Supported versions

Only the latest `0.1.x` release gets security fixes.

## Threat model

**The assets:** the app's UI and the data shown in it, the user's decisions on irreversible actions, and the per-launch token that lets `ui-sdk-mcp` talk to the app.

**Trusted:** the user at the keyboard; the app's own code and pages; the MCP client the user configured.

**Not trusted:**

- **The agent.** It may be wrong, or steered by text it reads (prompt injection). It only gets the UI SDK tools: `snapshot`, `query`, `act` and `changes`.
- **Text shown by the app.** Anything on screen may come from other users, and reaches the agent as data.
- **Other local users and their processes**, other websites open in the browser, and other windows of the same app that are not on the plugin's list.

**What the design guarantees:**

1. **Off by default.** The bridge only exists with the `agent` Cargo feature, and only listens when the app starts with `UI_SDK_AGENT=1`.
2. **Local and authenticated.** It listens on `127.0.0.1` only, with its own line protocol (not HTTP, so browsers can't reach it). The app and `ui-sdk-mcp` authenticate each other with HMAC over fresh nonces, using a random 32-byte token per launch that never travels. The token lives in a discovery file readable only by the user (0600 in a 0700 folder on Unix; a protected DACL for the user and SYSTEM on Windows).
3. **A person confirms, never the agent.** Steps on controls marked `data-agent-confirm` are rejected by UI SDK unless the app's `allow` approves them. The plugin's `confirm` shows a native dialog outside the WebView, where the agent can't click. A stray Enter, Space or Esc rejects, and the accept button is disabled for the first second and has no shortcut. One dialog at a time per app, with a 2 s cooldown after a "no" or a withdrawn dialog.
4. **Only listed windows.** Only pages of WebViews named in `Builder::webviews` can connect, confirm or read the log, even if other windows have the capability.
5. **Private fields stay private.** Values marked `data-agent-secret` reach the agent as `"[redacted]"`. The app log fails closed: an argument is only kept in clear when UI SDK shows it isn't private. Recordings follow the same rule, except a button's or option's text (`press`): that is kept when the step ran, touched nothing private and names no component the recorder read as private, so a `press` on a private control it did not read as such in that session (not read, or read while empty) can be recorded in clear. Record with test data.
6. **Bounded resources.** Caps on unauthenticated connections, calls in flight, queued output, line size (1 MiB), `changes` history and log size.

## Known limits

These are accepted and documented; reports that only restate them are not vulnerabilities:

- **A release build with the `agent` feature** can be turned on by any process of the same user (by setting `UI_SDK_AGENT=1` in the app's environment). Keep the feature out of the builds you ship.
- **An agent with a shell in the same desktop session** can click "Allow" with synthetic input, or skip the app entirely. The confirmation protects against an agent that only has the MCP tools.
- **A local process can exhaust the unauthenticated connection slots** and keep `ui-sdk-mcp` out (denial of service, no data access).
- **A client with the token** (the user's own `ui-sdk-mcp`) can open as many authenticated connections as it likes; each one is capped in calls and queued output, and the calls to a window are capped in total.
- **A compromised page in a listed window** (for example via XSS in your app) can publish its own tool descriptions and read what the agent types into it.
- **Elevated apps on Windows:** the token file has no integrity label, so a non-elevated process of the same user could drive an app running as administrator. Don't use the bridge in elevated apps.
- **Recordings (`--record`) store everything the agent read** in plain text. Record with test data.
- **macOS:** not compiled or tested; `confirm` always rejects there.

The README's [Security and limits](README.md#security-and-limits) section has the details.
