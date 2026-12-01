//! How an agent call is summarized for the app's log: without private values.
//!
//! Fails closed. An `act` argument is only shown in clear if UI SDK returned it unchanged in a
//! change of that step and no change of the step is `"[redacted]"`; otherwise, or if the step
//! never ran, it shows `"[redacted]"`. If anything in the input is not shown in clear, neither is
//! the error message: UI SDK repeats there what the agent sent (sometimes cut off, so it cannot be
//! removed safely). An `act` without `steps`, or a tool that is not UI SDK's, is not kept.

use serde_json::{Map, Value, json};

pub const REDACTED: &str = "[redacted]";
const MAX_TEXT: usize = 80;
const MAX_ITEMS: usize = 20;
const MAX_DEPTH: usize = 4;
const MAX_ERROR: usize = 300;
/// A summarized input that weighs more is replaced by a notice.
const MAX_INPUT: usize = 4096;

/// What is noted down about a call.
#[derive(Debug, PartialEq)]
pub struct Summary {
    pub input: Value,
    pub ok: bool,
    pub error: Option<String>,
}

/// Summarizes the call `tool` with its input (already without `window`) and its reply.
pub fn summary(tool: &str, input: &Value, reply: Result<&Value, &str>) -> Summary {
    let (ok, error) = match reply {
        Ok(result) => {
            let error = &result["error"];
            let message = error["message"].as_str().or(error.as_str());
            let ok = match result.get("ok") {
                Some(ok) => *ok == true,
                None => error.is_null(),
            };
            (ok, message.map(str::to_owned))
        }
        Err(e) => (false, Some(e.to_owned())),
    };
    let mut hidden = false;
    let input = match tool {
        "snapshot" | "query" | "changes" => short(input, 0),
        _ => act(input, reply.ok(), &mut hidden),
    };
    let input = if input.to_string().len() > MAX_INPUT {
        json!("[too long]")
    } else {
        input
    };
    let error = error.map(
        |e| match reply.ok().and_then(|r| r["error"]["step"].as_u64()) {
            _ if !hidden => cut(&e, MAX_ERROR),
            Some(step) => format!("{REDACTED} (step {step})"),
            None => REDACTED.to_owned(),
        },
    );
    Summary { input, ok, error }
}

/// The steps of `act`. `hidden`: something is not shown in clear, so neither is the error.
fn act(input: &Value, result: Option<&Value>, hidden: &mut bool) -> Value {
    let Some(steps) = input["steps"].as_array() else {
        *hidden |= leaves(input);
        return json!("[not a list of steps]");
    };
    // Not even the names of other keys: UI SDK repeats them in its message.
    *hidden |= input
        .as_object()
        .is_some_and(|m| m.keys().any(|k| k != "steps"));
    let done = |i: usize| done(result, i);
    let mut out = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        let Value::Object(step) = step else {
            *hidden |= leaves(step);
            if i < MAX_ITEMS {
                out.push(json!(REDACTED));
            }
            continue;
        };
        let mut item = Map::new();
        // Nothing of the step was hidden.
        let mut clear = true;
        for (key, value) in step {
            match key.as_str() {
                "ref" | "action" if value.is_string() => {
                    item.insert(key.clone(), short(value, 1));
                }
                "args" => {
                    let shown = public_args(result, i, value, None);
                    if shown {
                        item.insert(key.clone(), short(value, 1));
                    } else {
                        *hidden |= leaves(value);
                        clear = false;
                        item.insert(key.clone(), json!(REDACTED));
                    }
                }
                // What UI SDK does not expect (e.g. `value` instead of `args`) is not kept, nor its
                // name.
                _ => {
                    *hidden = true;
                    clear = false;
                }
            }
        }
        // What UI SDK says the step did (`Pressed "Delete".`), if nothing of the step was hidden:
        // on a private control it still names the option pressed.
        if let Some(said) = done(i).and_then(|s| s["result"].as_str()).filter(|_| clear) {
            item.insert("result".into(), json!(cut(said, MAX_TEXT)));
        }
        if i < MAX_ITEMS {
            out.push(Value::Object(item));
        }
    }
    let mut summary = json!({ "steps": out });
    if steps.len() > MAX_ITEMS {
        summary["more"] = json!(steps.len() - MAX_ITEMS);
    }
    summary
}

/// The result of step `i` of an `act`.
fn done(result: Option<&Value>, i: usize) -> Option<&Value> {
    let mut done = result.and_then(|r| r["steps"].as_array())?.iter();
    done.find(|s| s["step"].as_u64() == Some(i as u64))
}

/// Whether the `args` of step `i` can be shown: a single argument that UI SDK returned unchanged
/// (or `alias`, the value of the option it names) in a change of that step, and no change of the
/// step is `"[redacted]"`. A step that never ran proves nothing.
pub fn public_args(result: Option<&Value>, i: usize, args: &Value, alias: Option<&Value>) -> bool {
    let Some([arg]) = args.as_array().map(Vec::as_slice) else {
        return false;
    };
    let changes = done(result, i).and_then(|s| s["changes"].as_array());
    changes.is_some_and(|c| {
        c.iter()
            .any(|c| c.get("value").is_some_and(|v| v == arg || Some(v) == alias))
    }) && !touched_secret(result, i)
}

/// Whether any change of step `i` of an `act` is `"[redacted]"`: the step touched something private.
pub fn touched_secret(result: Option<&Value>, i: usize) -> bool {
    let changes = done(result, i).and_then(|s| s["changes"].as_array());
    changes.is_some_and(|c| {
        c.iter()
            .any(|c| c["value"] == REDACTED || c["previous"] == REDACTED)
    })
}

/// Whether `value` holds any value (a string, number, boolean or null), not only empty lists and
/// objects.
fn leaves(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(leaves),
        Value::Object(map) => map.values().any(leaves),
        _ => true,
    }
}

/// The input trimmed: strings of 80 characters, lists of 20 and 4 levels, at most.
fn short(value: &Value, depth: usize) -> Value {
    if depth >= MAX_DEPTH && (value.is_array() || value.is_object()) {
        return json!("[…]");
    }
    match value {
        Value::String(s) => json!(cut(s, MAX_TEXT)),
        Value::Array(items) => {
            let mut out: Vec<_> = items
                .iter()
                .take(MAX_ITEMS)
                .map(|v| short(v, depth + 1))
                .collect();
            if items.len() > MAX_ITEMS {
                out.push(json!(format!("… {} more", items.len() - MAX_ITEMS)));
            }
            Value::Array(out)
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .take(MAX_ITEMS)
                .map(|(k, v)| (cut(k, MAX_TEXT), short(v, depth + 1)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use proptest::strategy::Strategy;

    use super::*;

    const SECRET: &str = "s3cr3t-4711";

    fn leaks(s: &Summary) -> bool {
        format!("{} {:?}", s.input, s.error).contains(SECRET)
    }

    #[test]
    fn an_act_without_steps_does_not_keep_its_values() {
        let input = json!({ "ref": "API key", "action": "setValue", "args": [SECRET] });
        let s = summary("act", &input, Err("cancelled"));
        assert!(!leaks(&s), "{s:?}");
    }

    #[test]
    fn a_ui_sdk_error_that_repeats_a_value_does_not_keep_it() {
        // UI SDK repeats the misplaced value (`value` instead of `args`) in its message.
        let input =
            json!({ "steps": [{ "ref": "API key", "action": "setValue", "value": SECRET }] });
        let result = json!({ "ok": false, "error": {
            "message": format!("steps[0] has \"value\" … like \"args\": [\"{SECRET}\"]. No step ran.")
        }});
        let s = summary("act", &input, Ok(&result));
        assert!(!leaks(&s), "{s:?}");
        assert!(!s.ok);
        // A long value is repeated cut to 60 characters: that piece is not kept either.
        let long = format!("{SECRET}{}", "x".repeat(70));
        let input = json!({ "steps": [{ "ref": "API key", "action": "setValue", "value": long }] });
        let result = json!({ "ok": false, "error": {
            "message": format!("like \"args\": [\"{}…. No step ran.", &long[..58])
        }});
        assert!(!leaks(&summary("act", &input, Ok(&result))));
        // Nor a key the summary leaves out, even with nothing in it.
        let input = json!({ "steps": [{ "ref": "API key", "action": "setValue", SECRET: [] }] });
        let result = json!({ "ok": false, "error": {
            "message": format!("steps[0] has \"{SECRET}\", which a step doesn't take.") } });
        assert!(!leaks(&summary("act", &input, Ok(&result))));
    }

    #[test]
    fn an_argument_is_only_shown_if_ui_sdk_returned_it_unchanged() {
        let set = |value: &str| json!({ "steps": [{ "ref": "API key", "action": "setValue", "args": [value] }] });
        // Repeating a private value does not change the field; the only change is the tab that opens.
        let tab = json!({ "ok": true, "steps": [{ "step": 0, "changes": [
            { "component": "tabs", "key": "value", "value": "general" }] }] });
        assert!(!leaks(&summary("act", &set(SECRET), Ok(&tab))));
        let private = json!({ "ok": true, "steps": [{ "step": 0, "changes": [
            { "component": "input", "key": "value", "value": REDACTED }] }] });
        assert!(!leaks(&summary("act", &set(SECRET), Ok(&private))));
        // Matching the tab's public change is not enough if the field's change is private.
        let both = json!({ "ok": true, "steps": [{ "step": 0, "changes": [
            { "component": "tabs", "key": "value", "value": SECRET },
            { "component": "input", "key": "value", "value": REDACTED }] }] });
        assert!(!leaks(&summary("act", &set(SECRET), Ok(&both))));
        let public = json!({ "ok": true, "steps": [{ "step": 0, "changes": [
            { "component": "input", "key": "value", "value": "Atlas" }] }] });
        let s = summary("act", &set("Atlas"), Ok(&public));
        assert_eq!(s.input["steps"][0]["args"], json!(["Atlas"]));
    }

    proptest::proptest! {
        /// Whatever the type of a value the summary does not show, and wherever the agent put it,
        /// an error that repeats it is not kept either.
        #[test]
        fn a_value_not_shown_is_not_in_the_error(
            secret in proptest::prop_oneof![
                proptest::bool::ANY.prop_map(Value::from),
                "S3[a-z0-9]{8}".prop_map(Value::from),
                (1_000_000_000u64..).prop_map(Value::from),
            ],
            place in 0..5usize,
        ) {
            let input = match place {
                0 => json!({ "steps": [{ "ref": "Secret", "action": "setChecked", "args": [secret] }] }),
                1 => json!({ "steps": [{ "ref": "Secret", "action": "setChecked", "value": secret }] }),
                2 => json!({ "steps": [secret] }),
                3 => json!({ "steps": [], "value": secret }),
                _ => json!({ "ref": "Secret", "action": "setChecked", "args": [secret] }),
            };
            let shown = secret.as_str().map_or(secret.to_string(), str::to_owned);
            let result = json!({ "ok": false, "error": {
                "message": format!("steps[0] … like \"args\": [{secret}]. No step ran.") } });
            let s = summary("act", &input, Ok(&result));
            proptest::prop_assert!(!format!("{} {:?}", s.input, s.error).contains(&shown), "{s:?}");
        }

        /// Whenever any change of a step touches a private value (in `value` or `previous`), or
        /// the tool is not one of the read-only ones, the secret never appears in `input`,
        /// `result` or `error`, even if another public change happens to echo the same value, and
        /// the summarized input stays within `MAX_INPUT`.
        #[test]
        fn private_step_never_leaks_args_result_or_error_and_respects_size_cap(
            secret in "SEC_[a-z0-9]{8,24}",
            tool in proptest::prop_oneof![
                proptest::strategy::Just("act".to_owned()),
                "[a-z]{3,12}".prop_filter("not read-only", |t| !matches!(t.as_str(), "snapshot" | "query" | "changes")),
            ],
            redact_in_previous in proptest::bool::ANY,
            echo_in_other_change in proptest::bool::ANY,
            extra_public in 0..4usize,
            pad_steps in 0..25usize,
        ) {
            let mut steps = vec![json!({ "ref": "Secret", "action": "setValue", "args": [secret] })];
            for k in 0..pad_steps {
                steps.push(json!({ "ref": format!("Field {k}"), "action": "setValue", "args": ["x".repeat(120)] }));
            }
            let mut changes = Vec::new();
            for k in 0..extra_public {
                changes.push(json!({ "component": "tabs", "key": "value", "value": format!("tab-{k}") }));
            }
            if echo_in_other_change {
                changes.push(json!({ "component": "tabs", "key": "value", "value": secret }));
            }
            if redact_in_previous {
                changes.push(json!({ "component": "input", "key": "value", "previous": REDACTED, "value": "" }));
            } else {
                changes.push(json!({ "component": "input", "key": "value", "value": REDACTED }));
            }
            let result = json!({
                "ok": false,
                "steps": [{ "step": 0, "result": format!("Set \"{secret}\"."), "changes": changes }],
                "error": { "step": 0, "message": format!("failed with \"{secret}\"") },
            });
            let s = summary(&tool, &json!({ "steps": steps }), Ok(&result));
            proptest::prop_assert!(!format!("{} {:?}", s.input, s.error).contains(&secret), "{s:?}");
            proptest::prop_assert!(s.input.to_string().len() <= MAX_INPUT, "{}", s.input.to_string().len());
        }
    }

    #[test]
    fn a_press_on_a_private_option_does_not_keep_what_ui_sdk_says_it_pressed() {
        // UI SDK names the button it pressed in clear (`Pressed "…"`), also on a private control.
        let input = json!({ "steps": [{ "ref": "Plan", "action": "press", "args": [SECRET] }] });
        for changes in [json!([{ "key": "value", "value": REDACTED }]), json!([])] {
            let result = json!({ "ok": true, "steps": [{ "step": 0,
                "result": format!("Pressed \"{SECRET}\"."), "changes": changes }] });
            assert!(!leaks(&summary("act", &input, Ok(&result))));
        }
    }

    #[test]
    fn a_huge_input_becomes_a_notice() {
        // 20 keys with 20 strings of 80: fits the per-level limits and weighs 32 KiB.
        let wide: Map<String, Value> = (0..20)
            .map(|i| (format!("k{i}"), json!(vec!["x".repeat(80); 20])))
            .collect();
        let s = summary("query", &json!({ "text": wide }), Ok(&json!([])));
        assert!(
            s.input.to_string().len() <= MAX_INPUT,
            "{}",
            s.input.to_string().len()
        );
    }
}
