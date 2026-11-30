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
    /// `dismiss` of a call whose dialog has not opened yet: it will not open.
    Early(u32),
    /// A retired or declined dialog closed: nothing is asked until then.
    Cooling(Instant),
}

static SLOTS: Mutex<BTreeMap<String, Slot>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

fn slots() -> MutexGuard<'static, BTreeMap<String, Slot>> {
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
        let mut slots = slots();
        // One at a time in the whole app: otherwise the agent would cancel the one in one window
        // and open another in the window next to it, where the user was about to click.
        let now = Instant::now();
        if slots.values().any(|slot| match slot {
            Slot::Open { .. } => true,
            Slot::Cooling(until) => now < *until,
            Slot::Early(_) => false,
        }) {
            return None;
        }
        if let Some(Slot::Early(early)) = slots.get(window)
            && *early == id
        {
            slots.remove(window);
            return None;
        }
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        slots.insert(
            window.into(),
            Slot::Open {
                id,
                seq,
                retired: false,
            },
        );
        Some(Open {
            window: window.into(),
            seq,
            denied: false,
        })
    }

    /// Whether this dialog still stands (has not been retired).
    fn watch(&self) -> impl Fn() -> bool + Send + 'static {
        let (window, seq) = (self.window.clone(), self.seq);
        move || {
            matches!(slots().get(&window),
                Some(Slot::Open { seq: s, retired: false, .. }) if *s == seq)
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let mut slots = slots();
        if let Some(Slot::Open { seq, retired, .. }) = slots.get(&self.window)
            && *seq == self.seq
        {
            if *retired || self.denied {
                slots.insert(
                    self.window.clone(),
                    Slot::Cooling(Instant::now() + COOLDOWN),
                );
            } else {
                slots.remove(&self.window);
            }
        }
    }
}

/// Retires the window's dialog: the one for call `id` or, with `None`, any.
fn retire(window: &str, id: Option<u32>) {
    let mut slots = slots();
    match slots.get_mut(window) {
        Some(Slot::Open {
            id: open, retired, ..
        }) => {
            if id.is_none_or(|id| id == *open) {
                *retired = true;
            }
        }
        // Not cleared during the cooldown: the next one would wait less.
        Some(Slot::Cooling(until)) if Instant::now() < *until => {}
        _ => {
            if let Some(id) = id {
                slots.insert(window.into(), Slot::Early(id));
            }
        }
    }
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
    webview.ui_sdk().check(&webview, "confirm")?;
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
    // With a dialog open in the app, or a retired one just closed, no other one opens.
    let Some(open) = Open::take(window.label(), id) else {
        note("not asked");
        return Ok(false);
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
