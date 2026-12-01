// The README's "after" demo: an agent's five-step task on the example app over real MCP, with
// `answer-dialog` playing the person who allows the deletion. Prints every call with its arguments,
// its reply and how long it took, as JSON lines, so the numbers in the README can be measured
// again. `--pause <ms>` waits between calls so the recording can be watched; the timings are
// those of the calls alone.
//
// Usage: node demo.mjs <ui-sdk-mcp> <answer-dialog> [--pause ms]   (app started with UI_SDK_AGENT=1)
import { spawn } from "node:child_process"
import { sleep, start } from "./mcp-client.mjs"

const [mcpBin, answerBin, ...rest] = process.argv.slice(2)
if (!answerBin) {
  console.error("usage: node demo.mjs <ui-sdk-mcp> <answer-dialog> [--pause ms]")
  process.exit(2)
}
const pause = rest[0] === "--pause" ? Number(rest[1]) : 0
const t0 = performance.now()
const print = (o) => console.log(JSON.stringify({ t: Math.round(performance.now() - t0), ...o }))

const call = async (name, args) => {
  await sleep(pause)
  print({ event: "call", tool: name, args })
  const start = performance.now()
  const m = await request("tools/call", { name, arguments: { window: "main", ...args } }).reply
  const ms = Math.round(performance.now() - start)
  const text = m.result?.content?.[0]?.text ?? JSON.stringify(m)
  print({ event: "reply", tool: name, ms, chars: text.length, text })
  return JSON.parse(text)
}

const { mcp, request } = await start(mcpBin, [], "demo", (tools) =>
  tools.find((t) => t.name === "act")?.inputSchema?.properties?.window?.enum?.includes("main"),
)
print({ event: "ready" })

await call("snapshot", {})
// Two `act`s instead of one so each part can be seen in the recording; one would do.
const general = await call("act", {
  steps: [
    { ref: "Project name", action: "setValue", args: ["Atlas"] },
    { ref: "Region", action: "setValue", args: ["US East (Virginia)"] },
  ],
})
const notifications = await call("act", {
  steps: [
    { ref: "Settings", action: "setValue", args: ["Notifications"] },
    { ref: "Weekly digest", action: "setChecked", args: [true] },
  ],
})
const edit = { ok: general.ok === true && notifications.ok === true }
// The person: waits for the native dialog and presses "Allow" (Tab and space) once it is enabled.
const person = spawn(answerBin, ["yes", "1"], { stdio: "ignore" })
const answered = new Promise((r) => person.on("exit", r))
const del = await call("act", { steps: [{ ref: "Delete project", action: "press" }] })
const code = await answered
print({ event: "done", ok: edit.ok === true && del.ok === true && code === 0 })
await sleep(pause)
mcp.stdin.end()
process.exit(edit.ok === true && del.ok === true && code === 0 ? 0 : 1)
