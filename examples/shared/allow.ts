// Confirming the irreversible: the pattern an app using `tauri-plugin-ui-sdk` should copy. All
// three examples (Vue, React and Svelte) use it, so it imports nothing: it receives `confirm`.
//
// - Without `allow`, UI SDK already rejects every step on `data-agent-confirm` ("Needs a person"):
//   the bridge is safe with no work, and the agent can only ask the user to do it.
// - To let the user approve it, `allow` asks through the plugin's `confirm`, a NATIVE dialog
//   outside the WebView. Never with a dialog inside the page: the agent drives the page with
//   `act` and could press its "Yes" itself. Not with `tauri-plugin-dialog`'s `ask()` either: its
//   "Yes" is the default button, and a key the user was typing in another window (Enter or
//   Space) accepts it if the dialog takes focus. In `confirm`, the default button is the one
//   that rejects, the accept button is disabled for the first second and has no shortcut:
//   accepting takes a click, or Tab to it and pressing it.
// - The app sets the button labels (`yes`, `no`), and the text names the same one.
// - `confirm` needs `ui-sdk:allow-confirm` in the capability (src-tauri/capabilities): it gives
//   this page a native dialog. It opens at most one at a time across the whole app.
// - With several windows, the text says which one (`windowLabel`): otherwise the user could
//   approve, in the window in front of them, something the agent does in another one with the
//   same button.
// - Anything without `confirm` passes without asking (`return true`); returning `false` rejects it.
// - If `signal` aborts (the `timeout` runs out or the MCP call is cancelled), UI SDK has already
//   failed the step; `confirm` returns `false` at that moment and closes the dialog.
// - On macOS (and mobile) `confirm` has no dialog of its own yet: it rejects without asking.
// - The main text is `step.confirm`, set by the app. The label and the arguments can be written
//   by users or by the agent: they go in as data (`shown`), so they can't imitate that text.
// - A message over 600 characters doesn't read well: it is not asked and is rejected.

type Step = { confirm?: string; action: string; label?: string; ref: string; args: readonly unknown[] }
type Confirm = (
  text: string,
  options: { title: string; yes: string; no: string; signal: AbortSignal },
) => Promise<boolean>

// Quoted, without control characters (C0/C1), bidi or Unicode line breaks, and cut to 80.
const shown = (value: unknown) => {
  const text = typeof value === "string" ? value : (JSON.stringify(value) ?? String(value))
  const chars = [...text.replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/g, "")]
  return JSON.stringify(chars.length > 80 ? `${chars.slice(0, 79).join("")}…` : chars.join(""))
}

export const askThePerson =
  (confirm: Confirm, windowLabel?: string) =>
  async (step: Step, { signal }: { signal: AbortSignal }) => {
    if (!step.confirm) return true
    const args = step.args.length ? ` with ${step.args.map(shown).join(", ")}` : ""
    const where = windowLabel ? ` in the ${shown(windowLabel)} window` : ""
    const text =
      `${step.confirm}\n\nAn AI agent asks${where} to ${shown(step.action)} on ${shown(step.label ?? step.ref)}${args}.\n\n` +
      'Choose "Allow" only if you asked the agent to do this.'
    if ([...text].length > 600) return false
    return confirm(text, { title: "An agent asks for your permission", yes: "Allow", no: "Deny", signal })
  }
