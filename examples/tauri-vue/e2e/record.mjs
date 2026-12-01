// Records e2e/flow.json: acts as an agent over MCP with `ui-sdk-mcp --record` against the freshly
// started example app (UI_SDK_AGENT=1), and `answer-dialog` says yes to the confirmation. The
// `ref`s come from the `snapshot`, as an agent would do; recording turns them into labels.
//
// Usage: node record.mjs <ui-sdk-mcp> <answer-dialog> <flow.json>
import { spawn } from "node:child_process"
import { readFileSync } from "node:fs"
import { sleep, start } from "./mcp-client.mjs"

const [mcpBin, answerBin, out] = process.argv.slice(2)
// The same value live.sh passes with --secret: it must never end up in the file.
const SECRET = "s3cr3t-flow-0815"
const { mcp, request } = await start(mcpBin, ["--record", out], "record", (tools) =>
  tools.find((t) => t.name === "act")?.inputSchema?.properties?.window?.enum?.includes("overlay"),
)
const call = async (name, args) => {
  const m = await request("tools/call", { name, arguments: args }).reply
  return JSON.parse(m.result?.content?.[0]?.text ?? "null")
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
