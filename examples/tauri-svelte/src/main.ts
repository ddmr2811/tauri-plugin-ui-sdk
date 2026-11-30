import "@ui-sdk/core/web.css"
import "./style.css"
import { invoke } from "@tauri-apps/api/core"
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow"
import { createAgent } from "@ui-sdk/svelte/agent"
import { mount } from "svelte"
import { confirm, connect } from "tauri-plugin-ui-sdk-api"
import { askThePerson } from "../../shared/allow"
import { showAgentLog } from "../../shared/log-panel"
import App from "./App.svelte"

mount(App, { target: document.getElementById("app")! })
showAgentLog(invoke)

const timeout = (await invoke<number | null>("confirm_timeout_ms")) ?? undefined
const agent = createAgent({ timeout, allow: askThePerson(confirm, getCurrentWebviewWindow().label) })
await connect(agent)
