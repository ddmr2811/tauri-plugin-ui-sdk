// Panel showing what the agent has done (the plugin's log), for the user. Used by the
// three examples; like allow.ts, it imports nothing: it receives `invoke`.
//
// - Reads with the `log` command, which needs `ui-sdk:allow-log` in the capability. Without it, it shows nothing.
// - Lives inside `data-agent-hidden`: the agent does not see it in `snapshot` or `query`.
// - Private arguments already arrive from the plugin as "[redacted]".

type Entry = {
  n: number
  at: number
  tool: string
  window: string | null
  of?: number
  input?: unknown
  ok: boolean
  error?: string
  confirm?: string[]
}
type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>

const MAX_SHOWN = 200
// No control characters or bidi marks: text from the agent cannot flip the line around.
const plain = (s: string) => s.replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/g, "")

const line = (e: Entry) => {
  const time = new Date(e.at).toLocaleTimeString()
  const where = e.window ? ` [${e.window}]` : ""
  const asked = e.confirm?.length ? ` · person: ${e.confirm.join(", ")}` : ""
  if (e.of !== undefined) return plain(`${time}${where} person answered call ${e.of}: ${e.confirm?.join(", ")}`)
  const result = e.ok ? "ok" : `error: ${e.error ?? "?"}`
  return plain(`${time}${where} ${e.tool} ${JSON.stringify(e.input)} → ${result}${asked}`)
}

export function showAgentLog(invoke: Invoke) {
  const panel = document.createElement("section")
  panel.setAttribute("data-agent-hidden", "")
  panel.setAttribute("aria-label", "What the agent did")
  panel.className = "agent-log"
  const title = document.createElement("h2")
  title.textContent = "What the agent did"
  const list = document.createElement("ol")
  list.reversed = true
  panel.append(title, list)
  document.body.append(panel)

  let since = 0
  let reading = false
  const read = async () => {
    if (reading) return
    reading = true
    const entries = await invoke<Entry[]>("plugin:ui-sdk|log", { since }).catch(() => {
      clearInterval(timer) // no permission (or window outside the list): nothing to read
      return []
    })
    reading = false
    for (const entry of entries) {
      since = entry.n
      const item = document.createElement("li")
      item.textContent = line(entry)
      if (!entry.ok) item.dataset.failed = ""
      list.prepend(item)
    }
    while (list.children.length > MAX_SHOWN) list.lastElementChild?.remove()
  }
  const timer = setInterval(read, 1000)
}
