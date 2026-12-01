//! Record a session (`ui-sdk-mcp --record flow.json`) and replay it (`ui-sdk-mcp replay`).
//!
//! `snapshot`, `query` and `act` are recorded, with their expected result. `changes` is not: it
//! depends on the moment and on its cursor. When recording:
//! - a `ref` the agent read in a `snapshot` or `query` of that window is replaced by its label,
//!   if it is unique: `ref`s change from one run to another, labels do not;
//! - an argument is only recorded if UI SDK proves it is not private (as in the app's log,
//!   `tauri_plugin_ui_sdk_core::record`); otherwise it becomes `{"secret": "<label>"}`, and on
//!   replay it must be given with `--secret '<label>=<value>'`. The expected error is then not
//!   recorded either (UI SDK repeats there what the agent sent);
//! - the result is stored without `ref`, `id` or `next`, and with the `cN` in texts as `c#`.
//!
//! The token never passes through here: only the tool calls are seen.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde_json::{Map, Value, json};
use tauri_plugin_ui_sdk_core::{
    lock,
    record::{self, public_args, touched_secret},
};

/// What the expected result accepts as any value (an object, so it does not clash with data).
pub fn any() -> Value {
    json!({ "$any": true })
}

#[derive(Default)]
struct State {
    /// `(window, ref)` → label, row and options, from what the agent last read.
    known: HashMap<(String, String), (String, String, Vec<Value>)>,
    /// Recorded secrets: each one has its own name (`label#n`), even if they share a label.
    secrets: usize,
    /// `(window, ref)` of what the agent read with the value `"[redacted]"`: private.
    private: std::collections::HashSet<(String, String)>,
    steps: Vec<Value>,
}

pub struct Recorder {
    path: PathBuf,
    state: Mutex<State>,
}

impl Recorder {
    /// Records to `path` or, if it already exists, to the first free `<name>-N.json`: a new
    /// session never overwrites a recording. The folder must exist.
    pub fn new(path: PathBuf) -> Result<Self, String> {
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !dir.is_dir() {
            return Err(format!(
                "--record: the folder {} does not exist",
                dir.display()
            ));
        }
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let mut free = path.clone();
        for n in 2.. {
            if !free.exists() {
                break;
            }
            free = dir.join(format!("{stem}-{n}.json"));
        }
        if free != path {
            eprintln!(
                "ui-sdk-mcp: {} already exists; this session is recorded in {}",
                path.display(),
                free.display()
            );
        }
        Ok(Self {
            path: free,
            state: Mutex::default(),
        })
    }

    /// A cancelled call: the step cannot be replayed and the replay says so.
    pub fn cancelled(&self, tool: &str, input: &Value) {
        let mut state = lock(&self.state);
        let window = input["window"].as_str().unwrap_or_default().to_owned();
        if let Some((input, _)) = rewrite(&mut state, &window, tool, input, None) {
            let step = json!({ "tool": tool, "input": input, "expect": { "$cancelled": true } });
            self.push(&mut state, step);
        }
    }

    fn push(&self, state: &mut State, step: Value) {
        state.steps.push(step);
        let file = json!({ "version": 1, "steps": state.steps });
        if let Err(e) = write(&self.path, &file) {
            eprintln!(
                "ui-sdk-mcp: could not record in {}: {e}",
                self.path.display()
            );
        }
    }

    /// Records a call and rewrites the whole file, so that a cut session is not lost.
    pub fn add(&self, tool: &str, input: &Value, reply: &Result<Value, String>) {
        let mut state = lock(&self.state);
        let window = input["window"].as_str().unwrap_or_default().to_owned();
        let Some((input, hidden)) = rewrite(&mut state, &window, tool, input, reply.as_ref().ok())
        else {
            return;
        };
        if let (Ok(result), "snapshot" | "query") = (reply, tool) {
            learn(&mut state, &window, tool == "snapshot", result);
        }
        let expect = match reply {
            Ok(v) => {
                let mut v = normalize(v);
                if hidden && v["error"].get("message").is_some() {
                    v["error"]["message"] = any();
                }
                // What UI SDK says a step did names the option pressed, also a private one.
                let steps = v.get_mut("steps").and_then(Value::as_array_mut);
                for step in steps.into_iter().flatten() {
                    if hidden && step.get("result").is_some() {
                        step["result"] = any();
                    }
                }
                v
            }
            Err(_) if hidden => json!({ "$error": any() }),
            Err(e) => json!({ "$error": refs(e) }),
        };
        self.push(
            &mut state,
            json!({ "tool": tool, "input": input, "expect": expect }),
        );
    }
}

/// Writes to a new temporary file (never one that already exists, nor through a link) and swaps
/// it in for `path`. On Unix, with mode 0600: the recording carries everything the agent read.
fn write(path: &Path, file: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    // One from an earlier session with the same pid; if it is a link, the link is removed.
    let _ = std::fs::remove_file(&tmp);
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut out = open.open(&tmp)?;
    out.write_all((serde_json::to_string_pretty(file)? + "\n").as_bytes())?;
    drop(out);
    std::fs::rename(tmp, path)
}

/// What the agent read: label and options of each `ref`. A `snapshot` starts from scratch; a
/// `query` refreshes what it sees again (a label may have changed).
fn learn(state: &mut State, window: &str, fresh: bool, result: &Value) {
    if fresh {
        state.known.retain(|(w, _), _| w != window);
        state.private.retain(|(w, _)| w != window);
    }
    for c in result.as_array().into_iter().flatten() {
        if let Some(r) = c["ref"].as_str() {
            let key = (window.to_owned(), r.to_owned());
            if c["value"] == record::REDACTED {
                state.private.insert(key);
            } else {
                state.private.remove(&key);
            }
        }
        // Also without a label: UI SDK finds it by its row.
        let Some(r) = c["ref"].as_str() else {
            continue;
        };
        let label = c["label"].as_str().unwrap_or_default();
        let row = c["row"].as_str().unwrap_or_default().to_owned();
        let items = c["items"].as_array().cloned().unwrap_or_default();
        let key = (window.to_owned(), r.to_owned());
        state.known.insert(key, (label.to_owned(), row, items));
    }
}

/// The label of `r` if the agent read it and UI SDK finds only `r` by it in that window: it
/// searches the words of each label and row, so "Name" does not work if there is also "Project
/// name" or a row "Name".
fn label_of(state: &State, window: &str, r: &str) -> Option<(String, Vec<Value>)> {
    let (label, _, items) = state.known.get(&(window.to_owned(), r.to_owned()))?;
    let mine = words(label);
    let found = state
        .known
        .iter()
        .filter(|((w, _), (other, row, _))| w == window && finds(&mine, other, row));
    (!mine.is_empty() && found.count() == 1).then(|| (label.clone(), items.clone()))
}

/// Whether UI SDK may find the component with `label` and `row` by a name with the words `name`.
fn finds(name: &[Vec<char>], label: &str, row: &str) -> bool {
    let theirs = words(&format!("{label} {row}"));
    name.iter().all(|m| theirs.iter().any(|t| same(m, t)))
}

/// Whether `target`, a `ref` or a name, may be a component of `window` the agent read as private.
fn private(state: &State, window: &str, target: &str) -> bool {
    let name = words(target);
    state.private.iter().any(|(w, r)| {
        w == window
            && (r == target
                || state
                    .known
                    .get(&(w.clone(), r.clone()))
                    .is_some_and(|(label, row, _)| finds(&name, label, row)))
    })
}

/// The words of `s` as UI SDK's `wordsOf` splits them: anything but a letter or a digit separates
/// them, and `ß` is `ss`.
fn words(s: &str) -> Vec<Vec<char>> {
    s.replace(['ß', 'ẞ'], "ss")
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.chars().collect())
        .collect()
}

/// Whether UI SDK may take two words as the same: it ignores case and folds accents by the
/// user's language, so a character outside ASCII may stand for any.
fn same(a: &[char], b: &[char]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.eq_ignore_ascii_case(y) || !x.is_ascii() || !y.is_ascii())
}

/// The input that is recorded and whether something was hidden. `None`: not recorded.
fn rewrite(
    state: &mut State,
    window: &str,
    tool: &str,
    input: &Value,
    result: Option<&Value>,
) -> Option<(Value, bool)> {
    match tool {
        "snapshot" => Some((input.clone(), false)),
        "query" => {
            let mut input = input.clone();
            if let Some((label, _)) = input["within"]
                .as_str()
                .and_then(|r| label_of(&*state, window, r))
            {
                input["within"] = json!(label);
            }
            Some((input, false))
        }
        "act" => {
            let steps = input["steps"].as_array()?;
            // Nothing outside `steps` and `window` is recorded: UI SDK would refuse it and it
            // could be private.
            let mut hidden = input
                .as_object()?
                .keys()
                .any(|k| k != "steps" && k != "window");
            let mut out = Vec::new();
            for (i, step) in steps.iter().enumerate() {
                hidden |= !step.is_object();
                let mut item = Map::new();
                let target = step["ref"].as_str().unwrap_or_default();
                let known = label_of(&*state, window, target);
                let press = step["action"] == "press" && !private(state, window, target);
                let name = known.as_ref().map_or(target.to_owned(), |(l, _)| l.clone());
                for (key, value) in step.as_object().into_iter().flatten() {
                    match key.as_str() {
                        "ref" if value.is_string() => {
                            item.insert(key.clone(), json!(name));
                        }
                        "action" if value.is_string() => {
                            item.insert(key.clone(), value.clone());
                        }
                        "args" => {
                            // An option by its label: UI SDK returns its value.
                            let alias = known.as_ref().and_then(|(_, items)| {
                                let arg = value.get(0)?;
                                items
                                    .iter()
                                    .find(|it| it["label"] == *arg)
                                    .map(|it| it["value"].clone())
                            });
                            // `press` names a button by its text: it is app text, not a value,
                            // unless the step touched something private (an option of a secret
                            // group) or did not run (UI SDK hides why if the control is private,
                            // and an empty private control does not read as `"[redacted]"`).
                            let ran = result
                                .and_then(|r| r["steps"].as_array())
                                .is_some_and(|done| done.iter().any(|s| s["step"] == i));
                            let pressed = press && ran && !touched_secret(result, i);
                            if pressed || public_args(result, i, value, alias.as_ref()) {
                                item.insert(key.clone(), value.clone());
                            } else {
                                hidden = true;
                                state.secrets += 1;
                                let kind = match value.get(0) {
                                    Some(Value::Bool(_)) => "boolean",
                                    Some(Value::Number(_)) => "number",
                                    _ => "string",
                                };
                                let secret = format!("{name}#{}", state.secrets);
                                item.insert(key.clone(), json!({ "secret": secret, "type": kind }));
                            }
                        }
                        _ => hidden = true,
                    }
                }
                out.push(Value::Object(item));
            }
            let mut input = json!({ "steps": out });
            if !window.is_empty() {
                input["window"] = json!(window);
            }
            Some((input, hidden))
        }
        _ => None,
    }
}

/// `s` with each standalone `c` + digits (a UI SDK `ref`) replaced by `c#`.
pub fn refs(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let word = |k: usize| {
            chars
                .get(k)
                .is_some_and(|c| c.is_alphanumeric() || *c == '_')
        };
        let digits = chars[i + 1..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count();
        if chars[i] == 'c' && digits > 0 && (i == 0 || !word(i - 1)) && !word(i + 1 + digits) {
            out.push_str("c#");
            i += 1 + digits;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// The number of the first `cN` of `s`, to sort keys like `"c7 Name"` in page order.
fn ref_number(s: &str) -> Option<u64> {
    let rest = s.strip_prefix('c')?;
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// The result without what changes between runs: `ref`, `id`, `next` and the `cN` in texts. Two
/// keys that end up equal (`"c1 Name"` and `"c7 Name"`) are not merged: they are sorted by their
/// `ref` (page order) and the second one gets ` #2`.
pub fn normalize(v: &Value) -> Value {
    match v {
        Value::String(s) => json!(refs(s)),
        Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map
                .iter()
                .filter(|(k, _)| !matches!(k.as_str(), "ref" | "id" | "next"))
                .collect();
            entries.sort_by_key(|(k, _)| ref_number(k));
            let mut out = Map::new();
            for (k, v) in entries {
                let base = refs(k);
                let mut key = base.clone();
                for n in 2.. {
                    if !out.contains_key(&key) {
                        break;
                    }
                    key = format!("{base} #{n}");
                }
                out.insert(key, normalize(v));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Whether `got` satisfies `want`: equal, except where `want` says [`any`].
pub fn matches(want: &Value, got: &Value) -> bool {
    match (want, got) {
        _ if *want == any() => true,
        (Value::Object(w), Value::Object(g)) => {
            w.len() == g.len()
                && w.iter()
                    .all(|(k, w)| g.get(k).is_some_and(|g| matches(w, g)))
        }
        (Value::Array(w), Value::Array(g)) => {
            w.len() == g.len() && w.iter().zip(g).all(|(w, g)| matches(w, g))
        }
        _ => want == got,
    }
}

/// `json` (already serialized JSON) without any of the `secrets`, neither as is nor as they appear
/// inside a JSON string (with `\"`, `\\` or `\n` escaped).
pub fn hide<'a>(mut json: String, secrets: impl Iterator<Item = &'a String>) -> String {
    for value in secrets.filter(|v| !v.is_empty()) {
        // Also as it ends up after `normalize`, with its `cN` as `c#`.
        for value in [value.clone(), refs(value)] {
            let escaped = Value::from(value.as_str()).to_string();
            json = json
                .replace(&escaped[1..escaped.len() - 1], "[redacted]")
                .replace(value.as_str(), "[redacted]");
        }
    }
    json
}

/// The names of the secrets a recorded step asks for.
pub fn secrets_of(input: &Value) -> Vec<String> {
    let steps = input["steps"].as_array().into_iter().flatten();
    steps
        .filter_map(|s| s["args"]["secret"].as_str().map(str::to_owned))
        .collect()
}

/// The input of a recorded step, with each `{"secret": name, "type": …}` replaced by its value.
pub fn restore(input: &Value, secrets: &HashMap<String, String>) -> Result<Value, String> {
    let mut input = input.clone();
    for step in input["steps"].as_array_mut().into_iter().flatten() {
        if let Some(name) = step["args"]["secret"].as_str() {
            let value = secrets
                .get(name)
                .ok_or_else(|| format!("missing --secret '{name}=…'"))?;
            let value = match step["args"]["type"].as_str() {
                Some("boolean") => json!(
                    value
                        .parse::<bool>()
                        .map_err(|_| format!("{name}: true or false"))?
                ),
                Some("number") => serde_json::from_str::<serde_json::Number>(value)
                    .map(Value::Number)
                    .map_err(|_| format!("{name}: a number"))?,
                _ => json!(value),
            };
            step["args"] = json!([value]);
        }
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_value_is_not_recorded_and_ref_becomes_label() {
        let dir = std::env::temp_dir().join(format!("ui-sdk-flow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flow.json");
        let rec = Recorder::new(path.clone()).unwrap();
        let snap = json!([{ "ref": "c3", "label": "API key", "component": "input", "value": "" }]);
        rec.add("snapshot", &json!({}), &Ok(snap));
        let input =
            json!({ "steps": [{ "ref": "c3", "action": "setValue", "args": ["s3cr3t-4711"] }] });
        let result = json!({ "ok": true, "steps": [{ "step": 0, "ref": "c3", "changes": [
            { "component": "input", "key": "value", "label": "API key", "value": "[redacted]" }] }] });
        rec.add("act", &input, &Ok(result));
        let file = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!file.contains("s3cr3t-4711"), "{file}");
        let step: Value =
            serde_json::from_str::<Value>(&file).unwrap()["steps"][1]["input"]["steps"][0].clone();
        assert_eq!(
            step,
            json!({ "ref": "API key", "action": "setValue",
                "args": { "secret": "API key#1", "type": "string" } })
        );
    }

    #[test]
    fn what_ui_sdk_says_it_pressed_on_a_private_option_is_not_recorded() {
        let dir = std::env::temp_dir().join(format!("ui-sdk-pressed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flow.json");
        let rec = Recorder::new(path.clone()).unwrap();
        let snap =
            json!([{ "ref": "c4", "label": "Band", "component": "radio", "value": "[redacted]" }]);
        rec.add("snapshot", &json!({}), &Ok(snap));
        let input = json!({ "steps": [{ "ref": "c4", "action": "press", "args": ["Band B"] }] });
        let result = json!({ "ok": true, "steps": [{ "step": 0, "ref": "c4",
            "result": "Pressed \"Band B\".", "changes": [{ "key": "value", "value": "[redacted]" }] }] });
        rec.add("act", &input, &Ok(result));
        let file = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!file.contains("Band B"), "{file}");
    }

    #[test]
    fn matching_ignores_changing_refs() {
        let recorded = normalize(
            &json!({ "ok": true, "values": { "c1 Project name": "Atlas" },
            "steps": [{ "ref": "c1", "step": 0, "result": "Set c1 to \"Atlas\"." }] }),
        );
        let again = normalize(
            &json!({ "ok": true, "values": { "c7 Project name": "Atlas" },
            "steps": [{ "ref": "c7", "step": 0, "result": "Set c7 to \"Atlas\"." }] }),
        );
        assert!(matches(&recorded, &again));
        let other = normalize(
            &json!({ "ok": true, "values": { "c7 Project name": "Atlax" },
            "steps": [{ "ref": "c7", "step": 0, "result": "Set c7 to \"Atlax\"." }] }),
        );
        assert!(!matches(&recorded, &other));
        // Two fields with the same label are not merged, in page order.
        let twins = normalize(&json!({ "c9 Name": "a", "c10 Name": "b" }));
        assert!(matches(
            &twins,
            &normalize(&json!({ "c1 Name": "a", "c2 Name": "b" }))
        ));
        assert!(!matches(
            &twins,
            &normalize(&json!({ "c1 Name": "OTHER", "c2 Name": "b" }))
        ));
    }

    #[test]
    fn press_on_private_component_is_recorded_as_secret() {
        let mut state = State::default();
        // What UI SDK beta.20 gives: the private group shows as `"[redacted]"`, and `press` fails
        // with no steps.
        let snap =
            json!([{ "ref": "c4", "label": "Band", "component": "radio", "value": "[redacted]" }]);
        learn(&mut state, "", true, &snap);
        let input = json!({ "steps": [{ "ref": "c4", "action": "press", "args": ["Band B"] }] });
        let result = json!({ "ok": false, "steps": [], "error": { "step": 0, "message": "…" } });
        let (input, hidden) = rewrite(&mut state, "", "act", &input, Some(&result)).unwrap();
        assert!(
            hidden && input["steps"][0]["args"]["secret"].is_string(),
            "{input}"
        );
        // A private control without a value reads as empty, not `"[redacted]"`: a `press` that
        // fails there (UI SDK hides why) is not kept either, by `ref` or by label.
        let empty =
            json!([{ "ref": "c6", "label": "Plan", "component": "radio-group", "value": null }]);
        learn(&mut state, "", false, &empty);
        let failed = json!({ "ok": false, "steps": [], "error": { "step": 0,
            "message": "press on Plan (c6) failed: [redacted]" } });
        for target in ["c6", "Plan"] {
            let input =
                json!({ "steps": [{ "ref": target, "action": "press", "args": ["Gold"] }] });
            let (input, hidden) = rewrite(&mut state, "", "act", &input, Some(&failed)).unwrap();
            assert!(hidden && !input.to_string().contains("Gold"), "{input}");
        }
        // Named by label, with a value, and the step changed nothing (the option already chosen).
        let set = json!([{ "ref": "c7", "label": "Tier", "component": "radio-group", "value": "[redacted]" }]);
        learn(&mut state, "", false, &set);
        let same = json!({ "ok": true, "steps": [{ "step": 0, "result": "Pressed \"Silver\".", "changes": [] }] });
        let input = json!({ "steps": [{ "ref": "Tier", "action": "press", "args": ["Silver"] }] });
        let (input, hidden) = rewrite(&mut state, "", "act", &input, Some(&same)).unwrap();
        assert!(hidden && !input.to_string().contains("Silver"), "{input}");
        // A normal button stays in the clear: its text comes from the app.
        let button = json!({ "steps": [{ "ref": "c5", "action": "press", "args": ["Save"] }] });
        let saved = json!({ "ok": true, "steps": [{ "step": 0, "ref": "c5", "changes": [] }] });
        let (input, _) = rewrite(&mut state, "", "act", &button, Some(&saved)).unwrap();
        assert_eq!(input["steps"][0]["args"], json!(["Save"]));
    }

    #[test]
    fn ref_becomes_label_only_if_ui_sdk_finds_nothing_else_by_it() {
        // UI SDK finds by the words of label and row, with punctuation as a space and accents
        // folded (`wordsOf`); a label without words finds nothing.
        let label_among = |mine: Value, others: Value| {
            let mut snap = vec![json!({ "ref": "c1", "component": "button" })];
            snap[0]
                .as_object_mut()
                .unwrap()
                .extend(mine.as_object().unwrap().clone());
            for (n, other) in others.as_array().unwrap().iter().enumerate() {
                let mut c = json!({ "ref": format!("c{}", n + 2), "component": "button" });
                c.as_object_mut()
                    .unwrap()
                    .extend(other.as_object().unwrap().clone());
                snap.push(c);
            }
            let mut state = State::default();
            learn(&mut state, "", true, &Value::Array(snap));
            label_of(&state, "", "c1").map(|(label, _)| label)
        };
        for (mine, others) in [
            (
                json!({ "label": "Save" }),
                json!([{ "label": "Save-draft" }]),
            ),
            (
                json!({ "label": "Atlas" }),
                json!([{ "label": "Delete", "row": "Atlas" }]),
            ),
            (json!({ "label": "Atlas" }), json!([{ "row": "Atlas" }])),
            (json!({ "label": "Cafe" }), json!([{ "label": "Café" }])),
            (
                json!({ "label": "Strasse" }),
                json!([{ "label": "Straße" }]),
            ),
            (json!({ "label": " - " }), json!([])),
        ] {
            assert_eq!(
                label_among(mine.clone(), others.clone()),
                None,
                "{mine} {others}"
            );
        }
        let unique = label_among(
            json!({ "label": "Project name" }),
            json!([{ "label": "Name" }]),
        );
        assert_eq!(unique.as_deref(), Some("Project name"));
    }

    #[test]
    fn replay_does_not_print_secret_even_escaped() {
        let secret = "with\"quote\\and\nnewline".to_owned();
        let printed = json!({ "got": { "value": secret } }).to_string();
        let shown = hide(printed, [&secret].into_iter());
        assert!(!shown.contains("quote"), "{shown}");
    }

    #[cfg(unix)]
    #[test]
    fn recording_is_0600_and_does_not_follow_temp_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ui-sdk-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flow.json");
        let victim = dir.join("victim");
        std::fs::write(&victim, "intact").unwrap();
        let tmp = dir.join(format!("flow.json.{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&victim, &tmp).unwrap();
        write(&path, &json!({ "version": 1 })).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let victim_now = std::fs::read_to_string(&victim).unwrap();
        let is_link = std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(victim_now, "intact");
        assert_eq!(mode, 0o600);
        assert!(!is_link);
    }

    proptest::proptest! {
        /// `hide` removes every secret of length >= 4 whether raw, JSON-escaped or after
        /// `normalize` (`cN` → `c#`).
        #[test]
        fn hide_redacts_secret_raw_escaped_and_normalized(
            prefix in "[a-zA-Z0-9\"\\\\\\n\\r\\t\\x01-\\x1f]{2,12}",
            ref_num in 0u32..500,
            suffix in "[a-zA-Z0-9\"\\\\\\n\\r\\t]{2,12}",
        ) {
            let secret = format!("{prefix} c{ref_num} {suffix}");
            let norm = refs(&secret);
            let printed = json!({
                "got": {
                    "raw": secret,
                    "normalized": norm,
                }
            })
            .to_string();
            let shown = hide(printed, [&secret].into_iter());
            for form in [secret.clone(), norm] {
                let esc = Value::from(form.as_str()).to_string();
                let inner = &esc[1..esc.len() - 1];
                proptest::prop_assert!(!shown.contains(form.as_str()), "raw leak: {shown}");
                proptest::prop_assert!(!shown.contains(inner), "escaped leak: {shown}");
            }
        }

        /// `label_of` only replaces a `ref` with its label when the label has words and UI SDK's
        /// word matcher (`label` + `row`, punctuation split, accents and `ß`) finds ONLY that
        /// component in that window; other windows never interfere.
        #[test]
        fn label_of_only_picks_unambiguous_label_for_ui_sdk(
            comps in proptest::collection::vec(
                (
                    "[A-Za-z0-9 \\-:/()ßé]{0,16}",
                    "[A-Za-z0-9 \\-:/()ßé]{0,16}",
                    proptest::bool::ANY,
                ),
                1..8,
            ),
            pick in 0usize..8,
        ) {
            let idx = pick % comps.len();
            let mut state = State::default();
            let mut main_snap = Vec::new();
            let mut other_snap = Vec::new();
            for (i, (label, row, in_main)) in comps.iter().enumerate() {
                let c = json!({
                    "ref": format!("c{}", i + 1),
                    "label": label,
                    "row": row,
                    "component": "button",
                });
                if *in_main || i == idx {
                    main_snap.push(c);
                } else {
                    other_snap.push(c);
                }
            }
            learn(&mut state, "main", true, &Value::Array(main_snap.clone()));
            learn(&mut state, "overlay", true, &Value::Array(other_snap));

            let target_ref = format!("c{}", idx + 1);
            let (target_label, _, _) = &comps[idx];
            // Independent oracle matching UI SDK's `wordsOf(label + " " + row)`.
            let ui_words = |s: &str| -> Vec<String> {
                s.replace(['ß', 'ẞ'], "ss")
                    .replace(['é', 'É'], "e")
                    .to_lowercase()
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                    .map(str::to_owned)
                    .collect()
            };
            let mine = ui_words(target_label);
            let matches_in_main = main_snap
                .iter()
                .filter(|c| {
                    let combined = format!(
                        "{} {}",
                        c["label"].as_str().unwrap_or_default(),
                        c["row"].as_str().unwrap_or_default()
                    );
                    let theirs = ui_words(&combined);
                    mine.iter().all(|m| theirs.contains(m))
                })
                .count();
            let got = label_of(&state, "main", &target_ref).map(|(l, _)| l);
            // If `label_of` returns Some(label), UI SDK's matcher must uniquely select only this
            // component in `main` (and the label must have at least one word).
            if let Some(lbl) = &got {
                proptest::prop_assert_eq!(lbl, target_label);
                proptest::prop_assert!(!mine.is_empty(), "empty label returned");
                proptest::prop_assert_eq!(matches_in_main, 1, "ambiguous label {:?} in {:?}", lbl, main_snap);
            } else if !mine.is_empty() && matches_in_main == 1 {
                // Only allowed to decline if a non-ASCII char conservatively over-matched.
                let has_non_ascii = main_snap.iter().any(|c| {
                    !c["label"].as_str().unwrap_or_default().is_ascii()
                        || !c["row"].as_str().unwrap_or_default().is_ascii()
                });
                proptest::prop_assert!(has_non_ascii, "unique ASCII label declined: {target_label:?} in {main_snap:?}");
            }
        }

        /// `normalize` never merges distinct fields that share a label: it keeps all of them in
        /// ascending `ref` order so shifting `ref` numbers preserves equality while changing any
        /// value breaks `matches`.
        #[test]
        fn normalize_preserves_duplicate_labels_in_page_order(
            values in proptest::collection::vec("[a-z]{1,8}", 2..6),
            offset in 1u64..100,
        ) {
            let mut first = Map::new();
            let mut shifted = Map::new();
            for (i, v) in values.iter().enumerate() {
                let r1 = (i as u64) + 1;
                let r2 = r1 + offset;
                first.insert(format!("c{r1} Name"), json!(v));
                shifted.insert(format!("c{r2} Name"), json!(v));
            }
            let n1 = normalize(&Value::Object(first));
            let n2 = normalize(&Value::Object(shifted.clone()));
            proptest::prop_assert_eq!(n1.as_object().unwrap().len(), values.len());
            proptest::prop_assert!(matches(&n1, &n2));

            let mut mutated = shifted;
            let k = format!("c{} Name", 1 + offset);
            mutated.insert(k, json!("CHANGED!"));
            proptest::prop_assert!(!matches(&n1, &normalize(&Value::Object(mutated))));
        }
    }
}
