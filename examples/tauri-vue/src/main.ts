import "@ui-sdk/core/web.css"
import "./style.css"
import { invoke } from "@tauri-apps/api/core"
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow"
import { createAgent } from "@ui-sdk/vue/agent"
import { confirm, connect } from "tauri-plugin-ui-sdk-api"
import { createApp } from "vue"
import { askThePerson } from "../../shared/allow"
import { showAgentLog } from "../../shared/log-panel"
import App from "./App.vue"

createApp(App).mount("#app")

showAgentLog(invoke)

// The `allow` hook, with comments, is in examples/shared/allow.ts.
const timeout = (await invoke<number | null>("confirm_timeout_ms")) ?? undefined
const agent = createAgent({ timeout, allow: askThePerson(confirm, getCurrentWebviewWindow().label) })
await connect(agent)
