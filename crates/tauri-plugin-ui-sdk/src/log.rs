//! Log of what the agent does, for the app only: each call with its tool, its window, the
//! summarised input, whether it succeeded and what the user answered in `confirm`.
//!
//! The app reads it (`UiSdk::log` or the `log` command, with the `ui-sdk:allow-log` permission).
//! It is not sent in `hello` nor over the transport: the agent already has its results, and the
//! log also holds the user's answers and calls from other sessions. Private values are removed
//! as [`tauri_plugin_ui_sdk_core::record`] describes.

use std::{
    collections::VecDeque,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tauri_plugin_ui_sdk_core::{Error, record};

/// Entries kept; the oldest are dropped. Each one weighs a few KiB at most.
const MAX_ENTRIES: usize = 200;

#[derive(Default)]
pub(crate) struct Log(Mutex<State>);

#[derive(Default)]
struct State {
    /// The `n` of the last entry. Numbered when written, not when started: a reader using `since`
    /// does not skip a slow call that finishes after a newer one.
    next: u64,
    started: u64,
    entries: VecDeque<Value>,
    running: Vec<Running>,
}

/// A call in progress: its window, the id it reached the page with and what the user answered
/// in its `confirm`s.
struct Running {
    key: u64,
    window: Option<String>,
    call: Option<u64>,
    confirm: Vec<&'static str>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Log {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The entries numbered above `since`, oldest first.
    pub(crate) fn entries(&self, since: Option<u64>) -> Vec<Value> {
        let since = since.unwrap_or(0);
        let state = self.state();
        let fresh = state
            .entries
            .iter()
            .filter(|e| e["n"].as_u64() > Some(since));
        fresh.cloned().collect()
    }

    /// Starts a call. If dropped without [`Pending::finish`] (cancellation), it is logged as
    /// cancelled.
    pub(crate) fn start<'a>(&'a self, tool: &'a str, window: Option<String>) -> Pending<'a> {
        let mut state = self.state();
        state.started += 1;
        let key = state.started;
        state.running.push(Running {
            key,
            window,
            call: None,
            confirm: Vec::new(),
        });
        Pending {
            log: self,
            key,
            tool,
            input: Value::Null,
            done: false,
        }
    }

    /// The id call `key` reached the page with: this is how its `confirm`s are tied to it.
    pub(crate) fn sent(&self, key: u64, call: u64) {
        if let Some(r) = self.state().running.iter_mut().find(|r| r.key == key) {
            r.call = Some(call);
        }
    }

    /// What the user answered in the `confirm` of call `call` (the id the page was running) in
    /// window `window`. If the call was already logged (cancelled or timed out), it goes in a
    /// new entry with `of`.
    pub(crate) fn answered(&self, window: &str, call: Option<u64>, answer: &'static str) {
        let Some(call) = call else { return };
        let mut state = self.state();
        let mine = |w: &Option<String>| w.as_deref() == Some(window);
        if let Some(r) = state
            .running
            .iter_mut()
            .find(|r| mine(&r.window) && r.call == Some(call))
        {
            // Cap: a page calling `confirm` in a loop does not make the entry grow.
            if r.confirm.len() < 10 {
                r.confirm.push(answer);
            }
            return;
        }
        let of = state
            .entries
            .iter()
            .rev()
            .find(|e| e["window"] == window && e["call"] == call)
            .map(|e| e["n"].clone());
        if let Some(of) = of {
            let entry = json!({
                "at": now(), "tool": "confirm", "window": window, "of": of, "ok": true,
                "confirm": [answer],
            });
            push(&mut state, entry);
        }
    }

    fn finish(&self, pending: &Pending<'_>, reply: Result<&Value, &str>) {
        let summary = record::summary(pending.tool, &pending.input, reply);
        let mut state = self.state();
        let Some(at) = state.running.iter().position(|r| r.key == pending.key) else {
            return;
        };
        let Running {
            window,
            call,
            confirm,
            ..
        } = state.running.remove(at);
        let mut entry = json!({
            "at": now(),
            "tool": pending.tool.chars().take(40).collect::<String>(),
            "window": window,
            "call": call,
            "input": summary.input,
            "ok": summary.ok,
        });
        if let Some(error) = summary.error {
            entry["error"] = json!(error);
        }
        if !confirm.is_empty() {
            entry["confirm"] = json!(confirm);
        }
        push(&mut state, entry);
    }
}

fn push(state: &mut State, mut entry: Value) {
    state.next += 1;
    entry["n"] = json!(state.next);
    state.entries.push_back(entry);
    if state.entries.len() > MAX_ENTRIES {
        state.entries.pop_front();
    }
}

/// A call in progress. Logged by [`Pending::finish`] or, if dropped before that, as cancelled.
pub(crate) struct Pending<'a> {
    log: &'a Log,
    pub(crate) key: u64,
    tool: &'a str,
    pub(crate) input: Value,
    done: bool,
}

impl Pending<'_> {
    pub(crate) fn finish(mut self, reply: &Result<Value, Error>) {
        self.done = true;
        let error = reply.as_ref().err().map(ToString::to_string);
        let reply = match reply {
            Ok(v) => Ok(v),
            Err(_) => Err(error.as_deref().unwrap_or_default()),
        };
        self.log.finish(&self, reply);
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.log.finish(self, Err("call cancelled"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Debug)]
    enum Step {
        Start,
        Finish(usize),
        Read,
    }

    proptest! {
        /// Calls that finish out of order are numbered when written, never when started: a reader
        /// polling with `since` sees every finished call with strictly increasing `n` and never
        /// skips a slow call that finishes after a newer one.
        #[test]
        fn out_of_order_finishes_never_skip_entries_for_since_readers(
            steps in proptest::collection::vec(
                prop_oneof![
                    Just(Step::Start),
                    (0usize..20).prop_map(Step::Finish),
                    Just(Step::Read),
                ],
                1..80,
            ),
        ) {
            let log = Log::default();
            let mut in_flight: Vec<(u64, Pending<'_>)> = Vec::new();
            let mut next_tag = 0u64;
            let mut finished_tags: Vec<u64> = Vec::new();
            let mut read_tags: Vec<u64> = Vec::new();
            let mut since = 0u64;

            for step in steps {
                match step {
                    Step::Start if in_flight.len() < 16 => {
                        let tag = next_tag;
                        next_tag += 1;
                        let mut p = log.start("snapshot", Some("main".into()));
                        p.input = json!({ "tag": tag });
                        in_flight.push((tag, p));
                    }
                    Step::Finish(idx) if !in_flight.is_empty() => {
                        let at = idx % in_flight.len();
                        let (tag, p) = in_flight.remove(at);
                        p.finish(&Ok(json!([])));
                        finished_tags.push(tag);
                    }
                    Step::Read => {
                        for e in log.entries(Some(since)) {
                            let n = e["n"].as_u64().unwrap();
                            proptest::prop_assert!(n > since, "n={n} <= since={since}");
                            since = n;
                            read_tags.push(e["input"]["tag"].as_u64().unwrap());
                        }
                    }
                    _ => {}
                }
            }
            for (tag, p) in in_flight {
                p.finish(&Ok(json!([])));
                finished_tags.push(tag);
            }
            for e in log.entries(Some(since)) {
                let n = e["n"].as_u64().unwrap();
                proptest::prop_assert!(n > since);
                since = n;
                read_tags.push(e["input"]["tag"].as_u64().unwrap());
            }
            // Fewer than MAX_ENTRIES = 200 calls ran, so every single finished call must be seen.
            proptest::prop_assert_eq!(read_tags, finished_tags);
        }
    }
}
