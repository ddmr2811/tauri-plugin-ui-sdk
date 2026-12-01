//! Local transport of the plugin: TCP on `127.0.0.1`, NDJSON and a token per launch.
//! The token never travels: each side proves it knows it with HMAC-SHA256 (protocol 2).
//!
//! 1. The app sends `{"nonce": ns}` on connect. It is all that an unauthenticated peer receives.
//! 2. The client answers within 2 s `{"hello":{"nonce": nc, "proof": HMAC(token, "ui-sdk/1 client" ‖ ns ‖ nc)}}`.
//!    Otherwise, it is closed.
//! 3. The app answers `{"proof": HMAC(token, "ui-sdk/1 server" ‖ ns ‖ nc), "tools": [...] | null, "app": "..."}`
//!    and the client checks that proof before using anything ([`hello`]).
//! 4. Then: `{"id","tool","input"}` → `{"id","ok","result"|"error"}`;
//!    `{"tools": true}` → `{"tools": [...] | null}`; `{"id","cancel": true}` drops the call.
//!
//! Each side requires the other's nonce to be 64 lowercase hex digits; otherwise, it closes.
//!
//! Any line over [`MAX_LINE`] bytes or outside the protocol closes the connection, and so does
//! reusing the id of a call whose task has not finished (even if cancelled). An outgoing line
//! that does not fit in [`MAX_LINE`] is replaced by a short error (with its id if it is a
//! reply).

use std::{
    collections::HashMap,
    fmt, io,
    net::Ipv4Addr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot},
};

use crate::{Error, discovery, lock};

pub const MAX_LINE: usize = 1024 * 1024;
pub const HELLO_LIMIT: Duration = Duration::from_secs(2);
/// Unauthenticated connections at once; the extra ones are closed at once.
const MAX_UNAUTHENTICATED: usize = 16;
/// Calls in progress per connection; the extra ones get an error with their id. On top of the
/// global cap of [`crate::Calls`]: it holds back the reader, which would otherwise open a task per
/// line.
const MAX_RUNNING: usize = 8;
/// Replies in the outgoing queue of a connection (each one, of [`MAX_LINE`] at most).
const QUEUE: usize = 16;
/// Timeout to write a line: if the client does not read, the connection is closed.
const WRITE_LIMIT: Duration = Duration::from_secs(10);
/// Before authenticating no more is needed: the hello takes about 180 bytes.
const MAX_HELLO: usize = 1024;
const CLIENT: &str = "ui-sdk/1 client";
const SERVER: &str = "ui-sdk/1 server";
const INSTANCE: &str = "ui-sdk/1 instance";

/// 32 random bytes in hex.
fn random_hex() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Like those of [`random_hex`]: exactly 64 lowercase hex digits. So `ns ‖ nc` cannot be split
/// any other way.
fn is_nonce(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// HMAC-SHA256 of the token over `side ‖ ns ‖ nc`. The labels differ within their first 15
/// bytes: one side's proof never passes as the other's.
fn proof(token: &str, side: &str, ns: &str, nc: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).expect("HMAC accepts any key");
    for part in [side, ns, nc] {
        mac.update(part.as_bytes());
    }
    hex(&mac.finalize().into_bytes())
}

/// Identifies the app instance by its token (one per launch) without storing it: repeating
/// pid and port is not enough to pass as the same one.
pub fn instance(token: &str) -> String {
    proof(token, INSTANCE, "", "")
}

fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("ui-sdk: {msg}"))
}

async fn app_line<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Value> {
    let line = tokio::time::timeout(HELLO_LIMIT, read_line(r, MAX_LINE))
        .await
        .map_err(|_| invalid("the app did not answer the handshake"))??
        .ok_or_else(|| invalid("the app closed the connection"))?;
    Ok(serde_json::from_slice(&line)?)
}

/// Client side of the hello: proves it knows `token` and checks that the app knows it too.
/// Returns the app's reply (`tools`, `app`) only if its proof is good.
pub async fn hello<R, W>(r: &mut R, w: &mut W, token: &str) -> io::Result<Value>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let first = app_line(r).await?;
    let ns = first["nonce"]
        .as_str()
        .filter(|ns| is_nonce(ns))
        .ok_or_else(|| invalid("handshake without a valid nonce"))?;
    let nc = random_hex()?;
    let hello = json!({ "hello": { "nonce": nc, "proof": proof(token, CLIENT, ns, &nc) } });
    w.write_all(format!("{hello}\n").as_bytes()).await?;
    let reply = app_line(r).await?;
    let good = reply["proof"]
        .as_str()
        .is_some_and(|p| same(p, &proof(token, SERVER, ns, &nc)));
    if !good {
        return Err(invalid("the app did not prove it knows the token"));
    }
    Ok(reply)
}

/// Token of one launch: 32 random bytes in hex. No `Display` and a masked `Debug` so it does
/// not end up in a log.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn random() -> io::Result<Self> {
        random_hex().map(Self)
    }

    /// To write it in the discovery file and nowhere else.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

/// What the transport needs from the app: the tools from the page's hello and the call.
pub trait Agent: Send + Sync + 'static {
    fn tools(&self) -> Option<Vec<Value>>;
    fn call(&self, tool: &str, input: Value) -> impl Future<Output = Result<Value, Error>> + Send;
}

/// Reads a line of at most `max` bytes, `\n` included. `Ok(None)` on a clean end of stream;
/// an error if it is longer or cut off halfway.
pub async fn read_line<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let n = r.take(max as u64).read_until(b'\n', &mut line).await?;
    if n == 0 {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ui-sdk: line too long or cut off",
        ));
    }
    Ok(Some(line))
}

/// Opens a free port on `127.0.0.1` with a new token and publishes the discovery file. Also
/// returns its path, to remove it on exit.
pub fn listen(app: &str) -> io::Result<(std::net::TcpListener, Token, PathBuf)> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let token = Token::random()?;
    let file = discovery::publish(&discovery::Entry {
        app: app.to_owned(),
        pid: std::process::id(),
        port: listener.local_addr()?.port(),
        token: token.expose().to_owned(),
        protocol: discovery::PROTOCOL,
    })?;
    Ok((listener, token, file))
}

/// Serves connections until the future is dropped. Needs a Tokio runtime.
pub async fn serve<A: Agent>(
    listener: std::net::TcpListener,
    token: Token,
    app: String,
    agent: Arc<A>,
) {
    let listener = match TcpListener::from_std(listener) {
        Ok(l) => l,
        Err(e) => return eprintln!("ui-sdk: could not listen: {e}"),
    };
    let unauthenticated = Arc::new(Semaphore::new(MAX_UNAUTHENTICATED));
    let mut pause = Duration::ZERO;
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                pause = Duration::ZERO;
                // With no free slot `stream` is dropped: the connection closes at once.
                if let Ok(permit) = unauthenticated.clone().try_acquire_owned() {
                    let (token, app, agent) = (token.clone(), app.clone(), agent.clone());
                    tokio::spawn(connection(stream, permit, token, app, agent));
                }
            }
            // If it keeps failing (e.g., no free descriptors), it does not retry in a tight loop.
            Err(_) => {
                pause = (pause * 2).clamp(Duration::from_millis(100), Duration::from_secs(1));
                tokio::time::sleep(pause).await;
            }
        }
    }
}

/// The `nc` and the proof of the client's hello.
fn client_hello(line: &[u8]) -> Option<(String, String)> {
    let v: Value = serde_json::from_slice(line).ok()?;
    let hello = v.get("hello")?;
    let nc = hello.get("nonce")?.as_str().filter(|nc| is_nonce(nc))?;
    Some((nc.to_owned(), hello.get("proof")?.as_str()?.to_owned()))
}

fn line(message: &Value) -> Vec<u8> {
    let mut line = message.to_string().into_bytes();
    line.push(b'\n');
    line
}

fn failed(id: u64, error: String) -> Vec<u8> {
    line(&json!({ "id": id, "ok": false, "error": error }))
}

/// `message` on one line or, if it does not fit in [`MAX_LINE`], the short error from `short`:
/// so the connection does not break and the other replies are not lost.
fn fit(message: Value, short: impl FnOnce(String) -> Value) -> Vec<u8> {
    let bytes = line(&message);
    if bytes.len() <= MAX_LINE {
        return bytes;
    }
    let error = format!(
        "ui-sdk: message of {} bytes, over the 1 MiB limit",
        bytes.len()
    );
    line(&short(error))
}

/// The page's tools on one line; if they do not fit, `null` and an error.
fn tools(mut message: Value, list: Option<Vec<Value>>) -> Vec<u8> {
    let mut short = message.clone();
    message["tools"] = json!(list);
    fit(message, |error| {
        short["tools"] = Value::Null;
        short["error"] = json!(error);
        short
    })
}

/// The reply to a call; if it does not fit on one line, an error with its id.
fn reply(id: u64, reply: Result<Value, Error>) -> Vec<u8> {
    let message = match reply {
        Ok(result) => json!({ "id": id, "ok": true, "result": result }),
        Err(e) => json!({ "id": id, "ok": false, "error": e.to_string() }),
    };
    fit(
        message,
        |error| json!({ "id": id, "ok": false, "error": error }),
    )
}

/// Calls in progress. Cancelling drops the `Sender` (and so the call), but the id stays taken
/// until its task finishes: reusing it before then is a protocol error.
type Running = Arc<Mutex<HashMap<u64, Option<oneshot::Sender<()>>>>>;

async fn connection<A: Agent>(
    stream: TcpStream,
    unauthenticated: OwnedSemaphorePermit,
    token: Token,
    app: String,
    agent: Arc<A>,
) {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);

    // Before authenticating only the nonce goes out; without a valid hello in time, it closes.
    let Ok(ns) = random_hex() else { return };
    if w.write_all(&line(&json!({ "nonce": ns }))).await.is_err() {
        return;
    }
    let hello = tokio::time::timeout(HELLO_LIMIT, read_line(&mut r, MAX_HELLO)).await;
    let Ok(Ok(Some(hello))) = hello else { return };
    let Some((nc, client)) = client_hello(&hello) else {
        return;
    };
    if !same(&client, &proof(token.expose(), CLIENT, &ns, &nc)) {
        return;
    }
    drop(unauthenticated);

    // Bounded queue: if the client does not read, it fills up, the writer gives up and the
    // connection closes.
    let (out, mut rx) = mpsc::channel::<Vec<u8>>(QUEUE);
    let mut writer = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            let written = tokio::time::timeout(WRITE_LIMIT, w.write_all(&line)).await;
            if !matches!(written, Ok(Ok(()))) {
                break;
            }
        }
    });
    let server = proof(token.expose(), SERVER, &ns, &nc);
    let greeting = json!({ "proof": server, "app": app });
    if out.send(tools(greeting, agent.tools())).await.is_err() {
        return writer.abort();
    }

    let running: Running = Arc::default();
    loop {
        let read = tokio::select! {
            read = read_line(&mut r, MAX_LINE) => read,
            _ = &mut writer => break,
        };
        let Ok(Some(request)) = read else { break };
        let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&request) else {
            break;
        };
        let id = m.get("id").and_then(Value::as_u64);
        match (id, m.get("tool"), m.get("cancel"), m.get("tools")) {
            (None, None, None, Some(Value::Bool(true))) if m.len() == 1 => {
                if out.send(tools(json!({}), agent.tools())).await.is_err() {
                    break;
                }
            }
            (Some(id), None, Some(Value::Bool(true)), None) if m.len() == 2 => {
                let mut running = lock(&running);
                if let Some(cancel) = running.get_mut(&id) {
                    cancel.take();
                }
            }
            (Some(id), Some(Value::String(tool)), None, None) => {
                let (cancel, cancelled) = oneshot::channel();
                let busy = {
                    let mut running = lock(&running);
                    if running.contains_key(&id) {
                        break; // id in use: another call with that id has not finished
                    }
                    let busy = running.len() >= MAX_RUNNING;
                    if !busy {
                        running.insert(id, Some(cancel));
                    }
                    busy
                };
                if busy {
                    let error = format!("ui-sdk: more than {MAX_RUNNING} calls in progress");
                    if out.send(failed(id, error)).await.is_err() {
                        break;
                    }
                    continue;
                }
                let (tool, input) = (tool.clone(), m.get("input").cloned().unwrap_or(Value::Null));
                let (agent, out, running) = (agent.clone(), out.clone(), running.clone());
                tokio::spawn(async move {
                    let answer = tokio::select! {
                        biased;
                        _ = cancelled => None,
                        answer = agent.call(&tool, input) => Some(reply(id, answer)),
                    };
                    // With the slot already reserved, the reply enters the queue and the id is
                    // freed under the same lock: the client cannot see one without the other.
                    let slot = match answer {
                        Some(_) => out.reserve().await.ok(),
                        None => None,
                    };
                    let mut running = lock(&running);
                    if let Some((slot, answer)) = slot.zip(answer) {
                        slot.send(answer);
                    }
                    running.remove(&id);
                });
            }
            _ => break,
        }
    }
    // Connection closed or outside the protocol: its calls are dropped and it closes.
    for cancel in lock(&running).values_mut() {
        cancel.take();
    }
    writer.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::AsyncReadExt,
        net::tcp::{OwnedReadHalf, OwnedWriteHalf},
    };

    struct Fixed;

    impl Agent for Fixed {
        fn tools(&self) -> Option<Vec<Value>> {
            Some(vec![
                json!({ "name": "snapshot", "inputSchema": { "type": "object" } }),
            ])
        }
        /// `big`: a result over [`MAX_LINE`]; `hang`: never finishes; the rest, echo.
        async fn call(&self, tool: &str, input: Value) -> Result<Value, Error> {
            match tool {
                "big" => Ok(json!("a".repeat(MAX_LINE))),
                "hang" => std::future::pending().await,
                _ => Ok(input),
            }
        }
    }

    /// Tools that do not fit on one line; calls, echo.
    struct Huge;

    impl Agent for Huge {
        fn tools(&self) -> Option<Vec<Value>> {
            Some(vec![
                json!({ "name": "x", "description": "a".repeat(MAX_LINE) }),
            ])
        }
        async fn call(&self, _: &str, input: Value) -> Result<Value, Error> {
            Ok(input)
        }
    }

    async fn start(agent: impl Agent) -> (std::net::SocketAddr, Token) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let token = Token::random().unwrap();
        tokio::spawn(serve(
            listener,
            token.clone(),
            "test".into(),
            Arc::new(agent),
        ));
        (addr, token)
    }

    /// Everything the server sends until it closes (a reset also counts as closing).
    /// Fails if it does not close shortly after the hello timeout.
    async fn received<R: AsyncReadExt + Unpin>(mut stream: R) -> Vec<u8> {
        let mut got = Vec::new();
        let limit = HELLO_LIMIT + Duration::from_secs(1);
        let closed = tokio::time::timeout(limit, stream.read_to_end(&mut got)).await;
        assert!(
            closed.is_ok(),
            "the connection is still open; received: {got:?}"
        );
        got
    }

    /// The app's first message: `{"nonce": ns}` and nothing else.
    async fn nonce<R: AsyncBufRead + Unpin>(r: &mut R) -> String {
        let line = read_line(r, MAX_LINE).await.unwrap().unwrap();
        let first: Value = serde_json::from_slice(&line).unwrap();
        let ns = first["nonce"].as_str().unwrap().to_owned();
        assert_eq!(first, json!({ "nonce": ns }));
        ns
    }

    type Authenticated = (BufReader<OwnedReadHalf>, OwnedWriteHalf, Value);

    /// Connection authenticated with the real client ([`hello`]) and the app's reply.
    async fn authenticated(addr: std::net::SocketAddr, token: &Token) -> Authenticated {
        let (r, mut w) = TcpStream::connect(addr).await.unwrap().into_split();
        let mut r = BufReader::new(r);
        let reply = hello(&mut r, &mut w, token.expose()).await.unwrap();
        (r, w, reply)
    }

    #[tokio::test]
    async fn without_the_right_proof_only_the_nonce_arrives_and_it_closes() {
        let (addr, token) = start(Fixed).await;
        let other = Token::random().unwrap();
        let nc = "c".repeat(64);
        // What the client sends after receiving the nonce; `None`, nothing.
        type Case<'a> = &'a dyn Fn(&str) -> Option<String>;
        let wrong: [Case; 6] = [
            &|_| None,
            // Proof with another token.
            &|ns| {
                Some(json!({"hello": {"nonce": nc, "proof": proof(other.expose(), CLIENT, ns, &nc)}}).to_string())
            },
            // The server's proof reflected: the right token with the other side's label.
            &|ns| {
                Some(json!({"hello": {"nonce": nc, "proof": proof(token.expose(), SERVER, ns, &nc)}}).to_string())
            },
            // The protocol 1 hello, with the token in clear.
            &|_| Some(json!({"hello": {"token": token.expose()}}).to_string()),
            // Right proof, but with a nonce that is not 64 lowercase hex digits.
            &|ns| {
                let nc = "C".repeat(64);
                Some(json!({"hello": {"nonce": nc, "proof": proof(token.expose(), CLIENT, ns, &nc)}}).to_string())
            },
            &|ns| {
                let nc = "c".repeat(63);
                Some(json!({"hello": {"nonce": nc, "proof": proof(token.expose(), CLIENT, ns, &nc)}}).to_string())
            },
        ];
        for (n, first) in wrong.iter().enumerate() {
            let (r, mut w) = TcpStream::connect(addr).await.unwrap().into_split();
            let mut r = BufReader::new(r);
            let ns = nonce(&mut r).await;
            if let Some(line) = first(&ns) {
                w.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            }
            assert_eq!(received(r).await, b"", "case {n}");
        }
    }

    #[tokio::test]
    async fn with_the_right_token_the_tools_arrive() {
        let (addr, token) = start(Fixed).await;
        let (mut r, mut w, reply) = authenticated(addr, &token).await;
        assert_eq!(reply["tools"], json!(Fixed.tools()));
        assert_eq!(reply["app"], "test");

        w.write_all(b"{\"id\":7,\"tool\":\"query\",\"input\":{\"x\":1}}\n")
            .await
            .unwrap();
        let line = read_line(&mut r, MAX_LINE).await.unwrap().unwrap();
        let reply: Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(reply, json!({ "id": 7, "ok": true, "result": { "x": 1 } }));
    }

    #[tokio::test]
    async fn a_fake_server_cannot_get_the_client_to_accept_it() {
        let token = Token::random().unwrap();
        let other = Token::random().unwrap();
        // Without the token, a server can answer with the client's proof reflected or with one
        // made with another token. With the token, a nonce that is not 64 lowercase hex digits
        // does not pass either.
        type Fake = fn(&Value, &str, &str) -> String;
        let fakes: [(String, &str, Fake); 3] = [
            ("5".repeat(64), "", |hello, _, _| {
                hello["hello"]["proof"].as_str().unwrap().to_owned()
            }),
            ("5".repeat(64), other.expose(), |hello, key, ns| {
                proof(key, SERVER, ns, hello["hello"]["nonce"].as_str().unwrap())
            }),
            ("A".repeat(64), token.expose(), |hello, key, ns| {
                proof(key, SERVER, ns, hello["hello"]["nonce"].as_str().unwrap())
            }),
        ];
        for (n, (ns, key, fake)) in fakes.into_iter().enumerate() {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let key = key.to_owned();
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let (r, mut w) = stream.into_split();
                let mut r = BufReader::new(r);
                w.write_all(format!("{}\n", json!({ "nonce": ns })).as_bytes())
                    .await
                    .unwrap();
                let Ok(Some(line)) = read_line(&mut r, MAX_LINE).await else {
                    return String::new();
                };
                let hello: Value = serde_json::from_slice(&line).unwrap();
                let reply = json!({ "proof": fake(&hello, &key, &ns), "tools": [], "app": "fake" });
                let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                String::from_utf8(line).unwrap()
            });
            let (r, mut w) = TcpStream::connect(addr).await.unwrap().into_split();
            let accepted = hello(&mut BufReader::new(r), &mut w, token.expose()).await;
            drop(w); // if the client rejects the nonce, the fake server stops waiting for its hello
            let seen = server.await.unwrap();
            assert!(
                accepted.is_err(),
                "case {n}: the client accepted the fake server"
            );
            assert!(
                !seen.contains(token.expose()),
                "case {n}: the token travelled"
            );
        }
    }

    #[tokio::test]
    async fn a_line_over_1_mib_closes_the_connection() {
        let (addr, token) = start(Fixed).await;
        let (r, mut w, _) = authenticated(addr, &token).await;

        // A valid request with padding: `MAX_LINE` bytes not counting the `\n`.
        let mut big = br#"{"id":1,"tool":"query","input":""#.to_vec();
        big.resize(MAX_LINE - 2, b'a');
        big.extend_from_slice(b"\"}\n");
        assert_eq!(big.len(), MAX_LINE + 1);
        let _ = w.write_all(&big).await;
        assert_eq!(received(r).await, b"", "must not answer the long line");
    }

    async fn reply<R: AsyncBufRead + Unpin>(r: &mut R) -> Value {
        let line = read_line(r, MAX_LINE).await.unwrap().unwrap();
        serde_json::from_slice(&line).unwrap()
    }

    #[tokio::test]
    async fn a_reply_over_1_mib_gives_an_error_with_its_id_and_the_connection_goes_on() {
        let (addr, token) = start(Fixed).await;
        let (mut r, mut w, _) = authenticated(addr, &token).await;
        w.write_all(b"{\"id\":1,\"tool\":\"big\"}\n").await.unwrap();
        let big = reply(&mut r).await;
        assert_eq!(
            (&big["id"], &big["ok"]),
            (&json!(1), &json!(false)),
            "{big}"
        );
        assert!(big["error"].is_string());

        w.write_all(b"{\"id\":2,\"tool\":\"query\",\"input\":3}\n")
            .await
            .unwrap();
        assert_eq!(
            reply(&mut r).await,
            json!({ "id": 2, "ok": true, "result": 3 })
        );
    }

    #[tokio::test]
    async fn tools_over_1_mib_give_a_short_error_and_the_connection_goes_on() {
        let (addr, token) = start(Huge).await;
        let (mut r, mut w, greeting) = authenticated(addr, &token).await;
        w.write_all(b"{\"tools\":true}\n{\"id\":1,\"tool\":\"query\",\"input\":2}\n")
            .await
            .unwrap();
        for tools in [greeting, reply(&mut r).await] {
            assert_eq!(tools["tools"], Value::Null, "{tools}");
            assert!(tools["error"].is_string(), "{tools}");
        }
        assert_eq!(
            reply(&mut r).await,
            json!({ "id": 1, "ok": true, "result": 2 })
        );
    }

    #[tokio::test]
    async fn reusing_a_cancelled_id_whose_task_still_runs_closes_the_connection() {
        let (addr, token) = start(Fixed).await;
        let (r, mut w, _) = authenticated(addr, &token).await;
        // In a single write: the task of call 1 has not finished when the third line arrives.
        w.write_all(
            b"{\"id\":1,\"tool\":\"hang\"}\n{\"id\":1,\"cancel\":true}\n{\"id\":1,\"tool\":\"query\"}\n",
        )
        .await
        .unwrap();
        assert_eq!(received(r).await, b"");
    }

    #[tokio::test]
    async fn at_most_16_unauthenticated_connections() {
        let (addr, token) = start(Fixed).await;
        // Authenticated ones do not count towards the cap.
        let mut held = Vec::new();
        for _ in 0..16 {
            held.push(authenticated(addr, &token).await);
        }
        let mut idle = Vec::new();
        for _ in 0..16 {
            let mut r = BufReader::new(TcpStream::connect(addr).await.unwrap());
            nonce(&mut r).await;
            idle.push(r);
        }
        // The 17th is closed at once, without a nonce and without waiting for the hello timeout.
        let extra = TcpStream::connect(addr).await.unwrap();
        let mut got = Vec::new();
        let closed =
            tokio::time::timeout(HELLO_LIMIT / 2, BufReader::new(extra).read_to_end(&mut got))
                .await;
        assert!(closed.is_ok(), "the 17th connection is still open");
        assert_eq!(got, b"");
    }

    proptest::proptest! {
        /// Nonces must be exactly 64 lowercase hex digits (both `is_nonce` and `client_hello`),
        /// client and server proofs never collide, distinct tokens produce distinct proofs, the
        /// token never appears in `proof` or `instance`, and `same` checks every byte.
        #[test]
        fn hmac_and_nonce_invariants(
            tok1 in "[0-9a-f]{64}",
            tok2 in "[0-9a-f]{64}",
            ns in "[0-9a-f]{64}",
            nc in "[0-9a-f]{64}",
            flip_pos in 0usize..64,
            extra_hex in "[0-9a-f]",
            a in "[a-zA-Z0-9_-]{1,64}",
            byte_pos in 0usize..64,
            xor_mask in 1u8..=127,
        ) {
            // Valid 64-lowercase-hex nonce is accepted by both `is_nonce` and `client_hello`.
            proptest::prop_assert!(is_nonce(&nc));
            let ok_line = json!({
                "hello": { "nonce": nc, "proof": proof(&tok1, CLIENT, &ns, &nc) }
            })
            .to_string();
            proptest::prop_assert!(client_hello(ok_line.as_bytes()).is_some());

            // Boundary perturbations: 63 chars, 65 chars, non-hex char, uppercase hex char.
            let mut bad_cases = vec![
                nc[..63].to_owned(),
                format!("{nc}{extra_hex}"),
                {
                    let mut b = nc.as_bytes().to_vec();
                    b[flip_pos] = b'g';
                    String::from_utf8(b).unwrap()
                },
            ];
            if let Some(alpha) = nc.bytes().position(|b| b.is_ascii_lowercase()) {
                let mut b = nc.as_bytes().to_vec();
                b[alpha] = b[alpha].to_ascii_uppercase();
                bad_cases.push(String::from_utf8(b).unwrap());
            }
            for bad in bad_cases {
                proptest::prop_assert!(!is_nonce(&bad), "accepted bad nonce: {bad}");
                let line = json!({
                    "hello": { "nonce": bad, "proof": proof(&tok1, CLIENT, &ns, &bad) }
                })
                .to_string();
                proptest::prop_assert!(client_hello(line.as_bytes()).is_none(), "client_hello accepted: {bad}");
            }

            let c = proof(&tok1, CLIENT, &ns, &nc);
            let s = proof(&tok1, SERVER, &ns, &nc);
            proptest::prop_assert_ne!(&c, &s);
            proptest::prop_assert!(is_nonce(&c) && is_nonce(&s));
            proptest::prop_assert_ne!(&c, &tok1);
            proptest::prop_assert_ne!(&instance(&tok1), &tok1);
            if tok1 != tok2 {
                proptest::prop_assert_ne!(c, proof(&tok2, CLIENT, &ns, &nc));
                proptest::prop_assert_ne!(instance(&tok1), instance(&tok2));
            }

            // `same` returns true on identical strings and false on any differing byte or length.
            proptest::prop_assert!(same(&a, &a));
            proptest::prop_assert!(!same(&a, &a[..a.len() - 1]));
            proptest::prop_assert!(!same(&a, ""));
            let mut mutated = a.as_bytes().to_vec();
            let pos = byte_pos % mutated.len();
            mutated[pos] ^= xor_mask;
            if let Ok(b) = String::from_utf8(mutated) {
                proptest::prop_assert!(!same(&a, &b));
            }
        }

        /// `read_line` never returns more than `max` bytes nor an unterminated line.
        #[test]
        fn read_line_never_exceeds_max_or_returns_unterminated(
            data in proptest::collection::vec(proptest::num::u8::ANY, 0..300),
            max in 1usize..128,
        ) {
            let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
            let got = rt.block_on(read_line(&mut std::io::Cursor::new(data.as_slice()), max));
            let first_nl = data.iter().position(|&b| b == b'\n');
            match got {
                Ok(None) => proptest::prop_assert!(data.is_empty()),
                Ok(Some(line)) => {
                    proptest::prop_assert!(line.len() <= max);
                    proptest::prop_assert_eq!(line.last(), Some(&b'\n'));
                    proptest::prop_assert_eq!(Some(line.len() - 1), first_nl);
                }
                Err(e) => {
                    proptest::prop_assert_eq!(e.kind(), io::ErrorKind::InvalidData);
                    proptest::prop_assert!(!data.is_empty());
                    proptest::prop_assert!(first_nl.is_none_or(|pos| pos + 1 > max));
                }
            }
        }
    }
}
