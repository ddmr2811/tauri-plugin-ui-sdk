# Record and replay a flow

A **flow** is an agent session saved as JSON: each `snapshot`, `query` and `act`, with the reply as the expected result. Replaying it against the running app is a UI test.

## Record

1. **Use test data.** Everything the agent reads is stored in clear (names, emails, whatever is on screen), and so is what it types into a field that isn't marked private. Make sure the app shows test data and type only test values; if it doesn't, stop and ask the person.
2. **Point the MCP client at a recording server.** Claude Code: `claude mcp add ui-sdk -- ui-sdk-mcp --record /absolute/path/flow.json` (or edit the existing entry). Use an absolute path in an existing folder: otherwise the server exits at start and the tools just disappear. Restart the client so the new command is used.
3. **Walk through the scenario** with `snapshot`, `query` and `act` (see the main skill). Refer to components by **label** when the label names a single component: a label is what makes the step replayable, a raw `ref` is not. `changes` is not recorded.
4. **Read the file.** If `flow.json` existed, the session went to the first free `flow-N.json` (said only on the server's stderr, so look in the folder). Values of private fields appear as `{"secret": "<label>#n", …}`; note those names.
5. **Switch the client back** to plain `ui-sdk-mcp`, so later sessions are not recorded.

Done when the flow file holds every step of the scenario and the person has reviewed it before it goes into their repository.

## Replay

```sh
ui-sdk-mcp replay flow.json --secrets secrets.json          # {"API key#1": "<test value>"}: values stay out of `ps` and the shell history
ui-sdk-mcp replay flow.json --secret 'API key#1=<value>'   # only for throwaway test values
```

Keep `secrets.json` out of the repository, even though the flow goes in.

- Start the app first with `UI_SDK_AGENT=1`, in the same state as when recording (usually freshly started), and close any other bridged instance: replay drives the most recent one, and `UI_SDK_APP` can't tell two instances of the same app apart. Replay waits for the windows the flow uses.
- It prints one line per step and stops at the first mismatch, with `step`, `expected` and `got`.
- Exit codes: `0` everything matched, `1` a step didn't match, `2` bad file, version or missing secrets, `3` no app running.
- Steps on `data-agent-confirm` controls still open the native dialog: a person answers it during the replay.
- Any call cancelled during the recording makes replay refuse the flow: record it again.

**On a mismatch**, decide with the person: if the app changed on purpose, record the flow again; if not, the replay found a regression, so fix the app. After upgrading UI SDK, replay every flow and re-record those whose replies changed shape.
