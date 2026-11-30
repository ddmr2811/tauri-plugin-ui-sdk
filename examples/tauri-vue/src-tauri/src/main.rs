// No console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod selftest;

use tauri_plugin_ui_sdk::UiSdkExt;

fn selftest_on() -> bool {
    std::env::var("UI_SDK_SELFTEST").as_deref() == Ok("1")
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
    tauri::Builder::default()
        // "intruder" is not in the list: its page cannot connect (the E2E checks this).
        .plugin(
            tauri_plugin_ui_sdk::Builder::default()
                .webviews(["main", "overlay"])
                .build(),
        )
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
