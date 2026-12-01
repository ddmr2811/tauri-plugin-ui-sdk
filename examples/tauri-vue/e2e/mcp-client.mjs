// What the E2E scripts share: they talk to `ui-sdk-mcp` like an agent, JSON-RPC over stdio.
import { spawn } from "node:child_process"
import { createInterface } from "node:readline"

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/**
 * Starts `ui-sdk-mcp` (`bin` with `args`), initializes MCP as the client `name` and waits until
 * `ready(tools)` says the app published its tools. `request` returns the id and the reply;
 * `seen` holds the ids that got one.
 */
export async function start(bin, args, name, ready) {
  const mcp = spawn(bin, args, { stdio: ["pipe", "pipe", "inherit"] })
  const waiting = new Map()
  const seen = new Set()
  let next = 1
  createInterface({ input: mcp.stdout }).on("line", (line) => {
    const m = JSON.parse(line)
    seen.add(m.id)
    waiting.get(m.id)?.(m)
  })
  const send = (m) => mcp.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", ...m })}\n`)
  const request = (method, params) => {
    const id = next++
    send({ id, method, params })
    return { id, reply: new Promise((r) => waiting.set(id, r)) }
  }
  await request("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name, version: "0" } }).reply
  send({ method: "notifications/initialized" })
  for (let i = 0; ; i++) {
    const tools = (await request("tools/list", {}).reply).result?.tools ?? []
    if (ready(tools)) return { mcp, send, request, seen, tools }
    if (i > 45) throw new Error("the app does not publish its tools")
    await sleep(2000)
  }
}
