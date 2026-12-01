import { Channel, invoke } from "@tauri-apps/api/core";

/** What the bridge uses from the `agent` of `createAgent` (UI SDK). */
export interface Agent {
  tools: readonly unknown[];
  snapshot(): unknown;
  query(input: never): Promise<unknown>;
  act(input: never, options: { signal: AbortSignal }): Promise<unknown>;
  /** Since UI SDK beta.18. Without it, the page does not offer `changes`. */
  subscribe?(listener: (change: Change) => void): () => void;
}

/** What the bridge looks at in an `ObservedChange`; the rest is returned as is. */
type Change = { ref: unknown; key: unknown; source: unknown; value: unknown; previous: unknown };

const MAX_CHANGES = 100;
const MAX_WAIT_S = 20; // below the bridge's 30 s timeout
// Well below the transport's 1 MiB line, which would turn the reply into an error.
const MAX_BYTES = 256 * 1024;
const TOO_LONG = "[too long: read it with snapshot]";
const bytes = (v: unknown) => new TextEncoder().encode(JSON.stringify(v)).length;

/** The `changes` tool: sent in `hello` along with UI SDK's tools. */
const CHANGES_TOOL = {
  name: "changes",
  description:
    "Changes to the page's components, oldest first, as `{changes, next, more?, dropped?, reset?}`: " +
    "by the person, by the app or by you (`source`). Pass `next` as `since` in your next call to " +
    "get only what changed after; without `since`, you get the last 100. Repeated changes to the " +
    "same component and key from the same source in a row come as one, with the first `previous`, " +
    "until a call returns them. " +
    "Hidden components aren't reported until they show; private values read \"[redacted]\". " +
    "With `wait`, if nothing has changed yet, waits up to that many seconds for the first change. " +
    "`more`: call again with `next` for the rest. `dropped`: some changes after `since` were left " +
    "out (only the last 100 are kept). `reset`: the page loaded again since `since` and earlier " +
    "changes are lost. After `dropped` or `reset`, read `snapshot`.",
  inputSchema: {
    type: "object",
    properties: {
      since: {
        type: "string",
        description: "The `next` of your last `changes` call. Leave it out the first time.",
      },
      wait: {
        type: "number",
        minimum: 0,
        maximum: MAX_WAIT_S,
        description: "Seconds to wait for a change when there is none yet. Default 0.",
      },
    },
    additionalProperties: false,
  },
};

type Call = { id: number; tool: string; input: unknown } | { id: number; cancel: true };

const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * Closes the active session in this document: Rust only talks to the latest one. Kept on
 * `globalThis` so a module evaluated again (HMR, or loaded twice) also closes it.
 */
const CURRENT: unique symbol = Symbol.for("tauri-plugin-ui-sdk-api/current");
const doc = globalThis as typeof globalThis & { [CURRENT]?: () => void };

/**
 * Ids of the `act` and `query` calls UI SDK has not resolved yet, in order, per `agent`. Each
 * agent runs them one at a time, so the first is the one going through `allow`: `confirm` sends
 * the one of the agent last connected to Rust, so the app's log ties the user's answer to that
 * call. Per agent: a new `connect` with the same agent still waits behind its earlier calls, and
 * a new agent does not.
 */
const queues = new WeakMap<Agent, number[]>();
let asking: number[] = [];

/**
 * Connects the `agent` of `createAgent` (UI SDK) to Tauri's `ui-sdk` plugin.
 * A new `connect()` ends the document's previous session and aborts its calls (e.g. an `act`
 * waiting for the user). Returns a function that ends the connection.
 */
export async function connect(agent: Agent): Promise<() => void> {
  doc[CURRENT]?.();
  const running = new Map<number, AbortController>();
  const queue = queues.get(agent) ?? [];
  queues.set(agent, queue);
  let open = true;
  let stop: (() => void) | undefined;
  // The latest changes, numbered. Reading does not clear them: each client keeps its own cursor
  // (`since`), so a lost reply (cancelled, too long) can be requested again with nothing lost.
  const epoch = crypto.getRandomValues(new Uint32Array(1))[0].toString(36);
  const log: { n: number; change: Change }[] = [];
  let last = 0;
  let evicted = 0; // the number of the newest one dropped
  let delivered = 0; // the newest one a reply has carried: it is not merged any more
  const waiters = new Set<() => void>();

  function onChange(change: Change) {
    const prev = log.at(-1)?.change;
    if (prev && last > delivered && prev.ref === change.ref && prev.key === change.key && prev.source === change.source) {
      log.pop();
      change = { ...change, previous: prev.previous };
    }
    log.push({ n: ++last, change });
    if (log.length > MAX_CHANGES) evicted = log.shift()!.n;
    for (const wake of waiters) wake();
  }

  async function changes(input: unknown, signal: AbortSignal) {
    const { wait = 0, since } = (input ?? {}) as { wait?: unknown; since?: unknown };
    if (typeof wait !== "number" || !(wait >= 0 && wait <= MAX_WAIT_S)) {
      throw new Error(`changes: \`wait\` must be a number of seconds from 0 to ${MAX_WAIT_S}`);
    }
    if (since !== undefined && typeof since !== "string") {
      throw new Error("changes: `since` must be the `next` of the previous call");
    }
    // A cursor from another page (or made up) is not valid: start from zero and say so.
    const mine = typeof since === "string" ? /^([0-9a-z]+)\.(\d+)$/.exec(since) : null;
    const reset = since !== undefined && !(mine?.[1] === epoch && Number(mine[2]) <= last);
    const after = reset || !mine ? 0 : Number(mine[2]);
    const fresh = () => log.filter((e) => e.n > after);
    if (!reset && !fresh().length && wait > 0) {
      await new Promise<void>((resolve) => {
        const wake = () => {
          clearTimeout(timer);
          signal.removeEventListener("abort", wake);
          waiters.delete(wake);
          resolve();
        };
        const timer = setTimeout(wake, wait * 1000);
        signal.addEventListener("abort", wake);
        waiters.add(wake);
        if (signal.aborted) wake();
      });
    }
    if (signal.aborted) throw new Error("changes: call cancelled");
    const out: Change[] = [];
    let size = 0;
    let next = after;
    let more = false;
    for (const { n, change } of fresh()) {
      let item = change;
      if (size + bytes(item) > MAX_BYTES) {
        if (out.length) {
          more = true;
          break;
        }
        item = { ...change, value: TOO_LONG, previous: TOO_LONG };
      }
      size += bytes(item);
      out.push(item);
      next = n;
    }
    delivered = Math.max(delivered, next);
    return {
      changes: out,
      next: `${epoch}.${next}`,
      ...(more && { more }),
      ...(mine && !reset && after < evicted && { dropped: true }),
      ...(reset && { reset }),
    };
  }

  // `input` comes from Rust and is passed as is: UI SDK validates it.
  async function execute(tool: string, input: unknown, signal: AbortSignal) {
    if (!open) throw new Error("connect() is no longer active on the page");
    switch (tool) {
      case "snapshot":
        return agent.snapshot();
      case "query":
        return agent.query(input as never);
      case "act":
        return agent.act(input as never, { signal });
      case "changes":
        if (agent.subscribe) return changes(input, signal);
        break;
    }
    throw new Error(`unknown tool: ${tool}`);
  }

  async function run(id: number, tool: string, input: unknown) {
    const abort = new AbortController();
    running.set(id, abort);
    const asks = tool === "act" || tool === "query";
    if (asks) queue.push(id);
    try {
      const result = await execute(tool, input, abort.signal).finally(() => {
        if (asks) queue.splice(queue.indexOf(id), 1);
      });
      await invoke("plugin:ui-sdk|respond", { id, ok: true, result });
    } catch (e) {
      // Also if the result could not be sent: Rust gets the error, not a timeout.
      await invoke("plugin:ui-sdk|respond", { id, ok: false, error: message(e) }).catch(() => {});
    } finally {
      running.delete(id);
    }
  }

  const onCall = new Channel<Call>((call) => {
    if ("cancel" in call) running.get(call.id)?.abort();
    else void run(call.id, call.tool, call.input);
  });

  const close = () => {
    open = false;
    for (const abort of running.values()) abort.abort();
    stop?.();
    if (doc[CURRENT] === close) delete doc[CURRENT];
  };
  doc[CURRENT] = close;
  asking = queue;
  const tools = agent.subscribe ? [...agent.tools, CHANGES_TOOL] : agent.tools;
  await invoke("plugin:ui-sdk|hello", { tools, onCall });
  // After `hello`: if it fails (without the `agent` feature), nothing is left listening.
  if (open) stop = agent.subscribe?.(onChange);
  return close;
}

/**
 * Asks the user with a native dialog, outside the WebView (for the `allow` of `createAgent`).
 * `no` is the default button (Enter, Space and Esc decline) and `yes` is disabled for the first
 * second: a keystroke meant for another window does not accept. `true` only if the user pressed
 * `yes` and `signal` has not aborted; if it aborts, returns `false` right then and closes the
 * dialog. While one is open, and for 2 s after one closes that was aborted or that the user
 * declined, the app's other calls (from any window) return `false` without opening another.
 * On macOS (and on mobile) it declines without asking.
 * Needs `ui-sdk:allow-confirm` in the capability. Text up to 600 characters; title and labels up
 * to 40, with at least one visible character; no control characters (except `\n` in the text)
 * and no bidi characters.
 */
export async function confirm(
  text: string,
  options: { title: string; yes?: string; no?: string; signal?: AbortSignal },
): Promise<boolean> {
  const { title, yes = "Yes", no = "No", signal } = options;
  if (signal?.aborted) return false;
  // So that `dismiss` closes this dialog and not another one in the same window.
  const id = crypto.getRandomValues(new Uint32Array(1))[0];
  let answered = () => {};
  const aborted = new Promise<false>((r) => {
    const dismiss = () => {
      r(false);
      invoke("plugin:ui-sdk|dismiss", { id }).catch(() => {});
    };
    signal?.addEventListener("abort", dismiss, { once: true });
    // Once answered, aborting later (the next step of the same `act`) does not dismiss it.
    answered = () => signal?.removeEventListener("abort", dismiss);
  });
  const call = asking[0] ?? null;
  const answer = invoke<boolean>("plugin:ui-sdk|confirm", { text, title, yes, no, id, call });
  try {
    return (await Promise.race([answer, aborted])) && !signal?.aborted;
  } finally {
    answered();
  }
}
