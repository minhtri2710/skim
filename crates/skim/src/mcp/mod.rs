//! The stdio MCP server (src/mcp/server.ts): ten read tools over one session, served through rmcp. The tool list is the
//! Bun server's own (tools.json, captured from its tools/list), so names, schemas, descriptions and annotations match.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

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
use crate::js::Value;
use crate::nav::deps::deps;
use crate::nav::discover::{DiscoverIn, DiscoverOptions, discover};
use crate::nav::show::show;
use crate::ops::{self, CheckOptions, ExploreDepth, ExploreOptions, Session, SliceMode};
use crate::output::packet::{Packet, Section, Surface, envelope, estimate_tokens, render_text};
use crate::refs::refs::refs;
use crate::review::review::{ReviewMode, review};
use crate::slice::graph::Direction;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::store;
use crate::watch::watch_loop;

const TOOLS_JSON: &str = include_str!("tools.json");

fn log(message: &str) {
    eprintln!("skim mcp: {message}");
}

/// Sections a session remembers having sent; the oldest are forgotten first.
const SENT_CAP: usize = 512;
const REFERENCE: &str = "unchanged since ";

/// Sections of explore and context answers this server sent in full, for answers that ask to reuse them. One server
/// serves one client (stdio), so the memory is that client's alone. It holds facts of one index generation: a refresh
/// that changes facts forgets everything. Only answers that fit their budget uncompacted are remembered, so a
/// reference always points at text the client received whole.
#[derive(Default)]
struct SentSections {
    generation: Option<u64>,
    /// (key, title of the answer that sent it), oldest first.
    sent: Vec<(String, String)>,
}

fn key_of(title: &str, lines: &[String]) -> String {
    format!("{title}\n{}", lines.join("\n"))
}

impl SentSections {
    /// The packet with sections sent before replaced by a reference (with reuse), remembering what goes out in full.
    fn apply(
        &mut self,
        packet: Packet,
        generation: u64,
        reuse: bool,
        budget: Option<usize>,
    ) -> Packet {
        if self.generation != Some(generation) {
            self.sent.clear();
            self.generation = Some(generation);
        }
        let mut reused = 0;
        let sections: Vec<Section> = packet
            .sections
            .iter()
            .map(|s| {
                let first = if reuse && !s.essential {
                    self.sent
                        .iter()
                        .find(|(k, _)| *k == key_of(&s.title, &s.lines))
                        .map(|(_, t)| t.clone())
                } else {
                    None
                };
                match first {
                    Some(first) => {
                        let reference = format!("{REFERENCE}\"{first}\"");
                        if crate::js::utf16_len(&reference)
                            >= crate::js::utf16_len(&s.lines.join("\n"))
                        {
                            return s.clone();
                        }
                        reused += 1;
                        Section {
                            lines: vec![reference],
                            ..s.clone()
                        }
                    }
                    None => s.clone(),
                }
            })
            .collect();
        let out = if reused == 0 {
            packet.clone()
        } else {
            let mut caveats = packet.caveats.clone();
            caveats.push(format!("reuse: {reused} section{} sent earlier in this session only referenced; call without reuse for the full text", if reused == 1 { "" } else { "s" }));
            Packet {
                sections,
                caveats,
                ..packet.clone()
            }
        };
        if budget.is_none_or(|b| estimate_tokens(&render_text(&out, Surface::Mcp, None)) <= b) {
            for s in &out.sections {
                if s.lines.len() == 1 && s.lines[0].starts_with(REFERENCE) {
                    continue;
                }
                let key = key_of(&s.title, &s.lines);
                self.sent.retain(|(k, _)| *k != key);
                self.sent.push((key, packet.title.clone()));
                if self.sent.len() > SENT_CAP {
                    self.sent.remove(0);
                }
            }
        }
        out
    }
}

struct State {
    session: Mutex<Session>,
    sent: Mutex<SentSections>,
}

#[derive(Clone)]
struct Skim {
    state: Arc<State>,
    /// Tool calls run one at a time on a single worker thread, so what a call keeps for the next (compiler projects
    /// per index generation) stays on that thread.
    jobs: std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>,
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
            && (crate::js::utf16_len(s) as u64) < min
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

fn to_serde(v: &Value) -> Json {
    serde_json::from_str(&v.to_json()).expect("the envelope is JSON")
}

/// A tool answer: the rendered packet as text plus the JSON envelope (data, confidence, caveats, Next), both within the budget.
fn answer(packet: &Packet, budget: Option<usize>) -> CallToolResult {
    let mut r = CallToolResult::success(vec![ContentBlock::text(render_text(
        packet,
        Surface::Mcp,
        budget,
    ))]);
    r.is_error = None;
    r.structured_content = Some(to_serde(&envelope(packet, Surface::Mcp, budget)));
    r
}

fn failure(message: &str) -> CallToolResult {
    log(message);
    let mut r = CallToolResult::error(vec![ContentBlock::text(format!("error: {message}"))]);
    r.is_error = Some(true);
    r
}

impl State {
    /// Runs one tool: refreshes the index first, so no tool answers from stale facts.
    fn call(&self, name: &str, a: &Map<String, Json>) -> CallToolResult {
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let budget_arg = n(a, "budget");
        let mut run = || -> Result<(Packet, Option<usize>)> {
            session.refresh()?;
            let session: &Session = &session;
            let reuse_budget = |p: Packet, reuse: bool, budget: Option<usize>| {
                self.sent.lock().unwrap_or_else(|e| e.into_inner()).apply(
                    p,
                    session.generation,
                    reuse,
                    budget,
                )
            };
            Ok(match name {
                "skim_explore" => {
                    let depth = ExploreDepth::parse(&s(a, "depth").unwrap_or_default())
                        .expect("validated enum");
                    let budget = budget_arg.unwrap_or(depth.budget());
                    let p = ops::explore(
                        session,
                        &ExploreOptions {
                            query: s(a, "query"),
                            scope: s(a, "scope").unwrap_or_default(),
                            depth,
                            budget,
                        },
                    )?;
                    (reuse_budget(p, b(a, "reuse"), Some(budget)), Some(budget))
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
                        session.with_nav(|ctx| {
                            discover(
                                ctx,
                                &query,
                                &DiscoverOptions {
                                    within,
                                    regex: b(a, "regex"),
                                    scope: &scope,
                                },
                            )
                        })?,
                        budget_arg,
                    )
                }
                "skim_context" => {
                    let p = ops::context(session, &s(a, "target").unwrap_or_default())?;
                    (reuse_budget(p, b(a, "reuse"), budget_arg), budget_arg)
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
                        hide_rejected: b(a, "hideRejected"),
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
            })
        };
        match run() {
            Ok((packet, budget)) => answer(&packet, budget),
            Err(e) => failure(&e.to_string()),
        }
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
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        let name = request.name.to_string();
        if tool_schema(&name).is_none() {
            let message = format!("MCP error -32602: Tool {name} not found");
            let mut r = CallToolResult::error(vec![ContentBlock::text(message)]);
            r.is_error = Some(true);
            return Ok(r.into());
        }
        let args = match validate(&name, request.arguments) {
            Ok(a) => a,
            Err(message) => {
                log(&message);
                let mut r = CallToolResult::error(vec![ContentBlock::text(message)]);
                r.is_error = Some(true);
                return Ok(r.into());
            }
        };
        let state = self.state.clone();
        let (done, result) = tokio::sync::oneshot::channel();
        self.jobs
            .send(Box::new(move || drop(done.send(state.call(&name, &args)))))
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let result = result
            .await
            .map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(result.into())
    }
}

/// Serves MCP over stdio until the client disconnects. Only protocol messages go to stdout. With watch_ms, a polling
/// watcher keeps the index current between calls and logs to stderr.
pub fn serve_stdio(root: &str, watch_ms: Option<u64>) -> Result<()> {
    let store = store::open(root)?;
    let session = Session::new(root, store)?;
    let state = Arc::new(State {
        session: Mutex::new(session),
        sent: Mutex::new(SentSections::default()),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = watch_ms.map(|ms| {
        let (state, stop, root) = (state.clone(), stop.clone(), root.to_string());
        std::thread::spawn(move || {
            let refresh = || {
                state
                    .session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .refresh()
                    .map_err(|e| e.to_string())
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
        let (jobs, queue) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
        std::thread::spawn(move || queue.into_iter().for_each(|job| job()));
        let service = Skim { state, jobs }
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
    Ok(served?)
}
