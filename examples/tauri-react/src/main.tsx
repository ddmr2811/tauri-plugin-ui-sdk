import "@ui-sdk/core/web.css"
import "./style.css"
import { invoke } from "@tauri-apps/api/core"
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow"
import { createAgent } from "@ui-sdk/react/agent"
import { createRoot } from "react-dom/client"
import { confirm, connect } from "tauri-plugin-ui-sdk-api"
import { askThePerson } from "../../shared/allow"
import { showAgentLog } from "../../shared/log-panel"
import { App } from "./App"

createRoot(document.getElementById("app")!).render(<App />)
showAgentLog(invoke)

const timeout = (await invoke<number | null>("confirm_timeout_ms")) ?? undefined
const agent = createAgent({ timeout, allow: askThePerson(confirm, getCurrentWebviewWindow().label) })
await connect(agent)
