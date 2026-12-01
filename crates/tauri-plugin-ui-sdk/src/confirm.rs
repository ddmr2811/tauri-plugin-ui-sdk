//! Native confirmation for irreversible actions (`confirm` in `tauri-plugin-ui-sdk-api`).
//!
//! A keystroke meant for another window cannot accept: the default, focused button is `no`, so
//! Enter, Space and Esc decline; `yes` is disabled for the first second and has no keyboard
//! shortcut. Accepting takes a click, or Tab to `yes` and pressing it.
//! The text and labels are shown as is, without markup or links.
//!
//! At most one dialog open in the whole app. If the call aborts (or the page goes away), the
//! dialog closes as `no`, and the app does not ask again until [`COOLDOWN`] later. The same
//! after a "no" from the user: the agent cannot ask again right away.

use std::{
    collections::BTreeMap,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use tauri::{Runtime, Webview};

use crate::UiSdkExt;

/// What the user answered, for the log: `allowed` (said yes), `denied` (said no), `closed` (the
/// call aborted or the page went away) or `not asked` (another dialog was open).
type Answer = &'static str;

fn answer(said_yes: bool, still: bool) -> Answer {
    match (still, said_yes) {
        (false, _) => "closed",
        (true, true) => "allowed",
        (true, false) => "denied",
    }
}

/// How long `yes` stays disabled after the dialog opens.
#[cfg(any(windows, target_os = "linux"))]
const YES_DELAY_MS: u32 = 1000;

/// After a retired or declined dialog closes, the app keeps from asking for this long: so the
/// agent cannot cancel the dialog the user was about to accept and swap in another one in the
/// same place, nor repeat it without pause after a "no".
const COOLDOWN: Duration = Duration::from_secs(2);

/// What a window holds. At most one `Open` in the whole app.
enum Slot {
    /// An open native dialog: the id the page gave it and a number of its own. `retired`: the
    /// call aborted or the page went away, and the dialog closes as `no`.
    Open { id: u32, seq: u64, retired: bool },
    /// A retired or declined dialog closed: nothing is asked until then.
    Cooling(Instant),
}

struct Slots {
    windows: BTreeMap<String, Slot>,
    /// Ids of calls dismissed before their dialog opened: those do not open. The page draws them
    /// at random, so one list serves the whole app; the oldest goes past [`MAX_EARLY`].
    early: Vec<u32>,
}

impl Slots {
    const fn new() -> Self {
        Self {
            windows: BTreeMap::new(),
            early: Vec::new(),
        }
    }

    fn take_at(&mut self, window: &str, id: u32, now: Instant) -> Option<u64> {
        // One at a time in the whole app: otherwise the agent would cancel the one in one window
        // and open another in the window next to it, where the user was about to click.
        if self.windows.values().any(|slot| match slot {
            Slot::Open { .. } => true,
            Slot::Cooling(until) => now < *until,
        }) {
            return None;
        }
        if let Some(at) = self.early.iter().position(|early| *early == id) {
            self.early.remove(at);
            return None;
        }
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        self.windows.insert(
            window.into(),
            Slot::Open {
                id,
                seq,
                retired: false,
            },
        );
        Some(seq)
    }

    fn is_current(&self, window: &str, seq: u64) -> bool {
        matches!(
            self.windows.get(window),
            Some(Slot::Open { seq: s, retired: false, .. }) if *s == seq
        )
    }

    fn release_at(&mut self, window: &str, seq: u64, denied: bool, now: Instant) {
        if let Some(Slot::Open {
            seq: open_seq,
            retired,
            ..
        }) = self.windows.get(window)
            && *open_seq == seq
        {
            if *retired || denied {
                self.windows
                    .insert(window.into(), Slot::Cooling(now + COOLDOWN));
            } else {
                self.windows.remove(window);
            }
        }
    }

    /// Retires the window's dialog: the one for call `id` or, with `None`, any.
    fn retire(&mut self, window: &str, id: Option<u32>) {
        match self.windows.get_mut(window) {
            Some(Slot::Open {
                id: open, retired, ..
            }) if id.is_none_or(|id| id == *open) => *retired = true,
            // Not open yet: when it comes, it does not open.
            _ => {
                if let Some(id) = id {
                    if self.early.len() == MAX_EARLY {
                        self.early.remove(0);
                    }
                    self.early.push(id);
                }
            }
        }
    }
}

const MAX_EARLY: usize = 16;
static SLOTS: Mutex<Slots> = Mutex::new(Slots::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

fn slots() -> MutexGuard<'static, Slots> {
    SLOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The app's dialog reservation. Released when the native dialog closes, also if it was retired
/// earlier: until then no other one opens, in any window.
struct Open {
    window: String,
    seq: u64,
    /// The user said no (or closed the dialog): releasing it also starts the cooldown.
    denied: bool,
}

impl Open {
    fn take(window: &str, id: u32) -> Option<Self> {
        let seq = slots().take_at(window, id, Instant::now())?;
        Some(Open {
            window: window.into(),
            seq,
            denied: false,
        })
    }

    /// Whether this dialog still stands (has not been retired).
    fn watch(&self) -> impl Fn() -> bool + Send + 'static {
        let (window, seq) = (self.window.clone(), self.seq);
        move || slots().is_current(&window, seq)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        slots().release_at(&self.window, self.seq, self.denied, Instant::now());
    }
}

/// Outcome of trying to take the app's dialog slot for a call.
enum Take {
    Open(Open),
    NotAsked,
    Closed,
}

/// Takes the slot only while `live()` (the agent call that triggered `confirm`) is still active.
/// Checking `live()` after reserving `Slot::Open`, together with `calls.disconnect()` before
/// `page_gone()` on reload or close, closes the race where a page reloads while an agent-triggered
/// `confirm` (`call: Some(_)`) is in flight. Manual app calls without a `call` id have no pending
/// call to check and pass `live() == true`.
fn take_for(window: &str, id: u32, live: impl Fn() -> bool) -> Take {
    if !live() {
        return Take::Closed;
    }
    let Some(open) = Open::take(window, id) else {
        return Take::NotAsked;
    };
    if !live() {
        drop(open);
        return Take::Closed;
    }
    Take::Open(open)
}

/// Retires the window's dialog: the one for call `id` or, with `None`, any.
fn retire(window: &str, id: Option<u32>) {
    slots().retire(window, id);
}

/// The page aborts call `id`: its dialog closes as `no`.
#[tauri::command]
pub(crate) fn dismiss<R: Runtime>(webview: Webview<R>, id: u32) -> Result<(), String> {
    webview.ui_sdk().check(&webview, "dismiss")?;
    retire(webview.window().label(), Some(id));
    Ok(())
}

/// The window's page reloads or navigates: nobody is waiting for its dialog any more.
pub(crate) fn page_gone(window: &str) {
    retire(window, None);
}

/// What can be shown: at most `max` characters, with no control characters (except `\n` if
/// `newlines`) and no bidi marks, so nothing hides or flips around in the dialog.
fn showable(s: &str, max: usize, newlines: bool) -> bool {
    s.chars().count() <= max
        && !s.chars().any(|c| {
            (c.is_control() && !(newlines && c == '\n'))
                || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Whether anything shows: a character that is neither whitespace nor
/// `Default_Ignorable_Code_Point` (Unicode 16, `DerivedCoreProperties.txt`), such as U+00AD,
/// U+200B, U+2060 or U+FEFF.
fn visible(s: &str) -> bool {
    s.chars().any(|c| {
        !c.is_whitespace()
            && !matches!(c,
                '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
                | '\u{ffa0}' | '\u{fff0}'..='\u{fff8}' | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
    })
}

#[tauri::command]
pub(crate) async fn confirm<R: Runtime>(
    webview: Webview<R>,
    text: String,
    title: String,
    yes: String,
    no: String,
    id: u32,
    call: Option<u64>,
) -> Result<bool, String> {
    // Only pages on the list, like `hello`: the capability alone is not enough.
    let calls = webview.ui_sdk().check(&webview, "confirm")?;
    let window = webview.window();
    if !showable(&text, 600, true) || ![&title, &yes, &no].iter().all(|s| showable(s, 40, false)) {
        return Err(
            "confirm: text over 600 characters, title or label over 40, or with control or \
             bidi characters"
                .into(),
        );
    }
    if ![&title, &yes, &no].iter().all(|s| visible(s)) {
        return Err("confirm: title or label without any visible character".into());
    }
    // For the log: the agent call the page was running (`call`).
    let note = |answer| {
        window
            .ui_sdk()
            .log_book()
            .answered(window.label(), call, answer)
    };
    // With a dialog open in the app, a retired/declined one cooling down, or the originating call
    // already gone (page reload, close or cancel), no dialog opens.
    let open = match take_for(window.label(), id, || {
        call.is_none_or(|c| calls.is_pending(c))
    }) {
        Take::Open(open) => open,
        Take::NotAsked => {
            note("not asked");
            return Ok(false);
        }
        Take::Closed => {
            note("closed");
            return Ok(false);
        }
    };
    let (tx, mut rx) = tauri::async_runtime::channel(1);
    #[cfg(windows)]
    {
        let parent = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
        std::thread::spawn(move || {
            let current = open.watch();
            // Retired before opening: no flicker.
            let said_yes = current() && win::ask(parent, &text, &title, &yes, &no, &current);
            let answer = answer(said_yes, current());
            let mut open = open;
            open.denied = answer == "denied";
            drop(open);
            let _ = tx.try_send(answer);
        });
    }
    #[cfg(target_os = "linux")]
    {
        let main = window.clone();
        window
            .run_on_main_thread(move || {
                // Window already destroyed: no orphan dialog. Returning drops `open` and `tx`,
                // and `confirm` returns `false`.
                let Ok(parent) = main.gtk_window() else {
                    return;
                };
                let current = open.watch();
                if !current() {
                    return;
                }
                linux::ask(
                    &parent,
                    &text,
                    &title,
                    &yes,
                    &no,
                    current,
                    move |said_yes| {
                        let answer = answer(said_yes, open.watch()());
                        let mut open = open;
                        open.denied = answer == "denied";
                        drop(open);
                        let _ = tx.try_send(answer);
                    },
                );
            })
            .map_err(|e| e.to_string())?;
    }
    // Without an implementation that guarantees this (macOS and mobile), decline without asking.
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (&window, text, title, yes, no, open);
        let _ = tx.try_send("not asked");
    }
    // No answer (the window was already gone): same as closed.
    let answer = rx.recv().await.unwrap_or("closed");
    note(answer);
    Ok(answer == "allowed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Debug)]
    enum Op {
        Take(usize, u32),
        Retire(usize, Option<u32>),
        Release(bool),
        Advance(u64),
    }

    fn op_strategy() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0usize..3, 0u32..8).prop_map(|(w, id)| Op::Take(w, id)),
            (0usize..3, prop::option::of(0u32..8)).prop_map(|(w, id)| Op::Retire(w, id)),
            any::<bool>().prop_map(Op::Release),
            (0u64..2500).prop_map(Op::Advance),
        ]
    }

    proptest! {
        /// A `dismiss` that arrives before its `confirm` keeps the dialog from opening, whatever
        /// other dismisses of that window arrive around it (they can arrive out of order).
        #[test]
        fn dismissed_before_opening_never_opens(
            id in proptest::num::u32::ANY,
            others in proptest::collection::vec(proptest::num::u32::ANY, 0..8),
            at in 0..8usize,
        ) {
            proptest::prop_assume!(!others.contains(&id));
            let mut slots = Slots::new();
            let now = Instant::now();
            let mut order = others.clone();
            order.insert(at.min(others.len()), id);
            for id in order {
                slots.retire("main", Some(id));
            }
            proptest::prop_assert!(slots.take_at("main", id, now).is_none());
        }

        /// Across multiple windows: at most one dialog is open in the whole app, retiring an open
        /// dialog makes `is_current` false, releasing a declined or retired dialog blocks every
        /// window for `COOLDOWN`, taking when free and non-early succeeds, and an expired cooldown
        /// never swallows an early `retire`.
        #[test]
        fn slots_enforce_single_dialog_and_global_cooldown_across_windows(
            ops in proptest::collection::vec(op_strategy(), 1..60),
        ) {
            const WINS: [&str; 3] = ["main", "overlay", "third"];
            let mut slots = Slots::new();
            let mut now = Instant::now();
            // Independent reference model: (window, id, seq, retired) + early queue + cooldown.
            let mut open: Option<(&str, u32, u64, bool)> = None;
            let mut early: Vec<u32> = Vec::new();
            let mut cooling_until: Option<Instant> = None;

            for op in ops {
                match op {
                    Op::Take(w, id) => {
                        let win = WINS[w];
                        let got = slots.take_at(win, id, now);
                        let busy = open.is_some() || cooling_until.is_some_and(|u| now < u);
                        if busy {
                            proptest::prop_assert!(
                                got.is_none(),
                                "opened while busy or cooling: win={win} open={open:?}"
                            );
                        } else if let Some(at) = early.iter().position(|e| *e == id) {
                            early.remove(at);
                            proptest::prop_assert!(
                                got.is_none(),
                                "opened an early-dismissed id={id}"
                            );
                        } else {
                            let seq = got.expect("expected take_at to open when free and not early");
                            open = Some((win, id, seq, false));
                        }
                    }
                    Op::Retire(w, id) => {
                        let win = WINS[w];
                        slots.retire(win, id);
                        match &mut open {
                            Some((ow, oid, seq, retired))
                                if *ow == win && id.is_none_or(|x| x == *oid) =>
                            {
                                *retired = true;
                                proptest::prop_assert!(
                                    !slots.is_current(ow, *seq),
                                    "retire failed to clear is_current for open dialog"
                                );
                            }
                            _ => {
                                if let Some(id) = id {
                                    if early.len() == MAX_EARLY {
                                        early.remove(0);
                                    }
                                    early.push(id);
                                }
                            }
                        }
                    }
                    Op::Release(denied) => {
                        if let Some((ow, _, seq, retired)) = open.take() {
                            slots.release_at(ow, seq, denied, now);
                            if retired || denied {
                                cooling_until = Some(now + COOLDOWN);
                            }
                        }
                    }
                    Op::Advance(ms) => {
                        now += Duration::from_millis(ms);
                    }
                }
                if let Some((ow, _, seq, retired)) = open {
                    proptest::prop_assert_eq!(slots.is_current(ow, seq), !retired);
                }
                let open_count = slots
                    .windows
                    .values()
                    .filter(|s| matches!(s, Slot::Open { .. }))
                    .count();
                proptest::prop_assert!(open_count <= 1, "more than one dialog open: {open_count}");
            }

            // After an expired cooldown, an early retire still prevents that id from opening.
            let after = now + COOLDOWN + Duration::from_millis(1);
            if let Some((ow, _, seq, _)) = open {
                slots.release_at(ow, seq, true, now);
            }
            slots.retire("main", Some(999));
            proptest::prop_assert!(slots.take_at("main", 999, after).is_none());
        }

        /// `showable` rejects control characters (except `\n` when allowed), bidi marks and
        /// strings above `max`; `visible` rejects whitespace and invisible/ignorable characters.
        #[test]
        fn showable_and_visible_reject_control_bidi_and_invisible(
            prefix in "[a-zA-Z0-9 ]{0,15}",
            suffix in "[a-zA-Z0-9 ]{0,15}",
            bad in prop_oneof![
                Just('\0'),
                Just('\t'),
                Just('\r'),
                Just('\u{001b}'),
                Just('\u{061c}'),
                Just('\u{200e}'),
                Just('\u{200f}'),
                proptest::char::range('\u{2028}', '\u{202e}'),
                proptest::char::range('\u{2066}', '\u{2069}'),
            ],
            invis in proptest::collection::vec(
                prop_oneof![
                    Just(' '),
                    Just('\u{00ad}'),
                    Just('\u{200b}'),
                    Just('\u{2060}'),
                    Just('\u{feff}'),
                ],
                0..10,
            ),
        ) {
            let poisoned = format!("{prefix}{bad}{suffix}");
            proptest::prop_assert!(!showable(&poisoned, 600, true));
            proptest::prop_assert!(!showable(&poisoned, 40, false));
            let with_nl = format!("{prefix}\n{suffix}");
            proptest::prop_assert!(!showable(&with_nl, 40, false));
            proptest::prop_assert!(showable(&with_nl, 600, true));
            let invisible: String = invis.into_iter().collect();
            proptest::prop_assert!(!visible(&invisible), "invisible accepted: {invisible:?}");
            let over = "a".repeat(41);
            proptest::prop_assert!(!showable(&over, 40, false));
        }
    }

    /// Reproduces the reload-with-confirm-in-flight race across all three interleavings:
    /// (1) reload completes before `take_for`;
    /// (2) reload runs right between `take_for`'s first `live()` check and `Open::take` (the
    ///     exact TOCTOU window closed by the second `live()` check);
    /// (3) reload runs after `Open::take`, before the native dialog is shown (`current()`).
    #[test]
    fn reload_with_confirm_in_flight_never_opens_dialog() {
        use std::cell::Cell;
        use tauri_plugin_ui_sdk_core::{Calls, Page};
        #[derive(Clone)]
        struct Sink;
        impl Page for Sink {
            fn send(&self, _: serde_json::Value) -> Result<(), String> {
                Ok(())
            }
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let start_call = |calls: &std::sync::Arc<Calls<Sink>>| {
            calls.connect(Sink);
            let (id_tx, id_rx) = std::sync::mpsc::channel();
            let c = calls.clone();
            let handle = rt.spawn(async move {
                c.call_noted("act", serde_json::json!({}), |id| {
                    let _ = id_tx.send(id);
                })
                .await
            });
            let call_id = rt.block_on(async {
                tokio::task::yield_now().await;
                id_rx.recv().unwrap()
            });
            assert!(calls.is_pending(call_id));
            (call_id, handle)
        };

        let calls = std::sync::Arc::new(Calls::default());

        // Interleaving 1: reload (`disconnect` then `page_gone`) finishes BEFORE `take_for`.
        let (call_id, handle) = start_call(&calls);
        calls.disconnect();
        page_gone("reload-win-1");
        assert!(matches!(
            take_for("reload-win-1", 41, || calls.is_pending(call_id)),
            Take::Closed
        ));
        let _ = rt.block_on(handle);

        // Interleaving 2 (TOCTOU): first `live()` sees `true`, then reload (`disconnect` +
        // `page_gone`) completes BEFORE `Open::take` reserves the slot; the second `live()` in
        // `take_for` must catch it, drop the reservation and return `Take::Closed`.
        let (call_id, handle) = start_call(&calls);
        let reloaded = Cell::new(false);
        let got = take_for("reload-win-2", 42, || {
            let was = calls.is_pending(call_id);
            if !reloaded.replace(true) {
                calls.disconnect();
                page_gone("reload-win-2");
            }
            was
        });
        assert!(
            matches!(got, Take::Closed),
            "second live() must reject TOCTOU reload"
        );
        assert!(
            !slots().windows.contains_key("reload-win-2"),
            "slot must be released cleanly on TOCTOU abort"
        );
        let _ = rt.block_on(handle);

        // Interleaving 3: `take_for` takes the slot, THEN reload runs before the dialog opens:
        // `current()` is false, so no dialog opens.
        let (call_id, handle) = start_call(&calls);
        let Take::Open(open) = take_for("reload-win-3", 43, || calls.is_pending(call_id)) else {
            panic!("expected Take::Open while call is still pending");
        };
        let current = open.watch();
        calls.disconnect();
        page_gone("reload-win-3");
        assert!(!current(), "dialog must be retired after page_gone");
        drop(open);
        slots().windows.remove("reload-win-3");
        let _ = rt.block_on(handle);
    }
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, S_OK, WPARAM},
        UI::{
            Controls::{
                TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOGCONFIG_1,
                TD_WARNING_ICON, TDF_ALLOW_DIALOG_CANCELLATION, TDF_CALLBACK_TIMER,
                TDM_CLICK_BUTTON, TDM_ENABLE_BUTTON, TDN_CREATED, TDN_TIMER, TaskDialogIndirect,
            },
            WindowsAndMessaging::{IDNO, IDYES, SendMessageW},
        },
    };

    use super::YES_DELAY_MS;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// `&` would mark a keyboard shortcut (the letter alone presses the button): write `&&`.
    fn label(s: &str) -> Vec<u16> {
        wide(&s.replace('&', "&&"))
    }

    /// What arrives in `lpCallbackData`: whether the dialog is still the current one.
    type Current = dyn Fn() -> bool;

    unsafe extern "system" fn callback(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        _: LPARAM,
        data: isize,
    ) -> i32 {
        let msg = msg as i32;
        // SAFETY: `data` points to the `&Current` in `ask`, which lives until the dialog returns.
        let current = unsafe { &**(data as *const &Current) };
        if msg == TDN_TIMER && !current() {
            // Retired (`dismiss`): close as `no`.
            // SAFETY: `hwnd` is the TaskDialog that calls this callback.
            unsafe { SendMessageW(hwnd, TDM_CLICK_BUTTON as u32, IDNO as usize, 0) };
            return S_OK;
        }
        // TDN_TIMER arrives about 5 times per second with the ms since the dialog was created.
        let enable = match msg {
            TDN_CREATED => Some(0),
            TDN_TIMER if wparam >= YES_DELAY_MS as usize => Some(1),
            _ => None,
        };
        if let Some(on) = enable {
            // SAFETY: `hwnd` is the TaskDialog that calls this callback.
            unsafe { SendMessageW(hwnd, TDM_ENABLE_BUTTON as u32, IDYES as usize, on) };
        }
        S_OK
    }

    pub(super) fn ask(
        parent: isize,
        text: &str,
        title: &str,
        yes: &str,
        no: &str,
        current: &Current,
    ) -> bool {
        let (text, title, yes, no) = (wide(text), wide(title), label(yes), label(no));
        let buttons = [
            TASKDIALOG_BUTTON {
                nButtonID: IDYES,
                pszButtonText: yes.as_ptr(),
            },
            TASKDIALOG_BUTTON {
                nButtonID: IDNO,
                pszButtonText: no.as_ptr(),
            },
        ];
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: parent as HWND,
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER,
            pszWindowTitle: title.as_ptr(),
            pszContent: text.as_ptr(),
            Anonymous1: TASKDIALOGCONFIG_0 {
                pszMainIcon: TD_WARNING_ICON,
            },
            Anonymous2: TASKDIALOGCONFIG_1 {
                pszFooterIcon: std::ptr::null(),
            },
            dwCommonButtons: 0,
            pButtons: buttons.as_ptr(),
            cButtons: buttons.len() as u32,
            nDefaultButton: IDNO,
            pfCallback: Some(callback),
            lpCallbackData: &raw const current as isize,
            // SAFETY: the rest (null pointers and zeros) means "unused" in TASKDIALOGCONFIG.
            ..unsafe { std::mem::zeroed() }
        };
        let mut button = 0;
        // SAFETY: `config` and the strings it points to live until the call returns.
        let hr = unsafe {
            TaskDialogIndirect(
                &config,
                &mut button,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        // Esc, closing the window or an error: no.
        hr == S_OK && button == IDYES
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{cell::Cell, time::Duration};

    use gtk::{
        ApplicationWindow, Button, ButtonsType, DialogFlags, MessageDialog, MessageType,
        ResponseType, glib, prelude::*,
    };

    use super::YES_DELAY_MS;

    /// On the main thread. `done` gets the answer exactly once. As soon as `current` returns
    /// `false` (`dismiss`), the dialog closes as `no`.
    pub(super) fn ask(
        parent: &ApplicationWindow,
        text: &str,
        title: &str,
        yes: &str,
        no: &str,
        current: impl Fn() -> bool + 'static,
        done: impl FnOnce(bool) + 'static,
    ) {
        let dialog = MessageDialog::new(
            Some(parent),
            DialogFlags::MODAL | DialogFlags::DESTROY_WITH_PARENT,
            MessageType::Warning,
            ButtonsType::None,
            text,
        );
        dialog.set_title(title);
        // `with_label`, not `add_button`: without `_` there is no Alt shortcut.
        let (no, yes) = (Button::with_label(no), Button::with_label(yes));
        dialog.add_action_widget(&no, ResponseType::No);
        dialog.add_action_widget(&yes, ResponseType::Yes);
        no.set_can_default(true);
        dialog.set_default_response(ResponseType::No);
        yes.set_sensitive(false);
        // The second counts from when the X server shows the dialog (`map-event`), not from when
        // it is created nor from `map`, which arrives inside `show_all`: if the main thread stalls
        // in between, `yes` does not appear already enabled. Only once.
        let started = Cell::new(false);
        dialog.connect_map_event(move |_, _| {
            if !started.replace(true) {
                let yes = yes.clone();
                glib::timeout_add_local_once(
                    Duration::from_millis(YES_DELAY_MS.into()),
                    move || yes.set_sensitive(true),
                );
            }
            glib::Propagation::Proceed
        });
        let done = Cell::new(Some(done));
        // Esc and closing the window arrive as DeleteEvent: no.
        dialog.connect_response(move |dialog, response| {
            if let Some(done) = done.take() {
                done(response == ResponseType::Yes);
            }
            // SAFETY: nothing else uses the dialog; GTK destroys it when the signal ends.
            unsafe { dialog.destroy() };
        });
        let weak = dialog.downgrade();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            // Already closed (the user answered): nothing to watch.
            let Some(dialog) = weak.upgrade().filter(|d| d.is_visible()) else {
                return glib::ControlFlow::Break;
            };
            if current() {
                return glib::ControlFlow::Continue;
            }
            dialog.response(ResponseType::No);
            glib::ControlFlow::Break
        });
        dialog.show_all();
        no.grab_focus();
    }
}
