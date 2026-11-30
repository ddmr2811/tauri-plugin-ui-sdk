# tauri-plugin-ui-sdk-api

> **Unofficial.** Not affiliated with, endorsed by, or sponsored by Vercel or Vercel Labs.

The page side of [`tauri-plugin-ui-sdk`](https://crates.io/crates/tauri-plugin-ui-sdk): connects the `agent` from [UI SDK](https://github.com/vercel-labs/ui)'s `createAgent` to the Tauri plugin, so a local MCP agent can drive the app.

```sh
npm install tauri-plugin-ui-sdk-api
```

```ts
import { createAgent } from "@ui-sdk/vue/agent" // or @ui-sdk/react/agent, @ui-sdk/svelte/agent
import { confirm, connect } from "tauri-plugin-ui-sdk-api"

const allow = (step, { signal }) =>
  !step.confirm || confirm(step.confirm, { title: "An agent asks for your permission", yes: "Allow", no: "Deny", signal })

await connect(createAgent({ allow }))
```

- `connect(agent)`: sends the agent's tools to the plugin and answers its calls.
- `confirm(text, options)`: asks the person with a native dialog, outside the webview, for steps marked with `data-agent-confirm`. Needs `"ui-sdk:allow-confirm"`.

See the [repository](https://github.com/ddmr2811/tauri-plugin-ui-sdk) for setup and the security model. Licensed under [Apache-2.0](LICENSE). See [NOTICE](NOTICE).
