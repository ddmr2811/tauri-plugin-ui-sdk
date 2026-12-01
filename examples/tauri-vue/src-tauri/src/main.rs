// No console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod selftest;

use tauri_plugin_ui_sdk::UiSdkExt;

fn selftest_on() -> bool {
    std::env::var("UI_SDK_SELFTEST").as_deref() == Ok("1")
}

/// Optional CSS file injected into each WebView when recording demos (`UI_SDK_EXTRA_CSS`, debug
/// builds only). Unset by default so the example's look and E2E tests do not change.
#[cfg(debug_assertions)]
fn extra_css() -> Option<String> {
    let path = std::env::var_os("UI_SDK_EXTRA_CSS")?;
    if path.is_empty() {
        return None;
    }
    match std::fs::read_to_string(&path) {
        Ok(css) => Some(css),
        Err(e) => {
            eprintln!(
                "UI_SDK_EXTRA_CSS: could not read {}: {e}",
                path.to_string_lossy()
            );
            None
        }
    }
}

#[cfg(not(debug_assertions))]
fn extra_css() -> Option<String> {
    None
}

/// The `timeout` for `createAgent` in the page: 5 s in the self-test, to check that an
/// unanswered dialog rejects the step; otherwise UI SDK's default (5 min). The page calls it
/// before `connect`, so in the self-test it also holds the hello until the self-test allows it.
#[tauri::command]
async fn confirm_timeout_ms() -> Option<u64> {
    if !selftest_on() {
        return None;
    }
    selftest::hello_allowed().await;
    Some(5_000)
}

fn main() {
    let extra_css = extra_css();
    tauri::Builder::default()
        // "intruder" is not in the list: its page cannot connect (the E2E checks this).
        .plugin(
            tauri_plugin_ui_sdk::Builder::default()
                .webviews(["main", "overlay"])
                .build(),
        )
        .on_page_load(move |webview, payload| {
            if selftest_on() {
                selftest::page_load(
                    webview.label(),
                    &format!("{:?}", payload.event()),
                    payload.url().as_str(),
                );
            }
            if let Some(css) = &extra_css
                && payload.event() == tauri::webview::PageLoadEvent::Finished
                && let Ok(lit) = serde_json::to_string(css)
            {
                let js = format!(
                    "(() => {{ let s = document.getElementById('ui-sdk-extra-css'); \
                     if (!s) {{ s = document.createElement('style'); s.id = 'ui-sdk-extra-css'; document.head.appendChild(s); }} \
                     s.textContent = {lit}; }})()"
                );
                let _ = webview.eval(&js);
            }
        })
        .invoke_handler(tauri::generate_handler![confirm_timeout_ms])
        .setup(|app| {
            // The log of what the agent does can also be read from Rust. With
            // UI_SDK_LOG_STDERR=1 (the E2E), one line per call on stderr; otherwise it stays in the
            // app: whoever reads its stderr would see the user's answers. The panel uses `log`.
            if std::env::var("UI_SDK_LOG_STDERR").as_deref() == Ok("1") {
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let mut since = 0;
                    loop {
                        for entry in handle.ui_sdk().log(Some(since)) {
                            since = entry["n"].as_u64().unwrap_or(since);
                            eprintln!("log: {entry}");
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    }
                });
            }
            if selftest_on() {
                let app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let code = match selftest::run(&app).await {
                        Ok(()) => 0,
                        Err(e) => {
                            selftest::report("failed", false, e.into());
                            1
                        }
                    };
                    std::process::exit(code);
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("could not start the app");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{sync::Arc, time::Duration};
    use tauri_plugin_ui_sdk_core::{Calls, Error, Page};

    /// Exercises the real `confirm_timeout_ms` command that the page awaits before `connect`:
    /// with `UI_SDK_SELFTEST=1`, an instant page (0 ms, like WebView2) cannot connect until the
    /// self-test observes `NotConnected` and opens the gate.
    #[tokio::test]
    async fn confirm_timeout_ms_holds_instant_page_until_not_connected_is_seen() {
        #[derive(Clone)]
        struct Echo(Arc<Calls<Echo>>);
        impl Page for Echo {
            fn send(&self, msg: Value) -> Result<(), String> {
                if let Some(id) = msg["id"].as_u64() {
                    self.0.respond(id, Ok(json!(["ok"])));
                }
                Ok(())
            }
        }

        // SAFETY: only test in this binary.
        unsafe { std::env::set_var("UI_SDK_SELFTEST", "1") };
        let calls = Arc::new(Calls::<Echo>::default());
        let page_calls = calls.clone();
        let page = tokio::spawn(async move {
            let timeout = confirm_timeout_ms().await;
            page_calls.connect(Echo(page_calls.clone()));
            timeout
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            calls.call("snapshot", Value::Null).await,
            Err(Error::NotConnected),
            "page connected before self-test saw NotConnected"
        );
        selftest::allow_hello();
        assert_eq!(page.await.unwrap(), Some(5_000));
        assert_eq!(calls.call("snapshot", Value::Null).await, Ok(json!(["ok"])));
    }
}
