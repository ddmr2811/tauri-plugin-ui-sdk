// The page side against a fake Tauri IPC (the boundary with Rust): `node --test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import fc from "fast-check";

(globalThis as { window?: unknown }).window = globalThis;
const { mockIPC } = await import("@tauri-apps/api/mocks");
const { connect, confirm } = await import("../src/index.ts");

type Args = Record<string, any>;
let handle: (cmd: string, args: Args) => unknown = () => null;
let lastId = 0; // Rust numbers calls across sessions
mockIPC((cmd, args) => handle(cmd, args as Args));

/** Connects `agent` and returns how Rust would call its tools. */
async function bridge(agent: object) {
  let onCall: { onmessage: (call: unknown) => void } | undefined;
  const replies = new Map<number, (reply: Args) => void>();
  const confirms: Args[] = [];
  handle = (cmd, args) => {
    if (cmd === "plugin:ui-sdk|hello") onCall = args.onCall;
    if (cmd === "plugin:ui-sdk|respond") replies.get(args.id)?.(args);
    if (cmd === "plugin:ui-sdk|confirm") confirms.push(args);
    return cmd === "plugin:ui-sdk|confirm" ? false : null;
  };
  const defaults = { tools: [], snapshot: () => [], query: async () => [], act: async () => ({}) };
  await connect(Object.assign(agent, { ...defaults, ...agent }));
  const call = (tool: string, input?: unknown) =>
    new Promise<Args>((resolve) => {
      const id = ++lastId;
      replies.set(id, resolve);
      onCall!.onmessage({ id, tool, input });
    });
  return { call, confirms };
}

test("abort only dismisses the dialogs still waiting for an answer", async () => {
  await fc.assert(
    fc.asyncProperty(fc.array(fc.boolean(), { minLength: 1, maxLength: 5 }), async (answered) => {
      const answers = new Map<number, (yes: boolean) => void>();
      const dismissed: number[] = [];
      handle = (cmd, args) => {
        if (cmd === "plugin:ui-sdk|dismiss") dismissed.push(args.id);
        if (cmd === "plugin:ui-sdk|confirm") return new Promise((r) => answers.set(args.id, r));
      };
      const abort = new AbortController();
      const asked = answered.map(() => confirm("Delete?", { title: "Delete", signal: abort.signal }));
      await new Promise((r) => setTimeout(r));
      const ids = [...answers.keys()];
      ids.forEach((id, i) => answered[i] && answers.get(id)!(true));
      await new Promise((r) => setTimeout(r));
      abort.abort();
      await Promise.all(asked);
      assert.deepEqual(dismissed.sort(), ids.filter((_, i) => !answered[i]).sort());
    }),
  );
});

test("each change after `since` starts from the value the client last got", async () => {
  const event = fc.oneof(
    fc.record({ ref: fc.constantFrom("c1", "c2"), source: fc.constantFrom("user", "app"), value: fc.string({ maxLength: 3 }) }),
    fc.constant("read" as const),
  );
  await fc.assert(
    fc.asyncProperty(fc.array(event, { maxLength: 60 }), async (events) => {
      let emit: (change: unknown) => void = () => {};
      const { call } = await bridge({ subscribe: (listener: typeof emit) => ((emit = listener), () => {}) });
      const now: Record<string, string> = { c1: "", c2: "" };
      let known = { ...now };
      let since: string | undefined;
      for (const e of [...events, "read" as const]) {
        if (e !== "read") {
          emit({ ref: e.ref, key: "value", source: e.source, value: e.value, previous: now[e.ref] });
          now[e.ref] = e.value;
          continue;
        }
        const { result } = await call("changes", since === undefined ? {} : { since });
        for (const { ref, previous, value } of result.changes) {
          assert.equal(previous, known[ref], `previous of ${ref}`);
          known[ref] = value;
        }
        assert.deepEqual(known, now);
        since = result.next;
      }
    }),
  );
});

test("confirm ties the answer to the call its agent is running", async () => {
  // A new agent: a query of the old one that never resolves (UI SDK's `query` takes no signal)
  // is not the one asking.
  const old = await bridge({ query: () => new Promise(() => {}) });
  void old.call("query", {});
  const fresh = await bridge({
    act: async (_: never, { signal }: { signal: AbortSignal }) => confirm("Delete?", { title: "Delete", signal }),
  });
  await fresh.call("act", {});
  assert.equal(fresh.confirms.at(-1)?.call, lastId);
  // The same agent connected again: its earlier query still goes first through `allow`, and the
  // new `act` waits behind it.
  let asked = () => {};
  const agent = { query: () => new Promise<void>((r) => (asked = r)) };
  const first = await bridge(agent);
  void first.call("query", {});
  const query = lastId;
  const again = await bridge(agent);
  void again.call("act", {});
  await confirm("Show the closed section?", { title: "Open" });
  asked();
  assert.equal(again.confirms.at(-1)?.call, query);
});
