//! The skim command line: argument parsing, every command, formats and exit codes.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};
use crate::graph::graph::{GraphFormat, GraphLevel, build_graph, graph_packet, render_graph};
use crate::install::{
    BACKUP_SUFFIX, InstallOptions, apply_changes, describe_changes, plan_changes, server_command,
    targets::TARGETS,
};
use crate::js::{self, Value};
use crate::nav::compare::compare;
use crate::nav::deps::deps;
use crate::nav::discover::{DiscoverIn, DiscoverOptions, discover};
use crate::nav::map::{DEFAULT_MAP_BUDGET, repo_map};
use crate::nav::outline::outline;
use crate::nav::overview::overview;
use crate::nav::show::show;
use crate::npath;
use crate::ops::{self, CheckOptions, ExploreDepth, ExploreOptions, Session, SliceMode};
use crate::output::markdown::render_markdown;
use crate::output::packet::{Packet, Surface, envelope, render_text};
use crate::refs::refs::{is_ref_filter, refs};
use crate::report::{data::report_data, render::render_report};
use crate::review::ci::{CiOptions, ci};
use crate::review::review::{ReviewMode, review};
use crate::rules::sarif::{SarifFinding, to_sarif};
use crate::slice::graph::Direction;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::store::{self, SKIM_DIR};
use crate::usage::USAGE;
use crate::watch::{DEFAULT_INTERVAL_MS, MIN_INTERVAL_MS, watch_loop};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const COMMANDS: &[&str] = &[
    "index",
    "explore",
    "query",
    "slice",
    "context",
    "refs",
    "outline",
    "show",
    "discover",
    "deps",
    "overview",
    "map",
    "compare",
    "graph",
    "blast",
    "review",
    "check",
    "triage",
    "audit",
    "ci",
    "report",
    "export",
    "watch",
    "mcp",
    "install",
    "uninstall",
    "guide",
];

const VALUE_FLAGS: &[&str] = &[
    "root",
    "base",
    "head",
    "format",
    "rule",
    "limit",
    "depth",
    "budget",
    "in",
    "scope",
    "new-since",
    "sarif",
    "level",
    "focus",
    "owner",
    "min-risk",
    "note",
    "by",
    "interval",
    "target",
    "out",
    "kind",
];

fn usage<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Usage(message.into()))
}

enum Flag {
    On,
    Value(String),
}

struct Args {
    command: Option<String>,
    positionals: Vec<String>,
    flags: HashMap<String, Flag>,
    root: String,
    json: bool,
}

impl Args {
    fn has(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }

    fn string(&self, name: &str) -> Result<Option<String>> {
        match self.flags.get(name) {
            None => Ok(None),
            Some(Flag::On) => usage(format!("--{name} requires a value")),
            Some(Flag::Value(v)) => Ok(Some(v.clone())),
        }
    }

    fn int(&self, name: &str, fallback: usize) -> Result<usize> {
        let Some(flag) = self.flags.get(name) else {
            return Ok(fallback);
        };
        let ok = match flag {
            Flag::Value(v) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => v
                .parse::<f64>()
                .ok()
                .filter(|n| *n >= 1.0 && *n <= 9007199254740991.0),
            _ => None,
        };
        match ok {
            Some(n) => Ok(n as usize),
            None => usage(format!("--{name} must be a positive integer")),
        }
    }

    fn no_args(&self, max: usize) -> Result<()> {
        if self.positionals.len() > max {
            let what = if max == 0 {
                "no arguments".to_string()
            } else {
                format!("at most {max} argument(s)")
            };
            return usage(format!(
                "{} takes {what}",
                self.command.as_deref().unwrap_or("")
            ));
        }
        Ok(())
    }

    fn one(&self, what: &str) -> Result<&str> {
        match self.positionals.as_slice() {
            [first] => Ok(first),
            _ => usage(format!(
                "{} takes exactly one {what}",
                self.command.as_deref().unwrap_or("")
            )),
        }
    }

    fn interval(&self) -> Result<u64> {
        let ms = self.int("interval", DEFAULT_INTERVAL_MS as usize)? as u64;
        if ms < MIN_INTERVAL_MS {
            return usage(format!("--interval must be at least {MIN_INTERVAL_MS} ms"));
        }
        Ok(ms)
    }
}

fn parse_args(argv: &[String], cwd: &str) -> Result<Args> {
    let mut positionals: Vec<String> = Vec::new();
    let mut flags: HashMap<String, Flag> = HashMap::new();
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        i += 1;
        if !arg.starts_with("--") {
            positionals.push(arg.clone());
            continue;
        }
        if let Some(eq) = arg.find('=') {
            flags.insert(
                arg[2..eq].to_string(),
                Flag::Value(arg[eq + 1..].to_string()),
            );
            continue;
        }
        let name = &arg[2..];
        if VALUE_FLAGS.contains(&name) {
            match argv.get(i) {
                Some(next) if !next.starts_with("--") => {
                    flags.insert(name.to_string(), Flag::Value(next.clone()));
                    i += 1;
                }
                _ => return usage(format!("--{name} requires a value")),
            }
        } else {
            flags.insert(name.to_string(), Flag::On);
        }
    }
    let command = if positionals.is_empty() {
        None
    } else {
        Some(positionals.remove(0))
    };
    let root = match flags.get("root") {
        Some(Flag::Value(r)) => npath::resolve(&[cwd, r]),
        _ => npath::resolve(&[cwd, "."]),
    };
    let json = flags.contains_key("json");
    Ok(Args {
        command,
        positionals,
        flags,
        root,
        json,
    })
}

fn out(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

fn err_out(text: &str) {
    let _ = std::io::stderr().write_all(text.as_bytes());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Text,
    Json,
    Markdown,
    Sarif,
}

impl Format {
    fn name(self) -> &'static str {
        match self {
            Format::Text => "text",
            Format::Json => "json",
            Format::Markdown => "markdown",
            Format::Sarif => "sarif",
        }
    }
}

/// --format, defaulting to json with --json and text otherwise; commands list the formats they support.
fn format_flag(args: &Args, allowed: &[Format]) -> Result<Format> {
    let given = args.string("format")?.unwrap_or_else(|| {
        if args.json {
            "json".into()
        } else {
            "text".into()
        }
    });
    match allowed.iter().find(|f| f.name() == given) {
        Some(f) => Ok(*f),
        None => usage(format!(
            "--format must be {}",
            allowed
                .iter()
                .map(|f| f.name())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn emit(
    args: &Args,
    packet: &Packet,
    code: i32,
    format: Option<Format>,
    fallback_budget: Option<usize>,
) -> Result<i32> {
    let format = format.unwrap_or(if args.json {
        Format::Json
    } else {
        Format::Text
    });
    let budget = if args.has("budget") {
        Some(args.int("budget", 1)?)
    } else {
        fallback_budget
    };
    match format {
        Format::Json => out(&format!(
            "{}\n",
            envelope(packet, Surface::Cli, budget).to_json_pretty()
        )),
        Format::Markdown => out(&render_markdown(packet)),
        _ => out(&format!("{}\n", render_text(packet, Surface::Cli, budget))),
    }
    Ok(code)
}

fn emit_plain(args: &Args, packet: &Packet) -> Result<i32> {
    emit(args, packet, 0, None, None)
}

/// Read commands index incrementally first, so they never answer from stale facts.
fn with_session(args: &Args, f: impl FnOnce(&Session) -> Result<i32>) -> Result<i32> {
    let store = store::open(&args.root)?;
    let mut session = Session::new(&args.root, store)?;
    session.refresh()?;
    f(&session)
}

fn array_len(packet: &Packet, key: &str) -> usize {
    packet
        .data
        .as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_array)
        .map_or(0, <[Value]>::len)
}

fn write_failure(op: &str, path: &str, e: &std::io::Error) -> Error {
    Error::Other(crate::fsx::message(e, op, Some(std::path::Path::new(path))))
}

/// Watches until SIGINT, SIGTERM or the end of stdin.
fn run_watch(args: &Args) -> Result<i32> {
    static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }
    let interval = args.interval()?;
    let store = store::open(&args.root)?;
    let mut session = Session::new(&args.root, store)?;
    let log = |line: &str| err_out(&format!("skim watch: {line}\n"));
    log(&format!("watching {} every {interval} ms", args.root));
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    std::thread::spawn(|| {
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut sink);
        STOP.store(true, Ordering::SeqCst);
    });
    let root = args.root.clone();
    watch_loop(
        &root,
        interval,
        &|| STOP.load(Ordering::SeqCst),
        || session.refresh().map_err(|e| e.to_string()),
        &log,
    );
    log("stopped");
    Ok(0)
}

fn run_install(args: &Args, install: bool) -> Result<i32> {
    let targets: Vec<String> = match args.string("target")? {
        None => vec![],
        Some(raw) => raw.split(',').map(|t| js::trim(t).to_string()).collect(),
    };
    if targets.iter().any(|t| !TARGETS.contains(&t.as_str())) {
        return usage(format!(
            "--target must be one or more of {}",
            TARGETS.join(", ")
        ));
    }
    let command = server_command(&args.root);
    let changes = plan_changes(
        &InstallOptions {
            root: &args.root,
            targets: &targets,
            global: args.has("global"),
            command: &command,
        },
        install,
    )?;
    let dry_run = args.has("dry-run");
    if !dry_run {
        apply_changes(&changes)?;
    }
    out(&describe_changes(&changes, dry_run));
    Ok(i32::from(
        changes
            .iter()
            .any(|c| c.action == crate::install::Action::Refused),
    ))
}

fn run_read(command: &str, args: &Args, session: &Session) -> Result<i32> {
    match command {
        "explore" => {
            args.no_args(1)?;
            let depth_name = args.string("depth")?.unwrap_or_else(|| "brief".into());
            let Some(depth) = ExploreDepth::parse(&depth_name) else {
                return usage(format!(
                    "--depth must be {}",
                    ExploreDepth::NAMES.join(" or ")
                ));
            };
            let budget = if args.has("budget") {
                args.int("budget", 1)?
            } else {
                depth.budget()
            };
            let packet = ops::explore(
                session,
                &ExploreOptions {
                    query: args.positionals.first().cloned(),
                    scope: args.string("scope")?.unwrap_or_default(),
                    depth,
                    budget,
                },
            )?;
            emit(args, &packet, 0, None, Some(budget))
        }
        "outline" => emit_plain(
            args,
            &session.with_nav(|ctx| outline(ctx, args.one("file")?))?,
        ),
        "show" => {
            if args.positionals.is_empty() {
                return usage("show takes one or more targets");
            }
            emit_plain(
                args,
                &session.with_nav(|ctx| show(ctx, &args.positionals.join(",")))?,
            )
        }
        "discover" => {
            let where_name = args.string("in")?.unwrap_or_else(|| "all".into());
            let within = match where_name.as_str() {
                "code" => DiscoverIn::Code,
                "comments" => DiscoverIn::Comments,
                "strings" => DiscoverIn::Strings,
                "all" => DiscoverIn::All,
                _ => return usage("--in must be one of code, comments, strings, all"),
            };
            let query = args.one("query")?;
            let scope = args.string("scope")?.unwrap_or_default();
            let packet = session.with_nav(|ctx| {
                discover(
                    ctx,
                    query,
                    &DiscoverOptions {
                        within,
                        regex: args.has("regex"),
                        scope: &scope,
                    },
                )
            })?;
            let hits = array_len(&packet, "symbols")
                + array_len(&packet, "files")
                + array_len(&packet, "text");
            emit(args, &packet, i32::from(hits == 0), None, None)
        }
        "deps" => emit_plain(args, &session.with_nav(|ctx| deps(ctx, args.one("file")?))?),
        "overview" => {
            args.no_args(0)?;
            let scope = args.string("scope")?.unwrap_or_default();
            emit_plain(args, &session.with_nav(|ctx| overview(ctx, &scope))?)
        }
        "map" => {
            args.no_args(0)?;
            let focus = args.string("focus")?;
            let budget = args.int("budget", DEFAULT_MAP_BUDGET)?;
            emit_plain(
                args,
                &session.with_nav(|ctx| repo_map(ctx, focus.as_deref(), budget))?,
            )
        }
        "graph" => {
            args.no_args(0)?;
            let level_name = args.string("level")?.unwrap_or_else(|| "module".into());
            let Some(level) = GraphLevel::parse(&level_name) else {
                return usage("--level must be symbol, module, project");
            };
            let format_name = args.string("format")?;
            let format = match format_name.as_deref() {
                None => None,
                Some(f) => match GraphFormat::parse(f) {
                    Some(f) => Some(f),
                    None => return usage("--format must be dot, mermaid or json"),
                },
            };
            let focus = args.string("focus")?;
            let depth = args.int("depth", 2)?;
            // dot and mermaid print the bare diagram for piping into a renderer; json and the default are packets
            if let Some(f @ (GraphFormat::Dot | GraphFormat::Mermaid)) = format {
                let g = session.with_nav(|ctx| build_graph(ctx, level, focus.as_deref(), depth))?;
                out(&format!("{}\n", render_graph(&g, f)));
                return Ok(0);
            }
            let packet = session.with_nav(|ctx| {
                graph_packet(
                    ctx,
                    level,
                    focus.as_deref(),
                    depth,
                    format.unwrap_or(GraphFormat::Mermaid),
                )
            })?;
            emit(
                args,
                &packet,
                0,
                (format == Some(GraphFormat::Json)).then_some(Format::Json),
                None,
            )
        }
        "compare" => match args.positionals.as_slice() {
            [a, b] => emit_plain(args, &session.with_nav(|ctx| compare(ctx, a, b))?),
            _ => usage("compare takes two targets"),
        },
        "context" => emit_plain(args, &ops::context(session, args.one("target")?)?),
        "refs" => {
            let kind = args.string("kind")?.unwrap_or_else(|| "all".into());
            if !is_ref_filter(&kind) {
                return usage("--kind must be one of call, read, write, type, import, all");
            }
            let target = args.one("target")?;
            emit_plain(args, &session.with_nav(|ctx| refs(ctx, target, &kind))?)
        }
        "slice" => {
            let target = args.one("target")?;
            let modes: Vec<&str> = ["forward", "backward", "intra"]
                .into_iter()
                .filter(|m| args.has(m))
                .collect();
            if modes.len() > 1 {
                return usage("use only one of --forward, --backward, --intra");
            }
            let mode =
                SliceMode::parse(modes.first().copied().unwrap_or("forward")).expect("listed mode");
            emit_plain(
                args,
                &ops::slice(
                    session,
                    target,
                    mode,
                    args.int("depth", DEFAULT_DEPTH)?,
                    args.has("effects"),
                )?,
            )
        }
        "query" => run_query(args, session),
        "blast" => {
            args.no_args(0)?;
            let format = format_flag(args, &[Format::Text, Format::Json, Format::Markdown])?;
            let (packet, classification) = ops::blast(
                session,
                args.string("base")?.as_deref(),
                args.string("head")?.as_deref(),
            )?;
            emit(
                args,
                &packet,
                classification.exit_code(),
                Some(format),
                None,
            )
        }
        "check" => {
            args.no_args(0)?;
            run_check(args, session)
        }
        "triage" => {
            args.no_args(2)?;
            let (Some(prefix), Some(status)) = (args.positionals.first(), args.positionals.get(1))
            else {
                return usage("triage needs <id-prefix> <status>");
            };
            let by = args.string("by")?;
            emit_plain(
                args,
                &ops::triage(
                    session,
                    prefix,
                    status,
                    &args.string("note")?.unwrap_or_default(),
                    by.as_deref(),
                )?,
            )
        }
        "audit" => {
            args.no_args(0)?;
            let r = ops::audit(session, args.has("refresh"))?;
            emit(args, &r.packet, i32::from(r.has_errors), None, None)
        }
        "review" => {
            args.no_args(0)?;
            if args.has("staged") && args.has("all") {
                return usage("use only one of --staged, --all");
            }
            let mode = if args.has("staged") {
                ReviewMode::Staged
            } else if args.has("all") {
                ReviewMode::Branch
            } else {
                ReviewMode::Worktree
            };
            let format = format_flag(args, &[Format::Text, Format::Json, Format::Markdown])?;
            let r = review(session, mode)?;
            emit(args, &r.packet, r.exit_code, Some(format), None)
        }
        "report" => {
            args.no_args(0)?;
            // the default lives in .skim, which discovery skips, so writing the report never changes the next index
            let out_path = match args.string("out")? {
                Some(o) => npath::resolve(&[&npath::cwd(), &o]),
                None => npath::join(&[&session.root, SKIM_DIR, "report.html"]),
            };
            let data = report_data(session, args.string("base")?.as_deref())?;
            std::fs::write(&out_path, render_report(&data))
                .map_err(|e| write_failure("open", &out_path, &e))?;
            out(&format!("wrote {out_path}\n"));
            Ok(0)
        }
        "export" => {
            args.no_args(0)?;
            if args.string("format")?.as_deref() != Some("scip") {
                return usage("export needs --format scip");
            }
            // like report, the default lives in .skim, which discovery skips
            let out_path = match args.string("out")? {
                Some(o) => npath::resolve(&[&npath::cwd(), &o]),
                None => npath::join(&[&session.root, SKIM_DIR, "index.scip"]),
            };
            std::fs::write(&out_path, crate::export::scip_index(session)?)
                .map_err(|e| write_failure("open", &out_path, &e))?;
            out(&format!("wrote {out_path}\n"));
            Ok(0)
        }
        "ci" => {
            args.no_args(0)?;
            let format = format_flag(args, &[Format::Text, Format::Markdown])?;
            let sarif = args
                .string("sarif")?
                .map(|p| npath::resolve(&[&npath::cwd(), &p]));
            let base = args.string("base")?;
            let summary = std::env::var("GITHUB_STEP_SUMMARY")
                .ok()
                .filter(|s| !s.is_empty());
            let r = ci(
                session,
                &CiOptions {
                    base: base.as_deref(),
                    sarif_path: sarif.as_deref().map(std::path::Path::new),
                    summary_path: summary.as_deref().map(std::path::Path::new),
                    version: VERSION,
                },
            )?;
            if format == Format::Markdown {
                out(&format!("{}\n", r.markdown));
            } else {
                emit(args, &r.blast, 0, Some(Format::Text), None)?;
                out("\n");
                emit(args, &r.check, 0, Some(Format::Text), None)?;
            }
            Ok(r.code)
        }
        other => unreachable!("command {other} is not a read command"),
    }
}

fn run_query(args: &Args, session: &Session) -> Result<i32> {
    let sub = args.positionals.first().map(String::as_str);
    let rest = if args.positionals.is_empty() {
        &[][..]
    } else {
        &args.positionals[1..]
    };
    let arity = |n: usize, what: &str| -> Result<()> {
        if rest.len() != n {
            return usage(format!("query {} takes {what}", sub.unwrap_or("")));
        }
        Ok(())
    };
    match sub {
        Some(s @ ("callers" | "callees")) => {
            arity(1, "one target")?;
            let direction = if s == "callers" {
                Direction::Callers
            } else {
                Direction::Callees
            };
            emit_plain(
                args,
                &ops::neighbors(session, &rest[0], direction, args.int("depth", 1)?)?,
            )
        }
        Some("symbol") => {
            arity(1, "one search text")?;
            emit_plain(
                args,
                &ops::symbol_search(session, &rest[0], args.int("limit", 50)? as i64)?,
            )
        }
        Some("path") => {
            arity(2, "two targets")?;
            let (packet, found) = ops::call_path(
                session,
                &rest[0],
                &rest[1],
                args.int("depth", DEFAULT_DEPTH)?,
            )?;
            emit(args, &packet, i32::from(!found), None, None)
        }
        _ => usage("query needs one of: callers, callees, symbol, path"),
    }
}

fn run_check(args: &Args, session: &Session) -> Result<i32> {
    let format = format_flag(
        args,
        &[Format::Text, Format::Json, Format::Markdown, Format::Sarif],
    )?;
    let min_risk = args.string("min-risk")?;
    if let Some(m) = &min_risk
        && (m.is_empty() || !m.bytes().all(|b| b.is_ascii_digit()))
    {
        return usage("--min-risk must be an integer 0-100");
    }
    let result = ops::check(
        session,
        &CheckOptions {
            hide_rejected: args.has("hide-rejected"),
            all: args.has("all"),
            rule: args.string("rule")?,
            new_since: args.string("new-since")?,
            owner: args.string("owner")?,
            min_risk: min_risk.map_or(0, |m| m.parse::<f64>().unwrap_or(0.0) as i64),
        },
    )?;
    let code = i32::from(ops::open_errors(&result.findings) > 0);
    if format == Format::Sarif {
        let sarif = to_sarif(
            &result
                .findings
                .iter()
                .map(SarifFinding::assessed)
                .collect::<Vec<_>>(),
            VERSION,
        )?;
        out(&format!("{}\n", sarif.to_json_pretty()));
        return Ok(code);
    }
    emit(args, &result.packet, code, Some(format), None)
}

fn run_index(args: &Args) -> Result<i32> {
    args.no_args(1)?;
    let root = match args.positionals.first() {
        None => args.root.clone(),
        Some(p) => npath::resolve(&[&args.root, p]),
    };
    let store = store::open(&root)?;
    let mut session = Session::new(&root, store)?;
    let report = session.refresh()?;
    emit_plain(args, &ops::index_packet(&report))
}

fn run(args: &Args) -> Result<i32> {
    let Some(command) = args.command.as_deref() else {
        out(USAGE);
        return Ok(if args.has("help") { 0 } else { 2 });
    };
    if args.has("help") {
        out(USAGE);
        return Ok(0);
    }
    if !COMMANDS.contains(&command) {
        return usage(format!("unknown command: {command}"));
    }
    match command {
        "index" => run_index(args),
        "guide" => {
            args.no_args(0)?;
            emit_plain(args, &ops::guide())
        }
        "mcp" => {
            args.no_args(0)?;
            if args.has("interval") && !args.has("watch") {
                return usage("--interval needs --watch");
            }
            let watch = if args.has("watch") {
                Some(args.interval()?)
            } else {
                None
            };
            crate::mcp::serve_stdio(&args.root, watch)?;
            Ok(0)
        }
        "watch" => {
            args.no_args(0)?;
            run_watch(args)
        }
        "install" | "uninstall" => {
            args.no_args(0)?;
            run_install(args, command == "install")
        }
        _ => with_session(args, |session| run_read(command, args, session)),
    }
}

/// blast reserves 0/1/2 for SAFE/WATCH/BREAKING and check 0/1 for its findings, so all their failures exit 3.
fn failure_exit_code(command: Option<&str>, err: &Error) -> i32 {
    if matches!(command, Some("blast" | "check" | "review" | "ci" | "audit")) {
        return 3;
    }
    if matches!(err, Error::Usage(_) | Error::Target(_)) {
        2
    } else {
        1
    }
}

/// Runs the command line and returns the process exit code.
pub fn main(argv: Vec<String>) -> i32 {
    let first_positional = argv.iter().find(|a| !a.starts_with("--")).cloned();
    let code = match parse_args(&argv, &npath::cwd()) {
        Err(err) => report_failure(first_positional.as_deref(), &err),
        Ok(args) => match run(&args) {
            Ok(code) => code,
            Err(err) => report_failure(
                args.command.as_deref().or(first_positional.as_deref()),
                &err,
            ),
        },
    };
    let _ = std::io::stdout().flush();
    code
}

fn report_failure(command: Option<&str>, err: &Error) -> i32 {
    err_out(&format!("skim: {err}\n"));
    if matches!(err, Error::Usage(_)) {
        err_out(USAGE);
    }
    failure_exit_code(command, err)
}

#[allow(dead_code)]
const _: &str = BACKUP_SUFFIX;
