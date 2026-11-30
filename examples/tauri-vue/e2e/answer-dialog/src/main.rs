//! Acts as the user in the live tests under Xvfb: waits for the native dialog
//! "An agent asks for your permission" and answers with the keyboard via XTEST, like a user:
//! - `yes`: waits `after` seconds (at least 1.5, the time the accept button takes to become
//!   enabled), Tab to it and space. This is the explicit gesture the confirmation asks for.
//! - `no`: waits `after` seconds and presses Esc.
//! - `enter`, `space`, `tab` and `late`: a stray key meant for another window, one per
//!   dialog. Right after seeing it, Enter, space, or Tab and space; `late`, Enter at 1.5 s. The
//!   key must close the dialog (what counts is that the `act` is rejected); if it does not close
//!   it, it closes it with Esc to clean up and exits with an error.
//!
//! Exits with 0 if the dialog was open when pressing and closed with that key. Usage:
//! `answer-dialog yes|no|enter|space|tab|late [after_s]` with `DISPLAY` pointing to the app's
//! Xvfb. `answer-dialog none` does not answer: exits with 0 if no dialog is open right now.
//! `answer-dialog gone` does not either: waits for the dialog and exits with 0 if it closes on
//! its own within 10 s.

use std::{
    thread::sleep,
    time::{Duration, Instant},
};

use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            AtomEnum, ConnectionExt as _, InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MapState,
            Window,
        },
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

const TITLE: &str = "An agent asks for your permission";
type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn dialog(c: &RustConnection, root: Window) -> Res<Option<Window>> {
    let utf8 = c.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
    let net_name = c.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
    for w in c.query_tree(root)?.reply()?.children {
        // A window can disappear between `query_tree` and the query (BadWindow): skip it.
        match c.get_window_attributes(w)?.reply() {
            Ok(a) if a.map_state == MapState::VIEWABLE => {}
            _ => continue,
        }
        for (prop, ty) in [
            (net_name, utf8),
            (AtomEnum::WM_NAME.into(), AtomEnum::ANY.into()),
        ] {
            let Ok(name) = c.get_property(false, w, prop, ty, 0, 256)?.reply() else {
                continue;
            };
            if name.value == TITLE.as_bytes() {
                return Ok(Some(w));
            }
        }
    }
    Ok(None)
}

/// Waits up to 60 s for the dialog to appear.
fn wait_dialog(c: &RustConnection, root: Window) -> Res<Window> {
    let start = Instant::now();
    loop {
        if let Some(w) = dialog(c, root)? {
            println!("dialog seen after {} ms", start.elapsed().as_millis());
            return Ok(w);
        }
        if start.elapsed() > Duration::from_secs(60) {
            return Err("the dialog did not appear within 60 s".into());
        }
        sleep(Duration::from_millis(100));
    }
}

fn keycode(c: &RustConnection, keysym: u32) -> Res<u8> {
    let setup = c.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = c.get_keyboard_mapping(min, max - min + 1)?.reply()?;
    let per = map.keysyms_per_keycode as usize;
    let i = map
        .keysyms
        .iter()
        .position(|&k| k == keysym)
        .ok_or(format!("no key for keysym {keysym:#x}"))?;
    Ok(min + (i / per) as u8)
}

/// Focuses `w` and presses and releases the keys one after another.
fn tap(c: &RustConnection, root: Window, w: Window, keysyms: &[u32]) -> Res<()> {
    let codes = keysyms
        .iter()
        .map(|&k| keycode(c, k))
        .collect::<Res<Vec<_>>>()?;
    c.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME)?;
    c.sync()?;
    sleep(Duration::from_millis(100));
    for code in codes {
        for ty in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
            c.xtest_fake_input(ty, code, x11rb::CURRENT_TIME, root, 0, 0, 0)?;
            c.sync()?;
            sleep(Duration::from_millis(30));
        }
    }
    Ok(())
}

const TAB: u32 = 0xff09;
const SPACE: u32 = 0x20;
const RETURN: u32 = 0xff0d;
const ESCAPE: u32 = 0xff1b;

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().collect();
    let (c, screen) = x11rb::connect(None)?;
    let root = c.setup().roots[screen].root;
    let answer = args.get(1).map(String::as_str).unwrap_or_default();
    if answer == "none" {
        return match dialog(&c, root)? {
            None => Ok(println!("no dialog open")),
            Some(w) => Err(format!("a dialog is open (window {w:#x})").into()),
        };
    }
    let after = Duration::from_secs(args.get(2).map_or(Ok(0), |s| s.parse())?);
    let ms = Duration::from_millis;
    if answer == "gone" {
        let w = wait_dialog(&c, root)?;
        let seen = Instant::now();
        // This window, not another one with the same title.
        let viewable = || {
            c.get_window_attributes(w)
                .ok()
                .and_then(|r| r.reply().ok())
                .is_some_and(|a| a.map_state == MapState::VIEWABLE)
        };
        while viewable() {
            if seen.elapsed() > Duration::from_secs(10) {
                return Err("the dialog is still open after 10 s without anyone touching it".into());
            }
            sleep(ms(50));
        }
        return Ok(println!(
            "dialog closed on its own {} ms after seeing it",
            seen.elapsed().as_millis()
        ));
    }
    // When (since the dialog is seen) and which keys.
    let (at, keys): (Duration, &[u32]) = match answer {
        "yes" => (after.max(ms(1500)), &[TAB, SPACE]),
        "no" => (after, &[ESCAPE]),
        "enter" => (ms(0), &[RETURN]),
        "space" => (ms(0), &[SPACE]),
        "tab" => (ms(0), &[TAB, SPACE]),
        "late" => (ms(1500), &[RETURN]),
        _ => {
            return Err(
                "usage: answer-dialog yes|no|enter|space|tab|late [after_s] | none | gone".into(),
            );
        }
    };

    let start = Instant::now();
    let w = wait_dialog(&c, root)?;
    let seen = Instant::now();
    let open = || -> Res<bool> { Ok(dialog(&c, root)? == Some(w)) };

    sleep(at.saturating_sub(seen.elapsed()));
    if !open()? {
        return Err("the dialog was already gone when about to press".into());
    }
    tap(&c, root, w, keys)?;
    let pressed = Instant::now();
    while open()? {
        if pressed.elapsed() > Duration::from_secs(5) {
            if !["yes", "no"].contains(&answer) {
                tap(&c, root, w, &[ESCAPE])?;
            }
            return Err("pressed the keys but the dialog is still open".into());
        }
        sleep(ms(50));
    }
    println!(
        "answered \"{answer}\" after {} ms (keys {} ms after seeing it)",
        start.elapsed().as_millis(),
        (pressed - seen).as_millis()
    );
    Ok(())
}
