//! The `ui-sdk` plugin. With the `agent` feature, Rust can call the `snapshot`, `query` and
//! `act` tools of the UI SDK `agent` that each allowed page connects with `connect(agent)`
//! (package `tauri-plugin-ui-sdk-api`). Without the feature it does nothing.
//!
//! With the feature and `UI_SDK_AGENT=1` at startup, it also opens the local transport for
//! `ui-sdk-mcp` (`127.0.0.1`, a token per launch, a discovery file that is deleted on exit).
//!
//! It also provides `confirm`, the native dialog `allow` uses to ask the user.

use tauri::{
    Runtime,
    plugin::{self, TauriPlugin},
};

#[cfg(feature = "agent")]
pub use agent::{Error, UiSdk, UiSdkExt};

#[cfg(feature = "agent")]
mod confirm;
#[cfg(feature = "agent")]
mod log;

/// Creates the `ui-sdk` plugin for the `main` WebView.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::default().build()
}

/// Configures the plugin: which webviews may connect. [`init`] is `Builder::default().build()`.
///
/// ```no_run
/// tauri::Builder::default()
///     .plugin(tauri_plugin_ui_sdk::Builder::default().webviews(["main", "overlay"]).build());
/// ```
pub struct Builder {
    #[cfg_attr(not(feature = "agent"), allow(dead_code))]
    webviews: Vec<String>,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            webviews: vec!["main".into()],
        }
    }
}

impl Builder {
    /// Only the page in this WebView may connect. Defaults to `main`.
    pub fn webview(self, label: impl Into<String>) -> Self {
        self.webviews([label])
    }

    /// The WebViews whose pages may connect, by exact label (no wildcards). With more than one,
    /// the agent picks one with the `window` argument, which is required.
    pub fn webviews<L: Into<String>>(mut self, labels: impl IntoIterator<Item = L>) -> Self {
        self.webviews.clear();
        for label in labels.into_iter().map(Into::into) {
            if !self.webviews.contains(&label) {
                self.webviews.push(label);
            }
        }
        self
    }

    /// Builds the plugin, to pass to `tauri::Builder::plugin`.
    pub fn build<R: Runtime>(self) -> TauriPlugin<R> {
        let builder = plugin::Builder::new("ui-sdk");
        #[cfg(feature = "agent")]
        let builder = agent::wire(builder, self.webviews);
        builder.build()
    }
}

#[cfg(feature = "agent")]
mod agent {
    use std::{path::PathBuf, sync::Arc};

    use serde_json::{Value, json};
    use tauri::{
        AppHandle, Manager, RunEvent, Runtime, State, Webview, WindowEvent, ipc::Channel,
        plugin::Builder, webview::PageLoadEvent,
    };
    use tauri_plugin_ui_sdk_core::{Calls, Page, transport};

    pub use tauri_plugin_ui_sdk_core::Error;

    /// A connected page: its call channel and the tools it sent in `hello`.
    #[derive(Clone)]
    pub(crate) struct Connected {
        on_call: Channel<Value>,
        tools: Vec<Value>,
    }

    impl Page for Connected {
        fn send(&self, message: Value) -> Result<(), String> {
            self.on_call.send(message).map_err(|e| e.to_string())
        }
    }

    pub struct UiSdk {
        /// One connection per allowed WebView, in list order.
        pages: Vec<(String, Calls<Connected>)>,
        log: crate::log::Log,
    }

    impl UiSdk {
        /// Calls the tool `tool` (`snapshot`, `query`, `act` or `changes`) of the page's `agent`
        /// and returns its result as is. Timeout: 30 s, or 6 min for `act`.
        /// With more than one allowed WebView, `input.window` (required) picks which one, and is
        /// removed before the input is passed to the page.
        /// Every call is recorded in the app's log ([`UiSdk::log`]).
        pub async fn call(&self, tool: &str, mut input: Value) -> Result<Value, Error> {
            let routed = self.route(&mut input);
            let window = routed.as_ref().ok().map(|(label, _)| label.clone());
            let mut entry = self.log.start(tool, window);
            entry.input = input.clone();
            let key = entry.key;
            let reply = match routed {
                Ok((_, calls)) => {
                    calls
                        .call_noted(tool, input, |id| self.log.sent(key, id))
                        .await
                }
                Err(e) => Err(e),
            };
            entry.finish(&reply);
            reply
        }

        fn route(&self, input: &mut Value) -> Result<(String, &Calls<Connected>), Error> {
            match self.pages.as_slice() {
                [] => Err(Error::NotConnected),
                [(label, calls)] => Ok((label.clone(), calls)),
                _ => {
                    let window = input.as_object_mut().and_then(|m| m.remove("window"));
                    let found = window
                        .as_ref()
                        .and_then(Value::as_str)
                        .and_then(|w| self.pages.iter().find(|(l, _)| l == w));
                    found
                        .map(|(l, c)| (l.clone(), c))
                        .ok_or_else(|| Error::Window {
                            asked: window,
                            open: self.windows(),
                        })
                }
            }
        }

        /// What the agent has done, oldest first, after entry `since` (the `n` of the last one
        /// read): `{n, at, tool, window, input, ok, error?, confirm?}`.
        /// Keeps the last 200, with private arguments as `"[redacted]"`. It is for the app only:
        /// the agent does not see it.
        pub fn log(&self, since: Option<u64>) -> Vec<Value> {
            self.log.entries(since)
        }

        pub(crate) fn log_book(&self) -> &crate::log::Log {
            &self.log
        }

        /// The labels of the connected WebViews, in list order.
        pub fn windows(&self) -> Vec<String> {
            self.pages
                .iter()
                .filter(|(_, calls)| calls.page().is_some())
                .map(|(label, _)| label.clone())
                .collect()
        }

        /// The `{name, description, inputSchema}` definitions the connected pages sent: those of
        /// the first one and, from the others, any that are missing. With more than one allowed
        /// WebView, each one gets the required `window` argument listing the connected ones.
        pub fn tools(&self) -> Option<Vec<Value>> {
            let open: Vec<_> = self
                .pages
                .iter()
                .filter_map(|(label, calls)| Some((label, calls.page()?.tools)))
                .collect();
            if open.is_empty() {
                return None;
            }
            let mut tools: Vec<Value> = Vec::new();
            for tool in open.iter().flat_map(|(_, tools)| tools) {
                if !tools.iter().any(|t| t.get("name") == tool.get("name")) {
                    tools.push(tool.clone());
                }
            }
            if self.pages.len() > 1 {
                let window = json!({
                    "type": "string",
                    "enum": open.iter().map(|(label, _)| label).collect::<Vec<_>>(),
                    "description": "The app window to use, one of the open ones. Each window has \
                        its own components, refs and `changes` cursor.",
                });
                for tool in &mut tools {
                    if let Some(schema) = tool.get_mut("inputSchema").and_then(Value::as_object_mut)
                        && let Some(properties) = schema
                            .entry("properties")
                            .or_insert_with(|| json!({}))
                            .as_object_mut()
                    {
                        properties.insert("window".into(), window.clone());
                        match schema.entry("required").or_insert_with(|| json!([])) {
                            Value::Array(required) if !required.contains(&json!("window")) => {
                                required.push(json!("window"))
                            }
                            Value::Array(_) => {}
                            other => *other = json!(["window"]),
                        }
                    }
                }
            }
            Some(tools)
        }

        fn calls(&self, label: &str) -> Option<&Calls<Connected>> {
            self.pages.iter().find(|(l, _)| l == label).map(|(_, c)| c)
        }

        /// Only the pages in allowed WebViews may send `hello`, respond, ask the user and read the
        /// log, each one only its own.
        pub(crate) fn check<R: Runtime>(
            &self,
            webview: &Webview<R>,
            command: &str,
        ) -> Result<&Calls<Connected>, String> {
            self.calls(webview.label()).ok_or_else(|| {
                let e = format!(
                    "ui-sdk: webview \"{}\" is not allowed ({command})",
                    webview.label()
                );
                eprintln!("{e}");
                e
            })
        }
    }

    pub trait UiSdkExt<R: Runtime> {
        fn ui_sdk(&self) -> &UiSdk;
    }

    impl<R: Runtime, T: Manager<R>> UiSdkExt<R> for T {
        fn ui_sdk(&self) -> &UiSdk {
            self.state::<UiSdk>().inner()
        }
    }

    /// The tools the bridge publishes.
    const KNOWN_TOOLS: [&str; 4] = ["snapshot", "query", "act", "changes"];

    #[tauri::command]
    fn hello<R: Runtime>(
        webview: Webview<R>,
        ui_sdk: State<'_, UiSdk>,
        tools: Vec<Value>,
        on_call: Channel<Value>,
    ) -> Result<(), String> {
        let calls = ui_sdk.check(&webview, "hello")?;
        // Only UI SDK's and `changes` (from `connect`): a compromised page cannot publish tools
        // of its own. Their descriptions do pass through as is (see the README's security
        // section, "Does not protect").
        let tools: Vec<Value> = tools
            .into_iter()
            .filter(|t| t["name"].as_str().is_some_and(|n| KNOWN_TOOLS.contains(&n)))
            .collect();
        // With several windows, `window` belongs to the bridge: a tool with its own is not
        // overwritten.
        if ui_sdk.pages.len() > 1
            && tools
                .iter()
                .any(|t| t["inputSchema"]["properties"].get("window").is_some())
        {
            // The new `connect()` already closed the previous session: drop it from the `enum`.
            calls.disconnect();
            return Err("ui-sdk: a tool already has a `window` argument".into());
        }
        calls.connect(Connected { on_call, tools });
        Ok(())
    }

    #[tauri::command]
    fn respond<R: Runtime>(
        webview: Webview<R>,
        ui_sdk: State<'_, UiSdk>,
        id: u64,
        ok: bool,
        result: Option<Value>,
        error: Option<String>,
    ) -> Result<(), String> {
        let calls = ui_sdk.check(&webview, "respond")?;
        let reply = if ok {
            Ok(result.unwrap_or(Value::Null))
        } else {
            Err(error.unwrap_or_default())
        };
        // A reply with no pending call (repeated, timed out or from before a reload) is ignored.
        calls.respond(id, reply);
        Ok(())
    }

    /// The log of what the agent does, for the app's page (`ui-sdk:allow-log`).
    #[tauri::command]
    fn log<R: Runtime>(
        webview: Webview<R>,
        ui_sdk: State<'_, UiSdk>,
        since: Option<u64>,
    ) -> Result<Vec<Value>, String> {
        ui_sdk.check(&webview, "log")?;
        Ok(ui_sdk.log(since))
    }

    /// The local transport calls the page through the app.
    struct Bridge<R: Runtime>(AppHandle<R>);

    impl<R: Runtime> transport::Agent for Bridge<R> {
        fn tools(&self) -> Option<Vec<Value>> {
            self.0.ui_sdk().tools()
        }
        async fn call(&self, tool: &str, input: Value) -> Result<Value, Error> {
            self.0.ui_sdk().call(tool, input).await
        }
    }

    /// The published discovery file, to delete it on exit.
    struct Discovery(PathBuf);

    /// Only with `UI_SDK_AGENT=1`: without it no port is opened.
    fn start_transport<R: Runtime>(app: &AppHandle<R>) {
        if std::env::var("UI_SDK_AGENT").as_deref() != Ok("1") {
            return;
        }
        let name = app.package_info().name.clone();
        match transport::listen(&name) {
            Ok((listener, token, file)) => {
                app.manage(Discovery(file));
                let bridge = Arc::new(Bridge(app.clone()));
                tauri::async_runtime::spawn(transport::serve(listener, token, name, bridge));
            }
            Err(e) => eprintln!("ui-sdk: could not open the local transport: {e}"),
        }
    }

    pub(crate) fn wire<R: Runtime>(builder: Builder<R>, webviews: Vec<String>) -> Builder<R> {
        builder
            .invoke_handler(tauri::generate_handler![
                hello,
                respond,
                log,
                crate::confirm::confirm,
                crate::confirm::dismiss
            ])
            .setup(move |app, _| {
                let pages = webviews.into_iter().map(|l| (l, Calls::default()));
                app.manage(UiSdk {
                    pages: pages.collect(),
                    log: Default::default(),
                });
                start_transport(app);
                Ok(())
            })
            .on_event(|app, event| match event {
                RunEvent::Exit => {
                    if let Some(file) = app.try_state::<Discovery>() {
                        let _ = std::fs::remove_file(&file.0);
                    }
                }
                // When a window closes, its page goes away and its dialog closes. Without Tauri's
                // `unstable` feature, each window has a single WebView, with the same label.
                RunEvent::WindowEvent {
                    label,
                    event: WindowEvent::Destroyed,
                    ..
                } => {
                    // Disconnect before retiring any dialog: paired with `confirm::take_for`, this
                    // closes the race where a confirm IPC is in flight when the window closes.
                    if let Some(calls) = app.ui_sdk().calls(label) {
                        calls.disconnect();
                    }
                    crate::confirm::page_gone(label);
                }
                _ => {}
            })
            .on_page_load(|webview, payload| {
                // Only on start: `Finished` may arrive after the new page's `hello`.
                if matches!(payload.event(), PageLoadEvent::Started) {
                    if let Some(calls) = webview.ui_sdk().calls(webview.label()) {
                        calls.disconnect();
                    }
                    crate::confirm::page_gone(webview.window().label());
                }
            })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            /// With 2+ allowed windows, `route` requires `input.window` to be a listed label,
            /// removes it before passing the input to UI SDK and preserves all other fields; with
            /// 1 window it leaves `input` untouched; with 0 it returns `NotConnected`.
            #[test]
            fn route_requires_listed_window_for_multi_window_and_strips_it(
                raw_labels in proptest::collection::vec("[a-z]{2,8}", 0..5),
                pick_listed in any::<bool>(),
                pick_idx in 0usize..5,
                other_asked in prop::option::of(prop_oneof![
                    "[a-z]{2,8}".prop_map(Value::String),
                    any::<i64>().prop_map(Value::from),
                    Just(Value::Null),
                ]),
                extra_val in "[a-z0-9]{0,12}",
                non_object in any::<bool>(),
            ) {
                let builder = crate::Builder::default().webviews(raw_labels.iter().cloned());
                let labels = builder.webviews;
                // Deduplication keeps first-seen order without duplicates.
                let mut seen = std::collections::HashSet::new();
                for l in &labels {
                    proptest::prop_assert!(seen.insert(l.clone()), "duplicate label {l}");
                }
                let ui = UiSdk {
                    pages: labels.iter().cloned().map(|l| (l, Calls::default())).collect(),
                    log: Default::default(),
                };
                let asked = if pick_listed && !labels.is_empty() {
                    Some(Value::String(labels[pick_idx % labels.len()].clone()))
                } else {
                    other_asked
                };
                let mut input = if non_object {
                    json!(extra_val)
                } else {
                    let mut m = serde_json::Map::new();
                    m.insert("extra".into(), json!(extra_val));
                    if let Some(w) = &asked {
                        m.insert("window".into(), w.clone());
                    }
                    Value::Object(m)
                };
                let before = input.clone();
                let res = ui.route(&mut input);
                match labels.as_slice() {
                    [] => proptest::prop_assert!(matches!(res, Err(Error::NotConnected))),
                    [only] => {
                        let (picked, _) = res.expect("single window always routes");
                        proptest::prop_assert_eq!(picked, only.as_str());
                        proptest::prop_assert_eq!(input, before);
                    }
                    _ => {
                        let valid_window = (!non_object)
                            .then(|| asked.as_ref().and_then(Value::as_str))
                            .flatten()
                            .filter(|w| labels.iter().any(|l| l == w));
                        match valid_window {
                            Some(w) => {
                                let (picked, _) = res.expect("listed window must route");
                                proptest::prop_assert_eq!(picked, w);
                                proptest::prop_assert!(input.get("window").is_none());
                                proptest::prop_assert_eq!(input.get("extra"), Some(&json!(extra_val)));
                            }
                            None => {
                                let rejected = matches!(res, Err(Error::Window { .. }));
                                proptest::prop_assert!(rejected);
                            }
                        }
                    }
                }
            }
        }
    }
}
