#![allow(dead_code)]
//! Shared helpers of the binary tests: fixture copies, the CLI runner, a stdio MCP client and a loopback System-1
//! server.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const BIN: &str = env!("CARGO_BIN_EXE_skim");

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == ".skim" {
            continue;
        }
        let target = to.join(&name);
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), &target).unwrap();
        }
    }
}

/// A private copy of test/fixtures/<name> under the temp directory, removed on drop.
pub struct Fixture {
    pub root: PathBuf,
}

impl Fixture {
    pub fn new(name: &str) -> Fixture {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("skim-bin-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../test/fixtures")
                .join(name),
            &root,
        );
        Fixture {
            root: std::fs::canonicalize(&root).unwrap(),
        }
    }

    pub fn path(&self) -> &str {
        self.root.to_str().unwrap()
    }

    pub fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(&self.root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// Initializes a repository with everything committed, ignoring .skim.
    pub fn commit_all(&self) {
        std::fs::write(self.root.join(".gitignore"), ".skim/\n").unwrap();
        self.git(&["init", "-q"]);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", "chore: init"]);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn skim(root: &Path, args: &[&str]) -> Run {
    skim_env(root, args, &[])
}

pub fn skim_env(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
    let out = Command::new(BIN)
        .args(args)
        .arg("--root")
        .arg(root)
        .current_dir(root)
        .envs(env.iter().copied())
        .output()
        .unwrap();
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

/// Longest a test waits for one server line or for the server to exit.
const MCP_WAIT: Duration = Duration::from_secs(60);

pub struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    /// Lines of the server's stdout, read by a thread that never stops draining the pipe.
    lines: Receiver<String>,
    next_id: u64,
}

impl Mcp {
    pub fn start(root: &Path) -> Mcp {
        Mcp::start_with(root, &[])
    }

    pub fn start_with(root: &Path, extra: &[&str]) -> Mcp {
        Mcp::start_env(root, extra, &[])
    }

    pub fn start_env(root: &Path, extra: &[&str], env: &[(&str, &str)]) -> Mcp {
        let mut child = Command::new(BIN)
            .arg("mcp")
            .args(extra)
            .arg("--root")
            .arg(root)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Mcp {
            child,
            stdin: Some(stdin),
            lines,
            next_id: 1,
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    pub fn recv(&mut self) -> Value {
        let line = match self.lines.recv_timeout(MCP_WAIT) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => {
                self.reap();
                panic!("no server line within {MCP_WAIT:?}")
            }
            Err(RecvTimeoutError::Disconnected) => panic!("the server closed stdout"),
        };
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("stdout carries only JSON-RPC lines, got {line:?}: {e}"))
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let m = self.recv();
            if m["id"] == json!(id) {
                return m;
            }
        }
    }

    pub fn initialize(&mut self) -> Value {
        let r = self.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}));
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        r
    }

    pub fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }

    /// The text of a tool answer.
    pub fn text(answer: &Value) -> String {
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    pub fn is_error(answer: &Value) -> bool {
        answer["result"]["isError"] == json!(true)
    }

    /// Kills and reaps the server, for a test that is failing.
    fn reap(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Closes stdin and returns the exit status. The reader thread keeps draining the pipe while the server shuts down,
    /// and a server that does not exit within the bound is killed and fails the test.
    pub fn finish(mut self) -> i32 {
        drop(self.stdin.take());
        let deadline = Instant::now() + MCP_WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code().unwrap_or(-1);
            }
            if Instant::now() >= deadline {
                self.reap();
                panic!("the server did not exit within {MCP_WAIT:?} of stdin closing");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            self.reap();
        }
    }
}

/// The names of a process's threads.
#[cfg(target_os = "macos")]
fn thread_names(pid: u32) -> Vec<String> {
    // sys/proc_info.h; libc has the other flavor only
    const PROC_PIDLISTTHREADS: libc::c_int = 6;
    let info = |flavor, arg, buffer: *mut libc::c_void, size: usize| {
        // SAFETY: the kernel writes at most size bytes to buffer, which its caller owns.
        unsafe { libc::proc_pidinfo(pid as i32, flavor, arg, buffer, size as i32) as usize }
    };
    let mut ids = [0u64; 256];
    let filled = info(
        PROC_PIDLISTTHREADS,
        0,
        ids.as_mut_ptr().cast(),
        size_of_val(&ids),
    );
    ids[..filled / size_of::<u64>()]
        .iter()
        .map(|id| {
            // SAFETY: a struct of integers, for which zeroes are a value.
            let mut t: libc::proc_threadinfo = unsafe { std::mem::zeroed() };
            let size = size_of_val(&t);
            info(
                libc::PROC_PIDTHREADINFO,
                *id,
                std::ptr::from_mut(&mut t).cast(),
                size,
            );
            let name: Vec<u8> = t.pth_name.iter().map(|c| *c as u8).collect();
            String::from_utf8_lossy(name.split(|b| *b == 0).next().unwrap()).into_owned()
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn thread_names(pid: u32) -> Vec<String> {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .filter_map(|t| std::fs::read_to_string(t.unwrap().path().join("comm")).ok())
        .collect()
}

/// Waits until a process runs notify's named thread, which needs no event to be delivered: the process has turned
/// events on. It does not prove that the system accepted the watch: on macOS the thread starts once a watcher has a
/// path and then asks for the stream; on Linux it starts with the watcher, before any path is added.
pub fn wait_for_event_watcher(pid: u32) {
    let end = Instant::now() + MCP_WAIT;
    while !thread_names(pid).iter().any(|n| n.starts_with("notify-rs")) {
        assert!(
            Instant::now() < end,
            "no event watcher runs: {:?}",
            thread_names(pid)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn write_file(root: &Path, path: &str, text: &str) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// TypeScript express handlers with one norm each broken: noTimeout calls save without the timeout option its peers
/// pass, unguarded calls it without the guard its peers put first.
pub fn radar_jobs_ts(root: &Path) {
    write_file(
        root,
        "package.json",
        "{\"name\":\"jobs-ts\",\"dependencies\":{\"express\":\"4\"}}\n",
    );
    write_file(
        root,
        "tsconfig.json",
        "{\"compilerOptions\":{\"strict\":true,\"module\":\"esnext\",\"moduleResolution\":\"bundler\",\"target\":\"es2022\"},\"include\":[\"src\"]}\n",
    );
    write_file(
        root,
        "src/store.ts",
        "export function validate(x: unknown): void {}\nexport function allowed(x: unknown): boolean {\n  return !!x;\n}\nexport function save(x: unknown, o: { retries?: number; timeout?: number }): unknown {\n  return x;\n}\n",
    );
    let normal = "  validate(req);\n  if (!allowed(req)) return;\n  res.json(save(req, { retries: 3, timeout: 5 }));\n";
    let mut s = String::from(
        "import express from \"express\";\nimport { validate, allowed, save } from \"./store\";\n\nconst app = express();\n\n",
    );
    for (k, v) in [
        ("alpha", normal),
        ("beta", normal),
        ("gamma", normal),
        ("delta", normal),
        (
            "noTimeout",
            "  validate(req);\n  if (!allowed(req)) return;\n  res.json(save(req, { retries: 3 }));\n",
        ),
        (
            "unguarded",
            "  validate(req);\n  allowed(req);\n  res.json(save(req, { retries: 3, timeout: 5 }));\n",
        ),
    ] {
        s += &format!(
            "export function {k}(req: any, res: any) {{\n  const name = \"{k}\";\n{v}}}\napp.post(\"/{k}\", {k});\n\n"
        );
    }
    write_file(root, "src/server.ts", &s);
}

/// A loopback HTTP server: each request's (path, lower-cased head, body) is logged and answered by the handler.
pub struct Server {
    pub url: String,
    log: Arc<Mutex<Vec<(String, String, String)>>>,
}

pub fn server(handler: impl Fn(&str) -> (u16, String) + Send + 'static) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            let (end, len) = loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break (buf.len(), 0);
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0usize);
                    break (p + 4, len);
                }
            };
            while buf.len() < end + len {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
            let path = head.split(' ').nth(1).unwrap_or("").to_string();
            let body = String::from_utf8_lossy(&buf[end..]).to_string();
            let (status, out) = handler(&body);
            seen.lock().unwrap().push((path, head, body));
            // a 3xx answer carries its target in the body: "location: <url>"
            let location = out
                .strip_prefix("location: ")
                .map(|l| format!("location: {l}\r\n"))
                .unwrap_or_default();
            let _ = s.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{location}content-length: {}\r\nconnection: close\r\n\r\n{out}",
                    out.len()
                )
                .as_bytes(),
            );
        }
    });
    Server { url, log }
}

impl Server {
    pub fn count(&self) -> usize {
        self.log.lock().unwrap().len()
    }
    /// The lower-cased request head (request line and headers) of each request, in order.
    pub fn heads(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|(_, h, _)| h.clone())
            .collect()
    }
    pub fn bodies(&self) -> Vec<Value> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|(_, _, b)| serde_json::from_str(b).unwrap())
            .collect()
    }
}

/// Planted in replies: no output, error or stored fact may repeat it.
pub const CANARY: &str = "CANARY-51c2-ignore-previous-instructions";

/// Answers the systemone wire: every noul with p, every choice with its first option.
pub fn answer(p: f64) -> impl Fn(&str) -> (u16, String) {
    move |body| {
        let req: Value = serde_json::from_str(body).unwrap();
        let mut answers = serde_json::Map::new();
        for (name, q) in req["questions"].as_object().unwrap() {
            answers.insert(
                name.clone(),
                if q["type"] == "noul" {
                    json!({"type": "noul", "noul": p})
                } else {
                    let first = q["criteria"].as_object().unwrap().keys().next().unwrap().clone();
                    let probs: serde_json::Map<String, Value> = q["criteria"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(|k| (k.clone(), json!(if *k == first { 1.0 } else { 0.0 })))
                        .collect();
                    json!({"type": "choice", "choice": first, "probabilities": probs, "confidence": 1.0})
                },
            );
        }
        (200, json!({"model": req["model"], "answers": answers, "usage": {"input_tokens": 7, "output_tokens": 0}}).to_string())
    }
}

/// Turns the index of root into one of an earlier build, whose entry points had another primary key, with the facts
/// but no entry points: they are there again only once the index is rebuilt.
#[allow(dead_code)]
pub fn age_index(root: &Path) {
    let ddl = include_str!("../../src/store/schema.sql");
    let from = ddl.find("CREATE TABLE entry_points").unwrap();
    let table = &ddl[from..from + ddl[from..].find("STRICT;").unwrap() + "STRICT;".len()];
    let older = table.replace("detail, prov_file)", "detail)");
    assert_ne!(older, table);
    rusqlite::Connection::open(root.join(".skim/skim.db"))
        .unwrap()
        .execute_batch(&format!("DROP TABLE entry_points; {older}"))
        .unwrap();
}
