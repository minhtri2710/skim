//! The stdio MCP server (src/mcp/server.ts): ten read tools over one session, served through rmcp. The tool list is
//! tools.json: names, descriptions, input schemas and annotations.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt};
use serde_json::{Map, Value as Json};

use crate::error::{Error, Result};
use crate::graph::graph::{GraphFormat, GraphLevel, graph_packet};
use crate::guide::MCP_INSTRUCTIONS;
use crate::nav::contract::contract;
use crate::nav::deps::deps;
use crate::nav::discover::{DiscoverIn, DiscoverOptions, discover};
use crate::nav::show::show;
use crate::nav::surface::surface;
use crate::ops::{self, CheckOptions, ExploreDepth, ExploreOptions, Session, SliceMode};
use crate::refs::refs::refs;
use crate::review::review::{ReviewMode, review};
use crate::scan::conceal::{conceal, conceal_error};
use crate::slice::graph::Direction;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::source::Compiler;
use crate::store;
use crate::watch::watch_loop;
use skim_core::output::packet::{
    Basis, Packet, Section, Surface, envelope, estimate_tokens, obj, render_text,
};

const TOOLS_JSON: &str = include_str!("tools.json");

fn log(message: &str) {
    eprintln!("skim mcp: {message}");
}

/// Sections a session remembers having sent (by hash); the oldest are forgotten first.
const SENT_CAP: usize = 512;
/// Whole answers a session keeps as baselines of a delta; the least recently answered is forgotten first.
const BASELINE_CAP: usize = 16;
/// An answer with more sections is not kept as a baseline, so a baseline's size is bounded too.
const BASELINE_SECTIONS: usize = 64;
const REFERENCE: &str = "unchanged since ";
const DELTA: &str = "Delta since generation ";

/// What a client holds of one whole answer: the request it answered, the index generation, each section by a stable
/// name and the hash of its text, and the content hash of each file it cited.
struct Baseline {
    request: String,
    title: String,
    generation: u64,
    sections: Vec<(String, String, String)>,
    files: Vec<(String, String)>,
}

/// What this server sent its one client (stdio) of explore and context answers, for answers that ask to reuse it.
/// Sections are remembered by hash for one index generation: within it, a section sent before is replaced by a
/// reference. Whole answers are kept per request across generations: a reuse of the same request after the index
/// changed is answered as a delta against the generation the client holds. Only answers that fit their budget
/// uncompacted are remembered, so a reference or a delta always stands on text the client received whole; memory is
/// bounded by SENT_CAP hashes and BASELINE_CAP answers of at most BASELINE_SECTIONS sections.
#[derive(Default)]
struct SentSections {
    generation: Option<u64>,
    /// (hash of the section, title of the answer that sent it), oldest first.
    sent: Vec<(String, String)>,
    /// Least recently answered first.
    baselines: Vec<Baseline>,
}

fn key_of(s: &Section) -> String {
    skim_core::model::sha256(&format!("{}\n{}", s.title, s.lines.join("\n")))
}

/// A section's name across generations: its title without the numbers an edit moves, those after "(", ":", "-" or
/// "," (counts, line ranges), keeping those of names and paths.
fn stable_name(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut dropping = false;
    for c in title.chars() {
        dropping = c.is_ascii_digit() && (dropping || out.ends_with(['(', ':', '-', ',']));
        if !dropping {
            out.push(c);
        }
    }
    out
}

fn source_hash(b: &Basis) -> &str {
    match b {
        Basis::Indexed { source_hash, .. } | Basis::Read { source_hash } => source_hash,
    }
}

/// The request an answer answers, hashed: the tool and its arguments, without reuse and budget.
fn request_of(name: &str, a: &Map<String, Json>) -> String {
    let mut args: Vec<(&String, &Json)> = a
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "reuse" | "budget"))
        .collect();
    args.sort_by(|x, y| x.0.cmp(y.0));
    skim_core::model::sha256(&format!(
        "{name}\n{}",
        serde_json::to_string(&args).expect("arguments are JSON")
    ))
}

/// What changed between a baseline and the answer of now, as the client must read it.
struct Delta {
    unchanged: Vec<String>,
    changed: Vec<String>,
    added: Vec<String>,
    removed: Vec<String>,
    /// (file, what became of it)
    invalidated: Vec<(String, &'static str)>,
}

impl Delta {
    fn of(base: &Baseline, packet: &Packet, indexed: &dyn Fn(&str) -> Option<String>) -> Delta {
        let mut d = Delta {
            unchanged: vec![],
            changed: vec![],
            added: vec![],
            removed: vec![],
            invalidated: vec![],
        };
        let names: Vec<String> = packet
            .sections
            .iter()
            .map(|s| stable_name(&s.title))
            .collect();
        for (s, name) in packet.sections.iter().zip(&names) {
            let key = key_of(s);
            if base.sections.iter().any(|(_, k, _)| *k == key) {
                d.unchanged.push(s.title.clone());
            } else if base.sections.iter().any(|(n, _, _)| n == name) {
                d.changed.push(s.title.clone());
            } else {
                d.added.push(s.title.clone());
            }
        }
        for (name, key, title) in &base.sections {
            if !names.contains(name) && !packet.sections.iter().any(|s| key_of(s) == *key) {
                d.removed.push(title.clone());
            }
        }
        let cited_now = |file: &str| {
            packet
                .sections
                .iter()
                .flat_map(|s| &s.citations)
                .find(|c| c.file == file)
                .map(|c| source_hash(&c.basis).to_string())
        };
        for (file, hash) in &base.files {
            match cited_now(file).or_else(|| indexed(file)) {
                Some(now) if now == *hash => {}
                Some(_) => d.invalidated.push((file.clone(), "changed")),
                None => d.invalidated.push((file.clone(), "gone")),
            }
        }
        d
    }

    fn section(&self, base: &Baseline, generation: u64) -> Section {
        let list = |v: &[String]| v.join("; ");
        let mut lines = vec![format!(
            "base: \"{}\" at generation {} -> generation {generation}; sections not listed as unchanged replace what it said",
            base.title, base.generation
        )];
        for (label, v) in [
            ("unchanged", &self.unchanged),
            ("changed (sent again)", &self.changed),
            ("added", &self.added),
            ("removed (no longer holds)", &self.removed),
        ] {
            if !v.is_empty() {
                lines.push(format!("{label}: {}", list(v)));
            }
        }
        for (file, what) in &self.invalidated {
            lines.push(match *what {
                "changed" => format!(
                    "invalidated: {file} changed since generation {}: of the lines cited from it then, only those in sections unchanged still hold",
                    base.generation
                ),
                _ => format!(
                    "invalidated: {file} is not in the index now (deleted, renamed or never indexed): nothing cited from it at generation {} holds",
                    base.generation
                ),
            });
        }
        let n = lines.len();
        Section {
            title: format!("{DELTA}{}", base.generation),
            lines,
            priority: 20,
            essential: true,
            ..Section::default()
        }
        .require(0..n)
    }

    fn data(&self, base: &Baseline, generation: u64) -> skim_core::js::Value {
        use skim_core::js::Value;
        let strs = |v: &[String]| Value::Array(v.iter().cloned().map(Value::String).collect());
        obj(vec![
            ("base", Value::Number(base.generation as f64)),
            ("current", Value::Number(generation as f64)),
            ("answer", Value::str(base.title.clone())),
            ("unchanged", strs(&self.unchanged)),
            ("changed", strs(&self.changed)),
            ("added", strs(&self.added)),
            ("removed", strs(&self.removed)),
            (
                "invalidated",
                Value::Array(
                    self.invalidated
                        .iter()
                        .map(|(f, w)| {
                            obj(vec![
                                ("file", Value::str(f.clone())),
                                ("now", Value::str(*w)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

impl SentSections {
    /// The packet answering request, with sections the client holds unchanged replaced by a reference when reuse:
    /// within one generation any section sent before; across generations those of the client's whole answer to the
    /// same request, with a delta section saying what changed. Remembers what goes out whole. An answer of an older
    /// generation than the last goes out as it is and is not remembered.
    fn apply(
        &mut self,
        request: &str,
        packet: Packet,
        generation: u64,
        reuse: bool,
        budget: Option<usize>,
        indexed: &dyn Fn(&str) -> Option<String>,
    ) -> Packet {
        // a slow reader of an older snapshot: the client may hold newer text, which this answer must neither replace
        // in the memory nor state a delta against
        if self.generation > Some(generation) {
            return packet;
        }
        if self.generation != Some(generation) {
            self.sent.clear();
            self.generation = Some(generation);
        }
        let base = self
            .baselines
            .iter()
            .position(|b| b.request == request)
            .map(|i| self.baselines.remove(i))
            .filter(|_| reuse);
        let delta = base
            .as_ref()
            .filter(|b| b.generation != generation)
            .map(|b| (b, Delta::of(b, &packet, indexed)));
        let held = |key: &str| {
            base.as_ref()
                .and_then(|b| {
                    b.sections
                        .iter()
                        .any(|(_, k, _)| k == key)
                        .then(|| b.title.clone())
                })
                // a new generation cleared what was sent: only the client's answer to this request is held then
                .or_else(|| {
                    self.sent
                        .iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, t)| t.clone())
                })
        };
        let mut reused = 0;
        let mut sections: Vec<Section> = packet
            .sections
            .iter()
            .map(|s| {
                let first = if reuse && !s.essential {
                    held(&key_of(s))
                } else {
                    None
                };
                match first {
                    Some(first) => {
                        let reference = format!("{REFERENCE}\"{first}\"");
                        if skim_core::js::utf16_len(&reference)
                            >= skim_core::js::utf16_len(&s.lines.join("\n"))
                        {
                            return s.clone();
                        }
                        reused += 1;
                        // the reference stands for every line: it keeps their data and is required if one was
                        Section {
                            lines: vec![reference],
                            required: if s.required.is_empty() {
                                vec![]
                            } else {
                                vec![0]
                            },
                            preferred: vec![],
                            items: s.items.iter().map(|(_, i)| (Some(0), i.clone())).collect(),
                            ..s.clone()
                        }
                    }
                    None => s.clone(),
                }
            })
            .collect();
        let mut out = packet.clone();
        if let Some((b, d)) = &delta {
            sections.insert(0, d.section(b, generation));
            if let skim_core::js::Value::Object(o) = &mut out.data {
                o.insert("delta".into(), d.data(b, generation));
            }
        }
        if reused > 0 {
            out.caveats.push(format!("reuse: {reused} section{} sent earlier in this session only referenced; call without reuse for the full text", if reused == 1 { "" } else { "s" }));
        }
        out.sections = sections;
        let whole = |b: usize| {
            estimate_tokens(&render_text(&out, Surface::Mcp, None)) <= b
                && estimate_tokens(
                    &serde_json::to_string(&envelope(&out, Surface::Mcp, None))
                        .expect("packet is JSON"),
                ) <= b
        };
        if budget.is_none_or(whole) {
            self.remember(request, &packet, generation);
        }
        out
    }

    /// Remembers a packet the client received whole: its sections for this generation and the packet as the baseline
    /// of its request.
    fn remember(&mut self, request: &str, packet: &Packet, generation: u64) {
        for s in &packet.sections {
            let key = key_of(s);
            self.sent.retain(|(k, _)| *k != key);
            self.sent.push((key, packet.title.clone()));
            if self.sent.len() > SENT_CAP {
                self.sent.remove(0);
            }
        }
        self.baselines.retain(|b| b.request != request);
        if packet.sections.len() > BASELINE_SECTIONS {
            return;
        }
        let mut files: Vec<(String, String)> = Vec::new();
        for c in packet.sections.iter().flat_map(|s| &s.citations) {
            if !files.iter().any(|(f, _)| *f == c.file) {
                files.push((c.file.clone(), source_hash(&c.basis).to_string()));
            }
        }
        self.baselines.push(Baseline {
            request: request.to_string(),
            title: packet.title.clone(),
            generation,
            sections: packet
                .sections
                .iter()
                .map(|s| (stable_name(&s.title), key_of(s), s.title.clone()))
                .collect(),
            files,
        });
        if self.baselines.len() > BASELINE_CAP {
            self.baselines.remove(0);
        }
    }

    /// Forgets the client's answer to request, when asking it again failed: what it held no longer stands. The title
    /// and generation of that answer.
    fn forget(&mut self, request: &str) -> Option<(String, u64)> {
        let i = self.baselines.iter().position(|b| b.request == request)?;
        let b = self.baselines.remove(i);
        Some((b.title, b.generation))
    }
}

/// What one worker thread owns: its session over its own connection to the index, and the compiler projects it keeps
/// between requests. The compiler's objects are not Send, so they never leave the thread; requests come to the
/// worker as closures.
struct Worker {
    root: String,
    session: Option<Session>,
    compiler: Compiler,
}

impl Worker {
    /// Drops what the worker keeps for the next request: compiler projects and whole-table reads.
    fn release(&self) {
        self.compiler.clear();
        if let Some(session) = &self.session {
            session.store.release_caches();
        }
    }
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// A job on a lane, and whether a client asked for it: only requests keep the worker from going idle, so the watcher's
/// refreshes never keep what requests left behind.
struct Queued {
    job: Job,
    request: bool,
}

/// Quiet time after which a worker drops what it keeps for the next request.
const IDLE: Duration = Duration::from_secs(30);
/// Workers that answer reads beside the writer.
const READERS: usize = 2;
/// Requests a lane holds at once, the running one included; a request beyond it waits for a place (writer) or goes
/// to the writer (readers).
const LANE_CAPACITY: usize = 4;

struct Lane {
    jobs: SyncSender<Queued>,
    /// One permit per request the lane holds, the running one included: admitted work is bounded by it.
    room: Arc<Semaphore>,
}

impl Lane {
    fn spawn(
        name: &str,
        idle: Duration,
        make: impl FnOnce() -> Worker + Send + 'static,
    ) -> (Lane, JoinHandle<()>) {
        let (jobs, queue) = sync_channel::<Queued>(LANE_CAPACITY);
        let handle = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || run_worker(make(), &queue, idle))
            .expect("a worker thread");
        (
            Lane {
                jobs,
                room: Arc::new(Semaphore::new(LANE_CAPACITY)),
            },
            handle,
        )
    }

    fn free(&self) -> usize {
        self.room.available_permits()
    }

    /// A place on the lane now, if there is one.
    fn try_admit(&self) -> Option<OwnedSemaphorePermit> {
        self.room.clone().try_acquire_owned().ok()
    }

    /// A place on the lane, waiting for one: requests beyond the capacity wait here holding only their arguments,
    /// and a request cancelled while waiting drops out of the line when its future is dropped.
    async fn admit(&self) -> OwnedSemaphorePermit {
        self.room
            .clone()
            .acquire_owned()
            .await
            .expect("the room is never closed")
    }

    /// Queues a request under a place taken with admit; the place is given back when the job ends, however it ends.
    fn send(&self, place: OwnedSemaphorePermit, job: Job) {
        self.queue(place, job, true);
    }

    /// Like send, for work no client asked for (the watcher's refresh).
    fn send_background(&self, place: OwnedSemaphorePermit, job: Job) {
        self.queue(place, job, false);
    }

    fn queue(&self, place: OwnedSemaphorePermit, job: Job, request: bool) {
        self.jobs
            .try_send(Queued {
                job: Box::new(move |w| {
                    job(w);
                    drop(place);
                }),
                request,
            })
            .expect("a lane queues as many jobs as it has places");
    }
}

/// Runs jobs until the lane is closed. A panicking job costs that request only: the connection is cleaned and the
/// worker goes on. With no request for idle, it releases what it keeps; a background job (the watcher's refresh)
/// neither postpones that nor keeps what it loads once it has happened.
fn run_worker(mut worker: Worker, queue: &Receiver<Queued>, idle: Duration) {
    let mut last_request = Instant::now();
    let mut released = false;
    loop {
        let wait = if released {
            idle
        } else {
            idle.saturating_sub(last_request.elapsed())
        };
        match queue.recv_timeout(wait) {
            Ok(Queued { job, request }) => {
                if request {
                    last_request = Instant::now();
                    released = false;
                }
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut worker)))
                    .is_err()
                {
                    log("a request panicked; the worker goes on");
                    worker.release();
                    if let Some(session) = &worker.session {
                        session.store.abandon_transaction();
                    }
                }
                if released {
                    worker.release();
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if !released && last_request.elapsed() >= idle {
            worker.release();
            released = true;
        }
    }
}

/// The writer, which refreshes the index and may write (checks store their findings), and readers that answer from a
/// read snapshot of an index that is already current, so a long analysis on the writer never holds them up.
struct Pool {
    writer: Lane,
    readers: Vec<Lane>,
    handles: Vec<JoinHandle<()>>,
}

impl Pool {
    fn start(root: &str, writer: Session, idle: Duration, readers: usize) -> Pool {
        let mut handles = Vec::new();
        let own = root.to_string();
        let (writer, h) = Lane::spawn("skim-writer", idle, move || Worker {
            root: own,
            session: Some(writer),
            compiler: Compiler::default(),
        });
        handles.push(h);
        let mut lanes = Vec::new();
        for i in 0..readers {
            let own = root.to_string();
            let (lane, h) = Lane::spawn(&format!("skim-reader-{i}"), idle, move || Worker {
                root: own,
                session: None,
                compiler: Compiler::default(),
            });
            lanes.push(lane);
            handles.push(h);
        }
        Pool {
            writer,
            readers: lanes,
            handles,
        }
    }

    /// The reader with the fewest requests, when one has room.
    fn reader(&self) -> Option<&Lane> {
        self.readers
            .iter()
            .max_by_key(|l| l.free())
            .filter(|l| l.free() > 0)
    }

    /// Closes the lanes and waits for the workers to finish what they hold.
    fn close(self) {
        drop(self.writer);
        drop(self.readers);
        for h in self.handles {
            let _ = h.join();
        }
    }
}

/// A reader's session over a read-only connection to the index; None until the index file exists and loads.
fn reader_session(root: &str) -> Option<Session> {
    let path = crate::npath::join(&[root, store::SKIM_DIR, "skim.db"]);
    let store = store::open_readonly(&path).ok()??;
    Session::new(root, store).ok()
}

/// How a request ended on its lane.
enum Outcome {
    Answer(CallToolResult),
    /// The index is not current for the reader's snapshot: the writer must refresh it first.
    Stale,
    Cancelled,
}

struct State {
    sent: Mutex<SentSections>,
}

#[derive(Clone)]
struct Skim {
    root: Arc<str>,
    state: Arc<State>,
    pool: Arc<Pool>,
}

fn tools() -> &'static Vec<Tool> {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS.get_or_init(|| serde_json::from_str(TOOLS_JSON).expect("tools.json lists the tools"))
}

fn tool_schema(name: &str) -> Option<&'static Map<String, Json>> {
    tools()
        .iter()
        .find(|t| t.name == name)
        .map(|t| &*t.input_schema)
}

fn json_type(v: &Json) -> &'static str {
    match v {
        Json::Null => "null",
        Json::Bool(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    }
}

/// Checks the arguments against the tool's input schema the way the TypeScript server's zod schemas do: defaults are
/// filled, unknown keys dropped, every violation reported as "<problem> at <name>".
fn validate(
    name: &str,
    args: Option<Map<String, Json>>,
) -> std::result::Result<Map<String, Json>, String> {
    let schema = tool_schema(name).expect("a listed tool");
    let props = schema
        .get("properties")
        .and_then(Json::as_object)
        .cloned()
        .unwrap_or_default();
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Json::as_array)
        .map(|r| r.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    let args = args.unwrap_or_default();
    let mut out = Map::new();
    let mut problems: Vec<String> = Vec::new();
    for (key, prop) in &props {
        let given = args.get(key);
        let want = prop.get("type").and_then(Json::as_str).unwrap_or("string");
        let Some(v) = given else {
            if let Some(d) = prop.get("default") {
                out.insert(key.clone(), d.clone());
            } else if required.contains(&key.as_str()) {
                problems.push(format!(
                    "Invalid input: expected {want}, received undefined at {key}"
                ));
            }
            continue;
        };
        let type_ok = match want {
            "integer" => v.as_f64().is_some_and(|n| n.fract() == 0.0),
            "number" => v.is_number(),
            "string" => v.is_string(),
            "boolean" => v.is_boolean(),
            _ => true,
        };
        if !type_ok {
            let expected = if want == "integer" && v.is_number() {
                "int"
            } else if want == "integer" {
                "number"
            } else {
                want
            };
            problems.push(format!(
                "Invalid input: expected {expected}, received {} at {key}",
                json_type(v)
            ));
            continue;
        }
        if let Some(options) = prop.get("enum").and_then(Json::as_array)
            && !options.contains(v)
        {
            problems.push(format!(
                "Invalid option: expected one of {} at {key}",
                options
                    .iter()
                    .map(|o| format!("\"{}\"", o.as_str().unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .join("|")
            ));
            continue;
        }
        if let (Some(min), Some(s)) = (prop.get("minLength").and_then(Json::as_u64), v.as_str())
            && (skim_core::js::utf16_len(s) as u64) < min
        {
            problems.push(format!(
                "Too small: expected string to have >={min} characters at {key}"
            ));
            continue;
        }
        if let Some(n) = v.as_f64() {
            if let Some(min) = prop.get("minimum").and_then(Json::as_f64)
                && n < min
            {
                problems.push(format!("Too small: expected number to be >={min} at {key}"));
                continue;
            }
            if let Some(max) = prop.get("maximum").and_then(Json::as_f64)
                && n > max
            {
                problems.push(format!("Too big: expected number to be <={max} at {key}"));
                continue;
            }
        }
        out.insert(key.clone(), v.clone());
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(format!(
            "MCP error -32602: Input validation error: Invalid arguments for tool {name}: {}",
            problems.join(", ")
        ))
    }
}

fn s(a: &Map<String, Json>, k: &str) -> Option<String> {
    a.get(k).and_then(Json::as_str).map(str::to_string)
}

fn b(a: &Map<String, Json>, k: &str) -> bool {
    a.get(k).and_then(Json::as_bool).unwrap_or(false)
}

fn n(a: &Map<String, Json>, k: &str) -> Option<usize> {
    a.get(k).and_then(Json::as_f64).map(|v| v as usize)
}

fn need<T>(value: Option<T>, what: &str) -> Result<T> {
    value.ok_or_else(|| Error::Target(what.to_string()))
}

/// A tool answer: the rendered packet as text plus the JSON envelope (data, confidence, caveats, Next), both within the budget.
fn answer(packet: &Packet, budget: Option<usize>) -> CallToolResult {
    let mut r = CallToolResult::success(vec![ContentBlock::text(render_text(
        packet,
        Surface::Mcp,
        budget,
    ))]);
    r.is_error = None;
    r.structured_content =
        Some(serde_json::to_value(envelope(packet, Surface::Mcp, budget)).expect("packet is JSON"));
    r
}

fn failure(message: &str) -> CallToolResult {
    log(message);
    let mut r = CallToolResult::error(vec![ContentBlock::text(format!("error: {message}"))]);
    r.is_error = Some(true);
    r
}

/// The tools that only read the index, which a reader may answer. The others (review, check, audit) store findings.
fn reads_only(name: &str) -> bool {
    !matches!(name, "skim_review" | "skim_check" | "skim_audit")
}

impl State {
    /// Runs one tool over a session whose index is current: no tool answers from stale facts. Err(Stale) when source
    /// text it would show is not the text of the index (it changed after the refresh).
    fn run(
        &self,
        name: &str,
        a: &Map<String, Json>,
        session: &Session,
        compiler: &Compiler,
    ) -> Result<CallToolResult> {
        let budget_arg = n(a, "budget");
        let run = || -> Result<(Packet, Option<usize>)> {
            let (packet, budget) = match name {
                "skim_explore" => {
                    let depth = ExploreDepth::parse(&s(a, "depth").unwrap_or_default())
                        .expect("validated enum");
                    let budget = budget_arg.unwrap_or(depth.budget());
                    let p = ops::explore(
                        session,
                        compiler,
                        &ExploreOptions {
                            query: s(a, "query"),
                            scope: s(a, "scope").unwrap_or_default(),
                            depth,
                            budget,
                        },
                    )?;
                    (p, Some(budget))
                }
                "skim_discover" => {
                    let within = match s(a, "in").as_deref() {
                        Some("code") => DiscoverIn::Code,
                        Some("comments") => DiscoverIn::Comments,
                        Some("strings") => DiscoverIn::Strings,
                        _ => DiscoverIn::All,
                    };
                    let scope = s(a, "scope").unwrap_or_default();
                    let query = s(a, "query").unwrap_or_default();
                    (
                        session
                            .with_nav(|ctx| {
                                discover(
                                    ctx,
                                    &query,
                                    &DiscoverOptions {
                                        within,
                                        regex: b(a, "regex"),
                                        scope: &scope,
                                        embed: None,
                                    },
                                )
                            })?
                            .packet,
                        budget_arg,
                    )
                }
                "skim_context" => {
                    let target = s(a, "target").unwrap_or_default();
                    let p = if b(a, "brief") {
                        ops::brief(session, compiler, &target)?
                    } else {
                        ops::context(session, compiler, &target)?
                    };
                    (p, budget_arg)
                }
                "skim_show" => (
                    session.with_nav(|ctx| show(ctx, &s(a, "targets").unwrap_or_default()))?,
                    budget_arg,
                ),
                "skim_refs" => (
                    session.with_nav(|ctx| {
                        refs(
                            ctx,
                            &s(a, "target").unwrap_or_default(),
                            &s(a, "kind").unwrap_or_default(),
                        )
                    })?,
                    budget_arg,
                ),
                "skim_trace" => {
                    let mode = s(a, "mode").unwrap_or_default();
                    let target = s(a, "target");
                    let p = match mode.as_str() {
                        "callers" | "callees" => {
                            let direction = if mode == "callers" {
                                Direction::Callers
                            } else {
                                Direction::Callees
                            };
                            ops::neighbors(
                                session,
                                &need(target, &format!("mode={mode} needs a target"))?,
                                direction,
                                n(a, "depth").unwrap_or(1),
                            )?
                        }
                        "path" => {
                            ops::call_path(
                                session,
                                &need(target, "mode=path needs a target (the start)")?,
                                &need(s(a, "to"), "mode=path needs to (the target to reach)")?,
                                n(a, "depth").unwrap_or(DEFAULT_DEPTH),
                            )?
                            .0
                        }
                        "deps" => {
                            let file = need(target, "mode=deps needs a target (a file)")?;
                            session.with_nav(|ctx| deps(ctx, &file))?
                        }
                        "contract" => {
                            let t = need(target, "mode=contract needs a target (a symbol)")?;
                            session.with_nav(|ctx| contract(ctx, &t))?
                        }
                        "surface" => session
                            .with_nav(|ctx| surface(ctx, target.as_deref().unwrap_or_default()))?,
                        _ => {
                            let level = GraphLevel::parse(&s(a, "level").unwrap_or_default())
                                .expect("validated enum");
                            let format = GraphFormat::parse(&s(a, "format").unwrap_or_default())
                                .expect("validated enum");
                            session.with_nav(|ctx| {
                                graph_packet(
                                    ctx,
                                    level,
                                    target.as_deref(),
                                    n(a, "depth").unwrap_or(2),
                                    format,
                                )
                            })?
                        }
                    };
                    (p, budget_arg)
                }
                "skim_slice" => {
                    let mode = SliceMode::parse(&s(a, "mode").unwrap_or_default())
                        .expect("validated enum");
                    (
                        ops::slice(
                            session,
                            compiler,
                            &s(a, "target").unwrap_or_default(),
                            mode,
                            n(a, "depth").unwrap_or(DEFAULT_DEPTH),
                            b(a, "effects"),
                        )?,
                        budget_arg,
                    )
                }
                "skim_review" => {
                    let (base, head) = (s(a, "base"), s(a, "head"));
                    let mode = s(a, "mode");
                    let p = if base.is_none() && head.is_none() {
                        review(
                            session,
                            ReviewMode::parse(mode.as_deref().unwrap_or("worktree"))
                                .expect("validated enum"),
                        )?
                        .packet
                    } else {
                        if mode.is_some() {
                            return Err(Error::Target(
                                "give mode, or base/head for a blast radius, not both".into(),
                            ));
                        }
                        ops::blast(session, base.as_deref(), head.as_deref())?.0
                    };
                    (p, budget_arg)
                }
                "skim_check" => {
                    let opts = CheckOptions {
                        system1: None,
                        all: b(a, "all"),
                        rule: s(a, "rule"),
                        new_since: s(a, "newSince"),
                        owner: s(a, "owner"),
                        min_risk: n(a, "minRisk").unwrap_or(0) as i64,
                    };
                    (ops::check(session, &opts)?.packet, budget_arg)
                }
                "skim_audit" => (ops::audit(session, b(a, "refresh"))?.packet, budget_arg),
                other => unreachable!("tool {other} is listed but not handled"),
            };
            // before the reuse store and the budget, so neither holds nor cuts a value
            let mut packet = conceal(session, packet)?;
            if matches!(name, "skim_explore" | "skim_context") {
                let indexed = |file: &str| {
                    session
                        .store
                        .get_file(file)
                        .ok()
                        .flatten()
                        .map(|f| f.content_hash)
                };
                packet = self.sent.lock().unwrap_or_else(|e| e.into_inner()).apply(
                    &request_of(name, a),
                    packet,
                    session.generation(),
                    b(a, "reuse"),
                    budget,
                    &indexed,
                );
            }
            Ok((packet, budget))
        };
        match run() {
            Ok((packet, budget)) => Ok(answer(&packet, budget)),
            Err(e @ Error::Stale(_)) => Err(e),
            // the writer replaces the index and answers again
            Err(e) if store::reports_damage(&e.to_string()) => Err(e),
            Err(e) => {
                let mut message = conceal_error(session, e).to_string();
                if matches!(name, "skim_explore" | "skim_context")
                    && let Some((title, generation)) = self
                        .sent
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .forget(&request_of(name, a))
                    && b(a, "reuse")
                {
                    message.push_str(&format!(
                        "\ninvalidated: the earlier answer \"{title}\" (generation {generation}) no longer holds: nothing cited in it is confirmed"
                    ));
                }
                Ok(failure(&message))
            }
        }
    }

    /// A read tool on a reader: answered from one read snapshot when the index and the source text it shows are
    /// current in it, else Stale.
    fn read(&self, name: &str, a: &Map<String, Json>, w: &mut Worker) -> Outcome {
        if w.session.is_none() {
            w.session = reader_session(&w.root);
        }
        let Some(session) = w.session.as_mut() else {
            return Outcome::Stale;
        };
        match session.read_current(|s| self.run(name, a, s, &w.compiler)) {
            Ok(Some(answer)) => Outcome::Answer(answer),
            Ok(None) | Err(Error::Stale(_)) => Outcome::Stale,
            Err(e) if store::reports_damage(&e.to_string()) => {
                w.session = None;
                Outcome::Stale
            }
            Err(e) => Outcome::Answer(failure(&e.to_string())),
        }
    }

    /// Any tool on the writer: refreshes the index (the one writer of the server), then answers; a read tool from one
    /// read snapshot, refreshed and answered again once when the source text it shows changed after the refresh.
    fn write(&self, name: &str, a: &Map<String, Json>, w: &mut Worker) -> CallToolResult {
        let compiler = &w.compiler;
        let session = w.session.as_mut().expect("the writer has its session");
        session.begin_request();
        // an audit may have fetched and stored advisories when it meets the damage
        session
            .mending(
                || name != "skim_audit",
                |session| {
                    let mut last = None;
                    for _ in 0..2 {
                        session.refresh()?;
                        let s: &Session = session;
                        let r = if reads_only(name) {
                            s.store.transaction(|| self.run(name, a, s, compiler))
                        } else {
                            self.run(name, a, s, compiler)
                        };
                        match r {
                            Ok(answer) => return Ok(answer),
                            Err(e) if store::reports_damage(&e.to_string()) => return Err(e),
                            Err(e) => last = Some(e),
                        }
                    }
                    Err(last.expect("an attempt failed"))
                },
            )
            .unwrap_or_else(|e| failure(&e.to_string()))
    }
}

impl ServerHandler for Skim {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_server_info(Implementation::new("skim", env!("CARGO_PKG_VERSION")))
        .with_instructions(MCP_INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(tools().clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        let started = Instant::now();
        let tool = tools()
            .iter()
            .find(|t| t.name == *request.name)
            .map_or("other", |t| &*t.name);
        let result = self.call(request, context).await;
        if let Ok(r) = &result {
            record_call(&self.root, tool, r, started.elapsed());
        }
        Ok(result?.into())
    }
}

/// Records a tool call in the user's telemetry when they opted in: the tool name, whether it failed, how long it took
/// and the token estimate of its text, never its arguments or answer. Recording never changes the answer.
fn record_call(root: &str, tool: &'static str, r: &CallToolResult, took: Duration) {
    let failed = r.is_error == Some(true);
    let tokens: usize = r
        .content
        .iter()
        .filter_map(|c| c.as_text())
        .map(|t| estimate_tokens(&t.text))
        .sum();
    let event = crate::telemetry::Event {
        surface: crate::telemetry::Surface::Mcp,
        command: tool,
        outcome: if failed {
            crate::telemetry::Outcome::Error
        } else {
            crate::telemetry::Outcome::Ok
        },
        exit: i32::from(failed),
        duration_ms: took.as_millis() as u64,
        tokens: tokens as u64,
    };
    let _ = crate::telemetry::record(
        crate::telemetry::dir().as_deref(),
        root,
        &event,
        crate::telemetry::now_ms(),
    );
}

impl Skim {
    async fn call(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResult, McpError> {
        let name = request.name.to_string();
        if tool_schema(&name).is_none() {
            let message = format!("MCP error -32602: Tool {name} not found");
            let mut r = CallToolResult::error(vec![ContentBlock::text(message)]);
            r.is_error = Some(true);
            return Ok(r);
        }
        let args = match validate(&name, request.arguments) {
            Ok(a) => a,
            Err(message) => {
                log(&message);
                let mut r = CallToolResult::error(vec![ContentBlock::text(message)]);
                r.is_error = Some(true);
                return Ok(r);
            }
        };
        let internal = |e: &dyn std::fmt::Display| McpError::internal_error(e.to_string(), None);
        if reads_only(&name)
            && let Some(lane) = self.pool.reader()
            && let Some(place) = lane.try_admit()
        {
            let (done, result) = tokio::sync::oneshot::channel();
            let (state, tool, a, ct) = (
                self.state.clone(),
                name.clone(),
                args.clone(),
                context.ct.clone(),
            );
            lane.send(
                place,
                Box::new(move |w| {
                    let outcome = if ct.is_cancelled() {
                        Outcome::Cancelled
                    } else {
                        state.read(&tool, &a, w)
                    };
                    drop(done.send(outcome));
                }),
            );
            match result.await.map_err(|e| internal(&e))? {
                Outcome::Answer(r) => return Ok(r),
                Outcome::Cancelled => return Ok(failure("cancelled")),
                Outcome::Stale => {}
            }
        }
        let place = self.pool.writer.admit().await;
        let (done, result) = tokio::sync::oneshot::channel();
        let (state, ct) = (self.state.clone(), context.ct.clone());
        self.pool.writer.send(
            place,
            Box::new(move |w| {
                let answer = if ct.is_cancelled() {
                    failure("cancelled")
                } else {
                    state.write(&name, &args, w)
                };
                drop(done.send(answer));
            }),
        );
        result.await.map_err(|e| internal(&e))
    }
}

/// Serves MCP over stdio until the client disconnects. Only protocol messages go to stdout. With watch_ms, a watcher
/// keeps the index warm between calls (file system events, reconciling every watch_ms) and logs to stderr.
pub fn serve_stdio(root: &str, watch_ms: Option<u64>) -> Result<()> {
    let session = Session::open(root)?;
    let pool = Arc::new(Pool::start(root, session, IDLE, READERS));
    let state = Arc::new(State {
        sent: Mutex::new(SentSections::default()),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = watch_ms.map(|ms| {
        let (pool, stop, root) = (pool.clone(), stop.clone(), root.to_string());
        std::thread::spawn(move || {
            // the refresh is a job of the writer lane, so it never runs beside a request of the writer
            let refresh = || {
                let (done, result) = std::sync::mpsc::channel();
                let Some(place) = pool.writer.try_admit() else {
                    return Err("the server is busy".to_string());
                };
                pool.writer.send_background(
                    place,
                    Box::new(move |w| {
                        let session = w.session.as_mut().expect("the writer has its session");
                        session.begin_request();
                        let r = session.mending(|| true, |s| s.refresh());
                        drop(done.send(r.map_err(|e| e.to_string())));
                    }),
                );
                result
                    .recv()
                    .unwrap_or_else(|_| Err("the refresh was dropped".to_string()))
            };
            watch_loop(
                &root,
                ms,
                &|| stop.load(Ordering::SeqCst),
                refresh,
                &|line| log(&format!("watch: {line}")),
            );
        })
    });
    let served = runtime.block_on(async {
        log(&format!("serving {root}"));
        let service = Skim {
            root: root.into(),
            state,
            pool: pool.clone(),
        }
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| e.to_string())?;
        service
            .waiting()
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    });
    stop.store(true, Ordering::SeqCst);
    if let Some(w) = watcher {
        let _ = w.join();
    }
    // the service is gone, so this is the last handle: closing the lanes lets each worker finish and exit
    if let Ok(pool) = Arc::try_unwrap(pool) {
        pool.close();
    }
    Ok(served?)
}

#[cfg(test)]
mod tests;
