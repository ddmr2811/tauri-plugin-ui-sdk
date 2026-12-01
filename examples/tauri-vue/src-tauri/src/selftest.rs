//! Live self-test of the bridge without MCP (`UI_SDK_SELFTEST=1`): one JSON line per step on stdout.

use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tauri_plugin_ui_sdk::{Error, UiSdkExt};
use tokio::sync::watch;

/// While closed, a page does not say hello. Opened once the self-test has seen `NotConnected`
/// (otherwise a fast WebView, WebView2, connects before the first `snapshot` and the check races),
/// and closed again around the first reload until the old page is seen disconnected.
static HELLO: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));

/// Waits until the self-test lets the page say hello.
pub async fn hello_allowed() {
    let _ = HELLO.subscribe().wait_for(|open| *open).await;
}

/// Releases [`hello_allowed`].
pub fn allow_hello() {
    HELLO.send_replace(true);
}

/// Every `on_page_load` the app receives, in order, with when it arrived. Reported on reload, so
/// a run on another WebView (WebView2) shows whether `Started` arrives, for which label and when.
static LOADS: Mutex<Vec<(Instant, Value)>> = Mutex::new(Vec::new());

/// Called from the app's `on_page_load`, which runs before the plugin's.
pub fn page_load(webview: &str, event: &str, url: &str) {
    if let Ok(mut loads) = LOADS.lock() {
        let load = json!({ "webview": webview, "event": event, "url": url });
        loads.push((Instant::now(), load));
    }
}

/// The page loads since `start`, each with `ms` after it.
fn loads_since(start: Instant) -> Value {
    let Ok(loads) = LOADS.lock() else {
        return Value::Null;
    };
    loads
        .iter()
        .filter(|(at, _)| *at >= start)
        .map(|(at, load)| {
            let mut load = load.clone();
            load["ms"] = json!(at.duration_since(start).as_millis() as u64);
            load
        })
        .collect()
}

pub fn report(step: &str, ok: bool, result: Value) {
    println!("{}", json!({ "step": step, "ok": ok, "result": result }));
}

async fn wait_until(what: &str, limit: Duration, done: impl Fn() -> bool) -> Result<(), String> {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > limit {
            return Err(format!(
                "{what}: did not happen within {} s",
                limit.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// In the `main` window (with two allowed windows, `window` is required).
fn in_main(mut input: Value) -> Value {
    if input.is_null() {
        input = json!({});
    }
    input["window"] = json!("main");
    input
}

async fn call(app: &AppHandle, tool: &str, input: Value) -> Result<Value, String> {
    app.ui_sdk()
        .call(tool, in_main(input))
        .await
        .map_err(|e| format!("{tool}: {e}"))
}

fn project_name(snapshot: &Value) -> Option<&Value> {
    snapshot
        .as_array()?
        .iter()
        .find(|c| c["label"] == "Project name")
}

/// The value of the expression `js` in the page.
async fn eval(app: &AppHandle, js: &str) -> Result<Value, String> {
    let webview = app.get_webview_window("main").ok_or("no main WebView")?;
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    webview
        .eval_with_callback(js, move |s| {
            let _ = tx.try_send(s);
        })
        .map_err(|e| e.to_string())?;
    let raw = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .map_err(|_| format!("the WebView did not return {js}"))?
        .ok_or("channel closed")?;
    serde_json::from_str(&raw).map_err(|e| format!("{js}: {e}: {raw}"))
}

/// The `#status` text read from the DOM, to check that "Delete project" did nothing.
async fn status_text(app: &AppHandle) -> Result<String, String> {
    let status = eval(app, "document.getElementById('status').textContent").await?;
    status
        .as_str()
        .map(String::from)
        .ok_or(format!("#status: {status}"))
}

/// A page with `ui-sdk:allow-confirm` calls `confirm` with text that can't be shown (bidi, a
/// 41-character label, a tab): the plugin rejects it without opening a dialog. If it opened
/// one, the promise would never settle and this would time out.
async fn confirm_rejects(app: &AppHandle) -> Result<Value, String> {
    eval(
        app,
        r#"(window.__probe = null, Promise.all([
            ["Deletes \u202eeht", "Title", "Allow", "Deny"],
            ["Deletes", "Title", "A".repeat(41), "Deny"],
            ["Deletes", "Tab\there", "Allow", "Deny"],
            ["Deletes", "Title", "\u2060", "Deny"],
          ].map(([text, title, yes, no]) => window.__TAURI_INTERNALS__
            .invoke("plugin:ui-sdk|confirm", { text, title, yes, no, id: 0 })
            .then((r) => `opened: ${r}`, (e) => `rejected: ${e}`)))
          .then((r) => { window.__probe = r }), null)"#,
    )
    .await?;
    let start = Instant::now();
    loop {
        let probe = eval(app, "window.__probe").await?;
        if !probe.is_null() {
            let ok = probe.as_array().is_some_and(|r| {
                r.iter().all(|r| {
                    r.as_str()
                        .is_some_and(|r| r.starts_with("rejected: confirm:"))
                })
            });
            return if ok {
                Ok(probe)
            } else {
                Err(format!("confirm did not reject: {probe}"))
            };
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err(
                "confirm with unshowable text did not answer within 5 s (did it open a dialog?)"
                    .into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn reload(app: &AppHandle) -> Result<(), String> {
    app.get_webview_window("main")
        .ok_or("no main WebView")?
        .reload()
        .map_err(|e| e.to_string())
}

pub async fn run(app: &AppHandle) -> Result<(), String> {
    let ui = app.ui_sdk();

    match ui.call("snapshot", in_main(Value::Null)).await {
        Err(Error::NotConnected) => {
            report("before-hello", true, Error::NotConnected.to_string().into());
            allow_hello();
        }
        other => {
            return Err(format!("expected NotConnected before hello: {other:?}"));
        }
    }

    let main = || ui.windows().iter().any(|w| w == "main");
    wait_until("hello", Duration::from_secs(20), main).await?;
    let names: Vec<Value> = ui
        .tools()
        .unwrap_or_default()
        .iter()
        .map(|t| t["name"].clone())
        .collect();
    report("hello", true, names.into());
    report("confirm-rejects-text", true, confirm_rejects(app).await?);

    let snapshot = call(app, "snapshot", Value::Null).await?;
    let labels: Vec<&str> = snapshot
        .as_array()
        .map(|a| a.iter().filter_map(|c| c["label"].as_str()).collect())
        .unwrap_or_default();
    for want in ["Project name", "Region", "Settings", "Delete project"] {
        if !labels.contains(&want) {
            return Err(format!("snapshot without \"{want}\": {snapshot}"));
        }
    }
    report("snapshot", true, snapshot);

    let query = call(app, "query", json!({ "within": "Region" })).await?;
    let items = query[0]["items"].as_array().map_or(0, Vec::len);
    if items != 3 {
        return Err(format!("query Region: expected 3 options: {query}"));
    }
    report("query", true, query);

    let set = call(
        app,
        "act",
        json!({ "steps": [{ "ref": "Project name", "action": "setValue", "args": ["Atlas"] }] }),
    )
    .await?;
    let after = call(app, "snapshot", Value::Null).await?;
    if set["ok"] != true || project_name(&after).map(|c| &c["value"]) != Some(&json!("Atlas")) {
        return Err(format!(
            "setValue not applied: {set} / {:?}",
            project_name(&after)
        ));
    }
    report("setValue", true, set);

    // With `allow`, "Delete project" opens the native dialog. Here nobody answers in time: after
    // 5 s (the self-test `timeout`) the step fails and the dialog closes on its own (the scripted
    // user of the live test checks that). Then another confirmation really asks and the user says No.
    let press = json!({ "steps": [{ "ref": "Delete project", "action": "press" }] });
    let delete = call(app, "act", press.clone()).await?;
    let refused = delete["ok"] == false
        && delete["error"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("No answer to press on") && m.contains("in 5 seconds"));
    let status = status_text(app).await?;
    if !refused || status != "Project active" {
        return Err(format!(
            "unanswered Delete project was not rejected: {delete} / #status \"{status}\""
        ));
    }
    report(
        "delete-no-answer",
        true,
        json!({ "act": delete, "status": status }),
    );
    // After the withdrawn dialog closes, the app does not ask for 2 s (COOLDOWN).
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let again = call(app, "act", press).await?;
    let said_no = again["error"]["message"]
        .as_str()
        .is_some_and(|m| m.contains("said no"));
    let status = status_text(app).await?;
    if !said_no || status != "Project active" {
        return Err(format!(
            "the next confirmation did not come back as No: {again} / #status \"{status}\""
        ));
    }
    report(
        "delete-after",
        true,
        json!({ "act": again, "status": status }),
    );

    // Close the gate first: the reloaded page cannot say hello until the self-test has seen the
    // old one disconnected. Otherwise a fast WebView (WebView2) reconnects between two polls.
    HELLO.send_replace(false);
    let start = Instant::now();
    reload(app)?;
    wait_until("disconnect on reload", Duration::from_secs(10), || !main())
        .await
        .map_err(|e| format!("{e}; on_page_load after reload: {}", loads_since(start)))?;
    let gone_ms = start.elapsed().as_millis() as u64;
    allow_hello();
    wait_until("hello after reload", Duration::from_secs(20), main)
        .await
        .map_err(|e| format!("{e}; on_page_load after reload: {}", loads_since(start)))?;
    report(
        "reload",
        true,
        json!({ "disconnected_ms": gone_ms, "on_page_load": loads_since(start) }),
    );
    let reloaded = call(app, "snapshot", Value::Null).await?;
    // The new page does not keep "Atlas": the snapshot comes from the reloaded page.
    if project_name(&reloaded).map(|c| &c["value"]) == Some(&json!("Atlas")) {
        return Err(format!("still \"Atlas\" after reload: {reloaded}"));
    }
    report("snapshot-after-reload", true, reloaded);

    // Again with the gate open, as in the real app: whatever the order of `Started` and the new
    // page's hello, the bridge must end up connected to the new page (not "Atlas" any more).
    let set = call(
        app,
        "act",
        json!({ "steps": [{ "ref": "Project name", "action": "setValue", "args": ["Atlas"] }] }),
    )
    .await?;
    if set["ok"] != true {
        return Err(format!("setValue before the open-gate reload: {set}"));
    }
    let start = Instant::now();
    reload(app)?;
    // `Started` comes before `Finished`: once `Finished` is in, the plugin has handled `Started`,
    // so a disconnect it makes cannot land after the check below.
    let finished = || {
        LOADS.lock().is_ok_and(|l| {
            l.iter().any(|(at, load)| {
                *at >= start && load["webview"] == "main" && load["event"] == "Finished"
            })
        })
    };
    wait_until("page load after reload", Duration::from_secs(20), finished)
        .await
        .map_err(|e| format!("{e}; on_page_load after reload: {}", loads_since(start)))?;
    loop {
        let last = match call(app, "snapshot", Value::Null).await {
            Ok(s) if project_name(&s).is_some_and(|c| c["value"] != "Atlas") => break,
            Ok(s) => format!("{:?}", project_name(&s)),
            Err(e) => e,
        };
        if start.elapsed() > Duration::from_secs(20) {
            return Err(format!(
                "open-gate reload: not connected to the new page within 20 s ({last}); \
                 on_page_load after reload: {}",
                loads_since(start)
            ));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    report(
        "reload-open-gate",
        true,
        json!({ "ms": start.elapsed().as_millis() as u64, "on_page_load": loads_since(start) }),
    );
    Ok(())
}
