// Records e2e/flow.json: acts as an agent over MCP with `ui-sdk-mcp --record` against the freshly
// started example app (UI_SDK_AGENT=1), and `answer-dialog` says yes to the confirmation. The
// `ref`s come from the `snapshot`, as an agent would do; recording turns them into labels.
//
// Usage: node record.mjs <ui-sdk-mcp> <answer-dialog> <flow.json>
import { spawn } from "node:child_process"
import { readFileSync } from "node:fs"
import { createInterface } from "node:readline"

const [mcpBin, answerBin, out] = process.argv.slice(2)
// The same value live.sh passes with --secret: it must never end up in the file.
const SECRET = "s3cr3t-flow-0815"
const mcp = spawn(mcpBin, ["--record", out], { stdio: ["pipe", "pipe", "inherit"] })
const waiting = new Map()
let next = 1
createInterface({ input: mcp.stdout }).on("line", (line) => {
  const m = JSON.parse(line)
  waiting.get(m.id)?.(m)
})
const request = (method, params) => {
  const id = next++
  mcp.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`)
  return new Promise((r) => waiting.set(id, r))
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const call = async (name, args) => {
  const m = await request("tools/call", { name, arguments: args })
  return JSON.parse(m.result?.content?.[0]?.text ?? "null")
}

await request("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "record", version: "0" } })
mcp.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`)
for (let i = 0; ; i++) {
  const tools = (await request("tools/list", {})).result?.tools ?? []
  if (tools.find((t) => t.name === "act")?.inputSchema?.properties?.window?.enum?.includes("overlay")) break
  if (i > 45) throw new Error("the app does not publish its tools")
  await sleep(2000)
}

const snap = await call("snapshot", { window: "main" })
const ref = (label) => snap.find((c) => c.label === label).ref
await call("query", { window: "main", within: ref("Region") })
await call("act", {
  window: "main",
  steps: [
    { ref: ref("Project name"), action: "setValue", args: ["Atlas"] },
    { ref: ref("Region"), action: "setValue", args: ["US East (Virginia)"] },
  ],
})
await call("act", { window: "main", steps: [{ ref: ref("API key"), action: "setValue", args: [SECRET] }] })
const overlay = await call("snapshot", { window: "overlay" })
await call("act", {
  window: "overlay",
  steps: [{ ref: overlay.find((c) => c.label === "Project name").ref, action: "setValue", args: ["Overlay"] }],
})
const person = spawn(answerBin, ["yes", "1"], { stdio: "inherit" })
const answered = new Promise((r) => person.on("exit", r))
const deleted = await call("act", { window: "main", steps: [{ ref: ref("Delete project"), action: "press" }] })
await answered
await call("snapshot", { window: "main" })
mcp.stdin.end()

const file = readFileSync(out, "utf8")
const ok = deleted?.ok === true && !file.includes(SECRET) && JSON.parse(file).steps.length === 8
console.log(JSON.stringify({ step: "record", ok, steps: JSON.parse(file).steps.length, deleted: deleted?.ok }))
process.exit(ok ? 0 : 1)
