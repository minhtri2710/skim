//! A minimal JSON-RPC client for a language server over stdio (src/lsp/client.ts): Content-Length framing, one
//! process per client, a timeout on every request; a timeout kills the server, since a server that stopped answering
//! one request will not answer the next.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use skim_core::js::{self, Value};
use skim_core::jsre::JsRegex;

static CONTENT_LENGTH: LazyLock<JsRegex> =
    LazyLock::new(|| JsRegex::new(r"content-length:\s*(\d+)", "i").unwrap());

/// Upper bound on the reader's frame buffer (32 MiB) so a misbehaving server cannot cause unbounded memory growth.
const MAX_BUFFER_BYTES: usize = 32 * 1024 * 1024;
/// Upper bound on queued outbound JSON-RPC messages to the writer thread.
const WRITE_QUEUE_CAP: usize = 256;

/// Why a request got no answer.
#[derive(Clone, Debug, PartialEq)]
pub enum LspError {
    /// A request outlived the timeout (the server was killed).
    Timeout(String),
    Failed(String),
}

impl LspError {
    pub fn message(&self) -> &str {
        match self {
            LspError::Timeout(m) | LspError::Failed(m) => m,
        }
    }
}

/// The start of a location's range as the server reported it: 0-based line and UTF-16 character, any JSON value
/// (None where the property is missing).
#[derive(Clone, Debug, PartialEq)]
pub struct LspLocation {
    pub uri: String,
    pub line: Option<Value>,
    pub character: Option<Value>,
}

enum Event {
    Response {
        id: f64,
        result: Result<Value, String>,
    },
    Failed(String),
    Eof,
}

enum WriteCmd {
    Message(String),
    Close,
}

struct Writer {
    tx: SyncSender<WriteCmd>,
    dead: AtomicBool,
}

impl Writer {
    fn new(mut stdin: ChildStdin, event_tx: mpsc::Sender<Event>) -> Arc<Self> {
        let (tx, rx) = mpsc::sync_channel::<WriteCmd>(WRITE_QUEUE_CAP);
        let writer = Arc::new(Writer {
            tx,
            dead: AtomicBool::new(false),
        });
        let w = Arc::clone(&writer);
        std::thread::spawn(move || {
            for cmd in rx {
                match cmd {
                    WriteCmd::Message(body) => {
                        if w.dead.load(Ordering::SeqCst) {
                            break;
                        }
                        let header = format!("Content-Length: {}\r\n\r\n", body.len());
                        if let Err(e) = stdin
                            .write_all(header.as_bytes())
                            .and_then(|_| stdin.write_all(body.as_bytes()))
                            .and_then(|_| stdin.flush())
                        {
                            w.dead.store(true, Ordering::SeqCst);
                            let _ = event_tx.send(Event::Failed(format!(
                                "failed to write to language server: {e}"
                            )));
                            break;
                        }
                    }
                    WriteCmd::Close => break,
                }
            }
            drop(stdin);
        });
        writer
    }

    /// Non-blocking enqueue to the writer thread. Never blocks the caller (main or reader thread) if the
    /// server stops reading stdin; fails fast when the queue is full or the writer is closed.
    fn send(&self, message: &Value) -> Result<(), String> {
        if self.dead.load(Ordering::SeqCst) {
            return Err("language server writer is closed".into());
        }
        let body = message.to_json();
        match self.tx.try_send(WriteCmd::Message(body)) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => {
                self.dead.store(true, Ordering::SeqCst);
                Err("language server write queue is full".into())
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.dead.store(true, Ordering::SeqCst);
                Err("language server writer is closed".into())
            }
        }
    }

    fn close(&self) {
        self.dead.store(true, Ordering::SeqCst);
        let _ = self.tx.try_send(WriteCmd::Close);
    }
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn num(n: f64) -> Value {
    Value::Number(n)
}

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn get<'v>(v: &'v Value, k: &str) -> Option<&'v Value> {
    v.as_object().and_then(|o| o.get(k))
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::Number(n)) => *n != 0.0 && !n.is_nan(),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Splits the frames out of the read buffer: answers server requests with null and hands responses on.
fn drain(buffer: &mut Vec<u8>, writer: &Writer, tx: &mpsc::Sender<Event>) -> bool {
    loop {
        if buffer.len() > MAX_BUFFER_BYTES {
            let _ = tx.send(Event::Failed(format!(
                "language server frame exceeded {} bytes",
                MAX_BUFFER_BYTES
            )));
            return false;
        }
        let Some(end) = find(buffer, b"\r\n\r\n") else {
            return true;
        };
        let header = js::utf8_lossy(&buffer[..end]);
        let length = CONTENT_LENGTH
            .exec(&header)
            .and_then(|m| m.get(1))
            .map(|d| js::to_number(&d))
            .filter(|n| n.is_finite() && *n >= 0.0);
        let Some(length) = length else {
            let _ = tx.send(Event::Failed(
                "language server sent a frame without Content-Length".into(),
            ));
            return false;
        };
        if length > MAX_BUFFER_BYTES as f64 {
            let _ = tx.send(Event::Failed(format!(
                "language server frame exceeded {} bytes",
                MAX_BUFFER_BYTES
            )));
            return false;
        }
        let start = end + 4;
        let len_usize = length as usize;
        if buffer.len() < start.saturating_add(len_usize) {
            return true;
        }
        let stop = start + len_usize;
        let body = js::utf8_lossy(&buffer[start..stop]);
        buffer.drain(..stop);
        let Ok(msg) = js::parse_json(&body) else {
            continue;
        };
        let id = get(&msg, "id");
        if let (Some(_), Some(id)) = (get(&msg, "method"), id) {
            // a request from the server (workspace/configuration, window/workDoneProgress/create): answer with null
            if let Err(why) = writer.send(&obj(vec![
                ("jsonrpc", s("2.0")),
                ("id", id.clone()),
                ("result", Value::Null),
            ])) {
                let _ = tx.send(Event::Failed(why));
                return false;
            }
            continue;
        }
        let Some(Value::Number(id)) = id else {
            continue;
        };
        let result = match get(&msg, "error") {
            e if truthy(e) => Err(match get(e.unwrap(), "message") {
                None | Some(Value::Null) => "language server error".to_string(),
                Some(m) => js::to_display(m),
            }),
            _ => Ok(match get(&msg, "result") {
                None => Value::Null,
                Some(r) => r.clone(),
            }),
        };
        let _ = tx.send(Event::Response { id: *id, result });
    }
}

pub struct LspClient {
    child: Child,
    writer: Arc<Writer>,
    rx: Receiver<Event>,
    /// Requests awaiting an answer: id -> (method, deadline).
    pending: BTreeMap<i64, (String, Instant)>,
    /// Settled requests in the order they settled.
    answered: Vec<(i64, Result<Value, LspError>)>,
    next_id: i64,
    dead: Option<LspError>,
    eof: bool,
    timeout: Duration,
    timeout_ms: f64,
    /// Requests sent, including initialize and shutdown.
    pub requests: i64,
}

/// setTimeout's delay: a value that does not fit a 32-bit signed integer fires after 1 ms.
fn timer(ms: f64) -> Duration {
    Duration::from_millis(if ms > 2_147_483_647.0 { 1 } else { ms as u64 })
}

impl LspClient {
    pub fn new(command: &[String], cwd: &str, timeout_ms: f64) -> Result<LspClient, String> {
        let mut child = Command::new(&command[0])
            .args(&command[1..])
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound if !command[0].contains('/') => {
                    format!("Executable not found in $PATH: {}", js::quote(&command[0]))
                }
                _ => format!(
                    "{}, posix_spawn '{}'",
                    crate::fsx::message(&e, "posix_spawn", None)
                        .split(", posix_spawn")
                        .next()
                        .unwrap_or_default(),
                    command[0]
                ),
            })?;
        let (tx, rx) = mpsc::channel();
        let stdin = child.stdin.take().unwrap();
        let writer = Writer::new(stdin, tx.clone());
        let mut stdout = child.stdout.take().unwrap();
        let w = Arc::clone(&writer);
        std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 65536];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buffer.extend_from_slice(&chunk[..n]);
                        if !drain(&mut buffer, &w, &tx) {
                            break;
                        }
                    }
                }
            }
            let _ = tx.send(Event::Eof);
        });
        Ok(LspClient {
            child,
            writer,
            rx,
            pending: BTreeMap::new(),
            answered: Vec::new(),
            next_id: 1,
            dead: None,
            eof: false,
            timeout: timer(timeout_ms),
            timeout_ms,
            requests: 0,
        })
    }

    fn fail(&mut self, error: LspError) {
        if self.dead.is_some() {
            return;
        }
        self.dead = Some(error.clone());
        self.writer.dead.store(true, Ordering::SeqCst);
        for (id, _) in std::mem::take(&mut self.pending) {
            self.answered.push((id, Err(error.clone())));
        }
    }

    pub fn kill(&mut self, error: LspError) {
        self.fail(error);
        let _ = self.child.kill();
    }

    /// Sends a request; its answer is collected by wait.
    pub fn send_request(&mut self, method: &str, params: Value) -> Result<i64, LspError> {
        if let Some(d) = &self.dead {
            return Err(d.clone());
        }
        let id = self.next_id;
        self.next_id += 1;
        self.requests += 1;
        self.pending
            .insert(id, (method.to_string(), Instant::now() + self.timeout));
        if let Err(why) = self.writer.send(&obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", num(id as f64)),
            ("method", s(method)),
            ("params", params),
        ])) {
            let err = LspError::Failed(why);
            self.fail(err.clone());
            return Err(err);
        }
        Ok(id)
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), LspError> {
        if let Some(d) = &self.dead {
            return Err(d.clone());
        }
        if let Err(why) = self.writer.send(&obj(vec![
            ("jsonrpc", s("2.0")),
            ("method", s(method)),
            ("params", params),
        ])) {
            let err = LspError::Failed(why);
            self.fail(err.clone());
            return Err(err);
        }
        Ok(())
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::Response { id, result } => {
                if id.fract() != 0.0 {
                    return;
                }
                let id = id as i64;
                if self.pending.remove(&id).is_some() {
                    self.answered.push((id, result.map_err(LspError::Failed)));
                }
            }
            Event::Failed(m) => self.fail(LspError::Failed(m)),
            Event::Eof => self.eof = true,
        }
    }

    fn check_exit(&mut self) {
        if let Ok(Some(st)) = self.child.try_wait() {
            use std::os::unix::process::ExitStatusExt;
            let code = st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0));
            while let Ok(e) = self.rx.try_recv() {
                self.handle(e);
            }
            self.fail(LspError::Failed(format!(
                "language server exited with code {code}"
            )));
        }
    }

    /// The next settled request among ids, in the order answers (or a failure) arrive.
    pub fn wait_any(&mut self, ids: &[i64]) -> (i64, Result<Value, LspError>) {
        loop {
            if let Some(k) = self.answered.iter().position(|(id, _)| ids.contains(id)) {
                return self.answered.remove(k);
            }
            let now = Instant::now();
            let earliest = self
                .pending
                .iter()
                .filter(|(id, _)| ids.contains(id))
                .min_by_key(|(id, (_, d))| (*d, **id))
                .map(|(id, (m, d))| (*id, m.clone(), *d));
            if let Some((_, method, deadline)) = &earliest
                && *deadline <= now
            {
                let ms = js::number_to_string(self.timeout_ms);
                self.kill(LspError::Timeout(format!(
                    "{method} timed out after {ms} ms"
                )));
                continue;
            }
            let step = Duration::from_millis(if self.eof { 5 } else { 20 });
            let wait = earliest.map_or(step, |(_, _, d)| (d - now).min(step));
            match self.rx.recv_timeout(wait) {
                Ok(e) => self.handle(e),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.eof = true,
            }
            self.check_exit();
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, LspError> {
        let id = self.send_request(method, params)?;
        self.wait_any(&[id]).1
    }

    pub fn initialize(&mut self, root_uri: &str) -> Result<(), LspError> {
        let params = obj(vec![
            ("processId", num(std::process::id() as f64)),
            ("rootUri", s(root_uri)),
            (
                "workspaceFolders",
                Value::Array(vec![obj(vec![("uri", s(root_uri)), ("name", s("root"))])]),
            ),
            (
                "capabilities",
                obj(vec![
                    (
                        "textDocument",
                        obj(vec![
                            ("definition", obj(vec![("linkSupport", Value::Bool(false))])),
                            ("references", obj(vec![])),
                            (
                                "synchronization",
                                obj(vec![("didSave", Value::Bool(false))]),
                            ),
                        ]),
                    ),
                    (
                        "workspace",
                        obj(vec![
                            ("workspaceFolders", Value::Bool(true)),
                            ("configuration", Value::Bool(false)),
                        ]),
                    ),
                ]),
            ),
        ]);
        self.request("initialize", params)?;
        self.notify("initialized", obj(vec![]))?;
        Ok(())
    }

    pub fn did_open(&mut self, uri: &str, language_id: &str, text: &str) -> Result<(), LspError> {
        self.notify(
            "textDocument/didOpen",
            obj(vec![(
                "textDocument",
                obj(vec![
                    ("uri", s(uri)),
                    ("languageId", s(language_id)),
                    ("version", num(1.0)),
                    ("text", s(text)),
                ]),
            )]),
        )
    }

    pub fn position(uri: &str, line: i64, character: i64) -> Vec<(&'static str, Value)> {
        vec![
            ("textDocument", obj(vec![("uri", s(uri))])),
            (
                "position",
                obj(vec![
                    ("line", num(line as f64)),
                    ("character", num(character as f64)),
                ]),
            ),
        ]
    }

    pub fn send_definition(
        &mut self,
        uri: &str,
        line: i64,
        character: i64,
    ) -> Result<i64, LspError> {
        self.send_request(
            "textDocument/definition",
            obj(Self::position(uri, line, character)),
        )
    }

    pub fn references(
        &mut self,
        uri: &str,
        line: i64,
        character: i64,
    ) -> Result<Vec<LspLocation>, String> {
        let mut p = Self::position(uri, line, character);
        p.push((
            "context",
            obj(vec![("includeDeclaration", Value::Bool(false))]),
        ));
        let r = self
            .request("textDocument/references", obj(p))
            .map_err(|e| e.message().to_string())?;
        locations(&r)
    }

    /// shutdown and exit, then kill the process if it is still running; the process is reaped either way.
    pub fn close(&mut self) {
        if self.dead.is_none() && self.request("shutdown", Value::Null).is_ok() {
            let _ = self.notify("exit", Value::Null);
        }
        let deadline = Instant::now() + timer(self.timeout_ms.min(2000.0));
        let exited = loop {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if !exited {
            self.kill(LspError::Failed("language server did not exit".into()));
        }
        self.writer.close();
        let _ = self.child.wait();
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.writer.close();
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Location | Location[] | LocationLink[] | null as plain locations; Err as the reference's TypeError when a range
/// has no start.
pub fn locations(result: &Value) -> Result<Vec<LspLocation>, String> {
    let list: Vec<&Value> = match result {
        Value::Array(a) => a.iter().collect(),
        r if truthy(Some(r)) => vec![r],
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for item in list {
        if !matches!(item, Value::Object(_) | Value::Array(_)) {
            continue;
        }
        let pick = |uri: &str, range: &str| match (get(item, uri), get(item, range)) {
            (Some(Value::String(u)), r) if truthy(r) => Some((u.clone(), r.unwrap().clone())),
            _ => None,
        };
        let Some((uri, range)) =
            pick("uri", "range").or_else(|| pick("targetUri", "targetSelectionRange"))
        else {
            continue;
        };
        let start = match get(&range, "start") {
            None => {
                return Err("undefined is not an object (evaluating 'l.range.start.line')".into());
            }
            Some(Value::Null) => {
                return Err("null is not an object (evaluating 'l.range.start.line')".into());
            }
            Some(st) => st.clone(),
        };
        out.push(LspLocation {
            uri,
            line: get(&start, "line").cloned(),
            character: get(&start, "character").cloned(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_writer(cap: usize) -> (Writer, mpsc::Receiver<WriteCmd>) {
        let (tx, rx) = mpsc::sync_channel(cap);
        (
            Writer {
                tx,
                dead: AtomicBool::new(false),
            },
            rx,
        )
    }

    #[test]
    fn drain_rejects_oversized_content_length() {
        let (writer, _rx) = dummy_writer(4);
        let (tx, rx) = mpsc::channel();
        let mut buf = format!("Content-Length: {}\r\n\r\n", MAX_BUFFER_BYTES + 1).into_bytes();
        assert!(!drain(&mut buf, &writer, &tx));
        match rx.try_recv().unwrap() {
            Event::Failed(m) => assert!(m.contains("exceeded")),
            _ => panic!("expected Event::Failed"),
        }
    }

    #[test]
    fn drain_rejects_oversized_raw_buffer() {
        let (writer, _rx) = dummy_writer(4);
        let (tx, rx) = mpsc::channel();
        let mut buf = vec![b'x'; MAX_BUFFER_BYTES + 1];
        assert!(!drain(&mut buf, &writer, &tx));
        match rx.try_recv().unwrap() {
            Event::Failed(m) => assert!(m.contains("exceeded")),
            _ => panic!("expected Event::Failed"),
        }
    }

    #[test]
    fn drain_answers_server_request_without_blocking_when_queue_full() {
        let (writer, _rx) = dummy_writer(0);
        let (tx, rx) = mpsc::channel();
        let body = r#"{"jsonrpc":"2.0","id":7,"method":"workspace/configuration","params":{}}"#;
        let mut buf = format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes();
        assert!(!drain(&mut buf, &writer, &tx));
        match rx.try_recv().unwrap() {
            Event::Failed(m) => assert!(m.contains("write queue is full")),
            _ => panic!("expected Event::Failed when write queue is full"),
        }
    }

    #[test]
    fn writer_send_reports_closed_channel_instead_of_swallowing() {
        let (writer, rx) = dummy_writer(1);
        drop(rx);
        let err = writer.send(&obj(vec![("jsonrpc", s("2.0"))])).unwrap_err();
        assert!(err.contains("closed"));
        assert!(writer.dead.load(Ordering::SeqCst));
    }

    #[test]
    fn writer_send_fails_fast_when_queue_is_full() {
        let (writer, _rx) = dummy_writer(1);
        writer.send(&obj(vec![("jsonrpc", s("2.0"))])).unwrap();
        let err = writer.send(&obj(vec![("jsonrpc", s("2.0"))])).unwrap_err();
        assert!(err.contains("write queue is full"));
        assert!(writer.dead.load(Ordering::SeqCst));
    }
}
