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
    let mut hidden = Vec::new();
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
            _ if hidden.is_empty() => cut(&e, MAX_ERROR),
            Some(step) => format!("{REDACTED} (step {step})"),
            None => REDACTED.to_owned(),
        },
    );
    Summary { input, ok, error }
}

/// The steps of `act`. What is not shown in clear goes to `hidden`, to remove it from the error.
fn act(input: &Value, result: Option<&Value>, hidden: &mut Vec<Value>) -> Value {
    let Some(steps) = input["steps"].as_array() else {
        leaves(input, hidden);
        return json!("[not a list of steps]");
    };
    for (key, value) in input.as_object().into_iter().flatten() {
        if key != "steps" {
            leaves(value, hidden);
        }
    }
    let done = |i: usize| done(result, i);
    let mut out = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        let Value::Object(step) = step else {
            leaves(step, hidden);
            if i < MAX_ITEMS {
                out.push(json!(REDACTED));
            }
            continue;
        };
        let mut item = Map::new();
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
                        leaves(value, hidden);
                        item.insert(key.clone(), json!(REDACTED));
                    }
                }
                // What UI SDK does not expect (e.g. `value` instead of `args`) is not kept.
                _ => leaves(value, hidden),
            }
        }
        // What UI SDK says the step did (`Pressed "Delete".`), already without the private parts.
        if let Some(said) = done(i).and_then(|s| s["result"].as_str()) {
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

/// The strings and numbers in `value`.
fn leaves(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::String(_) | Value::Number(_) => out.push(value.clone()),
        Value::Array(items) => items.iter().for_each(|v| leaves(v, out)),
        Value::Object(map) => map.values().for_each(|v| leaves(v, out)),
        _ => {}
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
