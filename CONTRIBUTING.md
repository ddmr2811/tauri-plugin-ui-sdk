# Contributing

Thanks for helping. Issues and pull requests are welcome.

## There is no CI

This repository runs no GitHub Actions. The checks below are the project's tests, and **whoever opens a pull request runs them on their own machine first**, then says in the PR what they ran and on which platform.

1. **Repo checks** (format, clippy, unit tests, the guest JS and the three example frontends):

   ```sh
   scripts/check.sh
   ```

   On Linux without WebKitGTK, the plugin and the example app are checked for Windows instead (`PLUGIN_TARGET`, default `x86_64-pc-windows-msvc`; add the target with `rustup target add`).

2. **End-to-end test over real MCP**, if you changed anything that runs (Linux, needs WebKitGTK 4.1 and Xvfb):

   ```sh
   bash examples/tauri-vue/e2e/live.sh            # vue (default), react or svelte
   bash examples/tauri-vue/e2e/install.sh         # if you touched `ui-sdk-mcp install` or packaging
   ```

   Each ends with `result (…): PASS` or `FAIL`. Don't run two at once: they share the X display, `/tmp` and `target/debug`. Set `E2E_DISPLAY` if `:99` is taken.

3. **Windows**, if you changed Windows code: run the unit tests there (`cargo test -p tauri-plugin-ui-sdk-core`) and, if you can, `examples/tauri-vue/e2e/windows/live.ps1`.

## Guidelines

- Keep changes small and focused. The bridge forwards UI SDK; it should not reimplement it.
- Security-sensitive changes (transport, discovery, `confirm`, the log or recording rules) need a test that would catch the mistake they prevent. Report vulnerabilities privately: see [SECURITY.md](SECURITY.md).
- User-facing text and documentation are in English.
- If you change what the agent sees, update the README and, if needed, re-record `examples/tauri-vue/e2e/flow.json` (`e2e/record.mjs`).

## License

By contributing, you agree that your contributions are licensed under [Apache-2.0](LICENSE), like the rest of the project.
