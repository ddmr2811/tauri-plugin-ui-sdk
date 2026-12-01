//! Calls from the `ui-sdk` plugin to the connected page: correlation by id, connection
//! (generation) and timeouts. It does not depend on Tauri so it can be tested on any machine.
//!
//! Messages to the page: `{id, tool, input}` to call and `{id, cancel: true}` to cancel an
//! abandoned call. Results are returned as they are, without interpreting them.
//!
//! [`transport`] and [`discovery`]: the local channel through which `ui-sdk-mcp` reaches the app.

pub mod discovery;
pub mod record;
pub mod transport;

use std::{
    collections::HashMap,
    fmt,
    sync::{Mutex, MutexGuard, PoisonError, mpsc},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::sync::oneshot;

/// Locks `m` even if a thread panicked while holding it: what it guards stays valid.
#[doc(hidden)]
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Timeout of each tool: `act` waits longer because UI SDK's `allow` can take up to 5 min for
/// the user to answer.
pub fn limit(tool: &str) -> Duration {
    Duration::from_secs(if tool == "act" { 6 * 60 } else { 30 })
}

/// Connected page: where messages are sent to it.
pub trait Page: Clone + Send + 'static {
    /// Called from a thread of its own in [`Calls`], without its lock: it may block (with
    /// `tracing`, Tauri's `Channel::send` waits for the main thread).
    fn send(&self, message: Value) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    NotConnected,
    Reloaded,
    Timeout(Duration),
    Page(String),
    Busy,
    /// With several allowed WebViews, `window` is missing (`asked: None`) or not one in the list.
    Window {
        asked: Option<Value>,
        open: Vec<String>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => {
                f.write_str("ui-sdk: no page is connected (the webview is missing connect(agent))")
            }
            Self::Reloaded => f.write_str("ui-sdk: the page reloaded; the call was cancelled"),
            Self::Timeout(d) => {
                write!(f, "ui-sdk: the page did not answer in {} s", d.as_secs())
            }
            Self::Page(e) => write!(f, "ui-sdk: error in the page: {e}"),
            Self::Busy => write!(
                f,
                "ui-sdk: there are already {MAX_PENDING} calls in progress to the page"
            ),
            Self::Window { asked, open } => {
                match asked {
                    None => f.write_str("ui-sdk: `window` is missing")?,
                    Some(w) => write!(f, "ui-sdk: {w} is not a window you can use")?,
                }
                write!(f, "; the open ones: {}", open.join(", "))
            }
        }
    }
}

impl std::error::Error for Error {}

/// Calls in progress to the page, counting those of all TCP connections.
const MAX_PENDING: usize = 16;

pub struct Calls<P> {
    state: Mutex<State<P>>,
    /// Messages to the page, in the order they are queued under the lock. A separate thread
    /// sends them, outside the lock: so whoever takes it on the main thread (commands, reload)
    /// never waits for a send that in turn waits for the main thread.
    outbox: mpsc::Sender<(P, Value)>,
}

struct State<P> {
    page: Option<P>,
    /// Unique across connections: an old reply never matches a new call.
    next_id: u64,
    /// Only calls of the current connection: switching connections empties it.
    pending: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
}

impl<P: Page> Default for Calls<P> {
    fn default() -> Self {
        let (outbox, rx) = mpsc::channel::<(P, Value)>();
        // Ends when `Calls` is dropped.
        std::thread::spawn(move || {
            for (page, message) in rx {
                if let Err(e) = page.send(message) {
                    eprintln!("ui-sdk: could not send to the page: {e}");
                }
            }
        });
        Self {
            state: Mutex::new(State {
                page: None,
                next_id: 0,
                pending: HashMap::new(),
            }),
            outbox,
        }
    }
}

impl<P: Page> Calls<P> {
    fn state(&self) -> MutexGuard<'_, State<P>> {
        lock(&self.state)
    }

    /// Switches connection. Each pending call of the previous one gets `cancel` on the old
    /// channel (so that, e.g., an `act` waiting for the user does not go on) and fails with
    /// [`Error::Reloaded`]; its late replies no longer find a pending id.
    fn replace(&self, page: Option<P>) {
        let mut state = self.state();
        if let Some(old) = std::mem::replace(&mut state.page, page) {
            for id in state.pending.keys() {
                self.post(&old, json!({ "id": id, "cancel": true }));
            }
        }
        state.pending.clear();
    }

    /// Queues a message. Under the lock, so the order is that of the calls and `replace`.
    fn post(&self, page: &P, message: Value) {
        let _ = self.outbox.send((page.clone(), message));
    }

    /// Connects a page (hello) in place of the previous one.
    pub fn connect(&self, page: P) {
        self.replace(Some(page));
    }

    /// The page has gone away (reload or navigation).
    pub fn disconnect(&self) {
        self.replace(None);
    }

    pub fn page(&self) -> Option<P> {
        self.state().page.clone()
    }

    /// Delivers a reply from the page. Returns `false` and does nothing if its id is not
    /// pending: unknown, repeated, timed out or from a previous connection.
    pub fn respond(&self, id: u64, reply: Result<Value, String>) -> bool {
        match self.state().pending.remove(&id) {
            Some(tx) => tx.send(reply).is_ok(),
            None => false,
        }
    }

    /// Whether call `id` is still waiting for a reply on the current connection.
    pub fn is_pending(&self, id: u64) -> bool {
        self.state().pending.contains_key(&id)
    }

    /// Calls a tool of the page and waits for its reply with the timeout of [`limit`].
    pub async fn call(&self, tool: &str, input: Value) -> Result<Value, Error> {
        self.call_noted(tool, input, |_| {}).await
    }

    /// Like [`Calls::call`], and before sending it passes to `note` the id the call carries.
    pub async fn call_noted(
        &self,
        tool: &str,
        input: Value,
        note: impl FnOnce(u64),
    ) -> Result<Value, Error> {
        let (page, id, rx) = {
            let mut state = self.state();
            let page = state.page.clone().ok_or(Error::NotConnected)?;
            if state.pending.len() >= MAX_PENDING {
                return Err(Error::Busy);
            }
            let id = state.next_id;
            state.next_id += 1;
            note(id);
            // Under the lock of `replace`: its `cancel` on this channel always comes after.
            self.post(&page, json!({ "id": id, "tool": tool, "input": input }));
            let (tx, rx) = oneshot::channel();
            state.pending.insert(id, tx);
            (page, id, rx)
        };
        let _abandon = Abandon {
            calls: self,
            page: &page,
            id,
        };
        let limit = limit(tool);
        match tokio::time::timeout(limit, rx).await {
            Ok(Ok(reply)) => reply.map_err(Error::Page),
            Ok(Err(_)) => Err(Error::Reloaded),
            Err(_) => Err(Error::Timeout(limit)),
        }
    }
}

/// On leaving `call` (reply, timeout or dropped future) frees the entry and, if it was still
/// pending, asks the page to cancel the call.
struct Abandon<'a, P: Page> {
    calls: &'a Calls<P>,
    page: &'a P,
    id: u64,
}

impl<P: Page> Drop for Abandon<'_, P> {
    fn drop(&mut self) {
        let mut state = self.calls.state();
        if state.pending.remove(&self.id).is_some() {
            self.calls
                .post(self.page, json!({ "id": self.id, "cancel": true }));
        }
        drop(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Sent(Arc<Mutex<Vec<Value>>>);

    impl Page for Sent {
        fn send(&self, message: Value) -> Result<(), String> {
            self.0.lock().unwrap().push(message);
            Ok(())
        }
    }

    impl Sent {
        /// Waits for message `n` (sent by the `Calls` thread) and returns it.
        async fn nth(&self, n: usize) -> Value {
            loop {
                if let Some(m) = self.0.lock().unwrap().get(n) {
                    return m.clone();
                }
                tokio::task::yield_now().await;
            }
        }

        async fn next_id(&self, n: usize) -> u64 {
            self.nth(n).await["id"].as_u64().unwrap()
        }
    }

    #[tokio::test]
    async fn only_the_first_reply_with_a_pending_id_resolves() {
        let page = Sent::default();
        let calls = Calls::default();
        calls.connect(page.clone());
        let (result, ()) = tokio::join!(calls.call("query", json!({"text": "x"})), async {
            let id = page.next_id(0).await;
            assert!(!calls.respond(id + 1, Ok(json!("other"))));
            assert!(calls.respond(id, Ok(json!("good"))));
            assert!(!calls.respond(id, Ok(json!("repeated"))));
        });
        assert_eq!(result, Ok(json!("good")));
    }

    #[tokio::test]
    async fn reload_fails_pending_calls_and_ignores_their_late_replies() {
        let page = Sent::default();
        let calls = Calls::default();
        calls.connect(page.clone());
        let (result, id) = tokio::join!(calls.call("snapshot", Value::Null), async {
            let id = page.next_id(0).await;
            calls.disconnect();
            id
        });
        assert_eq!(result, Err(Error::Reloaded));
        assert!(!calls.respond(id, Ok(json!("late"))));

        // After reconnecting, the late reply of the old connection does not resolve the new call.
        calls.connect(page.clone());
        let (result, ()) = tokio::join!(calls.call("snapshot", Value::Null), async {
            let new = page.next_id(2).await; // 0: the old call; 1: its `cancel`
            assert!(!calls.respond(id, Ok(json!("old"))));
            assert!(calls.respond(new, Ok(json!("new"))));
        });
        assert_eq!(result, Ok(json!("new")));
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_frees_the_entry_and_cancels_in_the_page() {
        // snapshot and query: 30 s; act: more than the 5 min `allow` waits.
        for (tool, secs) in [("snapshot", 30), ("query", 30), ("act", 360)] {
            let page = Sent::default();
            let calls = Calls::default();
            calls.connect(page.clone());
            let start = tokio::time::Instant::now();
            let result = calls.call(tool, json!({})).await;
            assert_eq!(
                result,
                Err(Error::Timeout(Duration::from_secs(secs))),
                "{tool}"
            );
            assert_eq!(start.elapsed(), Duration::from_secs(secs), "{tool}");
            let id = page.next_id(0).await;
            assert_eq!(page.nth(1).await, json!({"id": id, "cancel": true}));
            assert!(!calls.respond(id, Ok(json!("late"))));
        }
    }

    #[tokio::test]
    async fn replacing_the_connection_cancels_pending_calls_on_the_old_channel() {
        let (old, new) = (Sent::default(), Sent::default());
        let calls = Calls::default();
        calls.connect(old.clone());
        let (result, id) = tokio::join!(calls.call("act", json!({})), async {
            let id = old.next_id(0).await;
            calls.connect(new.clone());
            id
        });
        assert_eq!(result, Err(Error::Reloaded));
        assert_eq!(old.nth(1).await, json!({"id": id, "cancel": true}));
        assert!(new.0.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancel_on_the_old_channel_never_overtakes_its_call() {
        use std::{
            future::Future,
            task::{Context, Waker},
        };
        let calls = Arc::new(Calls::default());
        let pages = Arc::new(Mutex::new(Vec::<Sent>::new()));
        let replacer = std::thread::spawn({
            let (calls, pages) = (calls.clone(), pages.clone());
            move || {
                for _ in 0..20_000 {
                    let page = Sent::default();
                    pages.lock().unwrap().push(page.clone());
                    calls.connect(page);
                }
            }
        });
        // Each call goes out (or not) and is dropped at once, while another thread switches
        // connection.
        while !replacer.is_finished() {
            let mut call = std::pin::pin!(calls.call("act", Value::Null));
            let _ = call.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        }
        for page in pages.lock().unwrap().iter() {
            let sent = page.0.lock().unwrap();
            for (n, m) in sent.iter().enumerate().filter(|(_, m)| m["cancel"] == true) {
                assert!(
                    sent[..n]
                        .iter()
                        .any(|c| c["id"] == m["id"] && c["tool"] == "act"),
                    "cancel before its call: {sent:?}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_17th_call_in_progress_fails_at_once() {
        let page = Sent::default();
        let calls = Arc::new(Calls::default());
        calls.connect(page.clone());
        for _ in 0..16 {
            let calls = calls.clone();
            tokio::spawn(async move { calls.call("act", Value::Null).await });
        }
        page.next_id(15).await;
        assert_eq!(calls.call("query", Value::Null).await, Err(Error::Busy));
    }

    /// Like Tauri's `Channel::send` with `tracing`: the send waits for the main thread to
    /// process the message, and the main thread takes the `Calls` lock (`hello` and `respond`
    /// commands, reload). With the send under the lock, the two waited for each other forever.
    #[test]
    fn a_send_that_waits_for_the_main_thread_does_not_block_it() {
        use std::sync::{Condvar, mpsc as std_mpsc};

        #[derive(Clone)]
        struct Main(Arc<(Mutex<(bool, bool)>, Condvar)>);
        impl Page for Main {
            fn send(&self, _: Value) -> Result<(), String> {
                let (lock, cv) = &*self.0;
                let mut s = lock.lock().unwrap();
                s.0 = true; // inside the send
                cv.notify_all();
                while !s.1 {
                    s = cv.wait(s).unwrap(); // waits for the "main thread"
                }
                Ok(())
            }
        }

        let main = Main(Arc::default());
        let calls = Arc::new(Calls::default());
        calls.connect(main.clone());
        std::thread::spawn({
            let calls = calls.clone();
            move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                let _ = rt.block_on(calls.call("snapshot", Value::Null));
            }
        });
        {
            let (lock, cv) = &*main.0;
            let mut s = lock.lock().unwrap();
            while !s.0 {
                s = cv.wait(s).unwrap();
            }
        }
        // The "main thread" reloads the page while the send waits for it.
        let (done, rx) = std_mpsc::channel();
        std::thread::spawn({
            let calls = calls.clone();
            move || {
                calls.disconnect();
                let _ = done.send(());
            }
        });
        let unblocked = rx.recv_timeout(Duration::from_secs(5)).is_ok();
        let (lock, cv) = &*main.0;
        lock.lock().unwrap().1 = true;
        cv.notify_all();
        assert!(
            unblocked,
            "disconnect got stuck waiting for the send: deadlock"
        );
    }
}
