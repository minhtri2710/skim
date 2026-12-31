//! The skim command line: argument parsing, every command, formats and exit codes.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::decide::provider::{Caps, PROVIDERS, System1, parse_questions};
use crate::error::{Error, Result};
use crate::graph::graph::{GraphFormat, GraphLevel, build_graph, graph_packet, render_graph};
use crate::index::IndexReport;
use crate::install::{
    BACKUP_SUFFIX, InstallOptions, apply_changes, describe_changes, plan_changes, server_command,
    targets::TARGETS,
};
use crate::nav::compare::compare;
use crate::nav::contract::contract;
use crate::nav::deps::deps;
use crate::nav::discover::{DiscoverIn, DiscoverOptions, discover};
use crate::nav::map::{DEFAULT_MAP_BUDGET, repo_map};
use crate::nav::outline::outline;
use crate::nav::overview::overview;
use crate::nav::show::show;
use crate::nav::surface::surface;
use crate::npath;
use crate::ops::{self, CheckOptions, ExploreDepth, ExploreOptions, Session, SliceMode};
use crate::refs::refs::{is_ref_filter, refs};
use crate::report::{data::report_data, render::render_report};
use crate::review::ci::{CiOptions, ci};
use crate::review::review::{ReviewMode, review};
use crate::rules::sarif::{SarifFinding, to_sarif};
use crate::scan::conceal::{Concealer, conceal, conceal_error};
use crate::slice::graph::Direction;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::source::Compiler;
use crate::store::SKIM_DIR;
use crate::telemetry::{self, Event, Outcome, Surface as TelemetrySurface};
use crate::usage::{USAGE, command_help, command_names, recovery};
use crate::watch::{DEFAULT_INTERVAL_MS, MIN_INTERVAL_MS, watch_loop};
use skim_core::js;
use skim_core::output::markdown::render_markdown;
use skim_core::output::packet::{
    MIN_BUDGET, Packet, Surface, estimate_tokens, render_json, render_text,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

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
    "system1",
    "questions",
    "max-requests",
    "max-tokens",
    "goal",
    "verify",
    "embed",
];

/// The bounds of a consent, taken wherever --system1 or --embed is.
const CAP_FLAGS: [&str; 3] = ["dry-run", "max-requests", "max-tokens"];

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

    /// --budget, at least MIN_BUDGET: a smaller budget cannot hold even an answer saying it is insufficient.
    fn budget(&self) -> Result<Option<usize>> {
        if !self.has("budget") {
            return Ok(None);
        }
        let n = self.int("budget", MIN_BUDGET)?;
        if n < MIN_BUDGET {
            return usage(format!("--budget must be at least {MIN_BUDGET}"));
        }
        Ok(Some(n))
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

/// The token estimate of what the command printed to stdout, for telemetry.
static OUTPUT_TOKENS: AtomicUsize = AtomicUsize::new(0);

fn out(text: &str) {
    OUTPUT_TOKENS.fetch_add(estimate_tokens(text), Ordering::Relaxed);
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

/// Prints an answer over a session without the secrets it quotes.
fn emit(
    args: &Args,
    session: &Session,
    packet: Packet,
    code: i32,
    format: Option<Format>,
    fallback_budget: Option<usize>,
) -> Result<i32> {
    print_packet(
        args,
        &conceal(session, packet)?,
        code,
        format,
        fallback_budget,
    )
}

fn print_packet(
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
    let budget = args.budget()?.or(fallback_budget);
    match format {
        Format::Json => out(&render_json(packet, Surface::Cli, budget)),
        Format::Markdown => out(&render_markdown(packet)),
        _ => out(&render_text(packet, Surface::Cli, budget)),
    }
    Ok(code)
}

fn emit_plain(args: &Args, session: &Session, packet: Packet) -> Result<i32> {
    emit(args, session, packet, 0, None, None)
}

/// Commands that only read the index: they answer from one read snapshot of it.
fn reads_only(command: &str) -> bool {
    matches!(
        command,
        "explore"
            | "outline"
            | "show"
            | "discover"
            | "deps"
            | "overview"
            | "map"
            | "graph"
            | "contract"
            | "surface"
            | "compare"
            | "context"
            | "refs"
            | "slice"
            | "query"
            | "terms"
    )
}

/// Commands that may run a second time, over a refreshed index or after a damaged one was replaced: they write nothing
/// outside the index and its caches, and send nothing.
fn repeatable(args: &Args) -> bool {
    let command = args.command.as_deref().unwrap_or_default();
    (reads_only(command) || matches!(command, "check" | "review" | "blast" | "radar"))
        && !args.has("system1")
        && !args.has("embed")
}

/// Commands index incrementally first, so they never answer from stale facts. Source text that changed after the
/// refresh is stale (nothing of it is shown), and the command is answered again once after another refresh. A read
/// command answers from one read snapshot of the index. Another repeatable command reads the live index, where a file
/// saved during the run can also fail it otherwise: after a failure it is answered again if the error is Stale or the
/// refresh finds other facts.
fn with_session(args: &Args, f: impl Fn(&Session) -> Result<i32>) -> Result<i32> {
    let mut session = Session::open(&args.root)?;
    session.mending(|| true, |s| s.refresh())?;
    let command = args.command.as_deref().unwrap_or_default();
    let f = |s: &Session| f(s).map_err(|e| conceal_error(s, e));
    let read = |s: &Session| s.store.transaction(|| f(s));
    let may_repeat = || repeatable(args) && OUTPUT_TOKENS.load(Ordering::Relaxed) == 0;
    session.mending(may_repeat, |session| {
        if reads_only(command) {
            return match read(session) {
                Err(Error::Stale(_)) => {
                    session.refresh()?;
                    read(session)
                }
                r => r,
            };
        }
        let failed = match f(session) {
            Err(e) if !matches!(e, Error::Usage(_)) && may_repeat() => e,
            r => return r,
        };
        let generation = session.generation();
        session.refresh()?;
        if matches!(failed, Error::Stale(_)) || session.generation() != generation {
            f(session)
        } else {
            Err(failed)
        }
    })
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
    let mut session = Session::open(&args.root)?;
    let log = |line: &str| err_out(&format!("skim watch: {line}\n"));
    log(&format!(
        "watching {}: file system events, reconciling every {interval} ms",
        args.root
    ));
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
        || {
            session.begin_request();
            session
                .mending(|| true, |s| s.refresh())
                .map_err(|e| e.to_string())
        },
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
            let budget = args.budget()?.unwrap_or(depth.budget());
            let packet = ops::explore(
                session,
                &Compiler::default(),
                &ExploreOptions {
                    query: args.positionals.first().cloned(),
                    scope: args.string("scope")?.unwrap_or_default(),
                    depth,
                    budget,
                },
            )?;
            emit(args, session, packet, 0, None, Some(budget))
        }
        "outline" => emit_plain(
            args,
            session,
            session.with_nav(|ctx| outline(ctx, args.one("file")?))?,
        ),
        "show" => {
            if args.positionals.is_empty() {
                return usage("show takes one or more targets");
            }
            emit_plain(
                args,
                session,
                session.with_nav(|ctx| show(ctx, &args.positionals.join(",")))?,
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
            let embed = match args.string("embed")? {
                Some(p)
                    if args.has("regex")
                        || !matches!(within, DiscoverIn::All | DiscoverIn::Code) =>
                {
                    return usage(format!(
                        "--embed {p} ranks symbols: it takes no --regex, and --in code or all"
                    ));
                }
                Some(p) => Some(embedder(args, &p)?),
                None => {
                    no_caps_without("--embed <ollama|openai>", args)?;
                    None
                }
            };
            let found = session.with_nav(|ctx| {
                discover(
                    ctx,
                    query,
                    &DiscoverOptions {
                        within,
                        regex: args.has("regex"),
                        scope: &scope,
                        embed: embed.as_ref(),
                    },
                )
            })?;
            emit(
                args,
                session,
                found.packet,
                i32::from(!found.has_matches),
                None,
                None,
            )
        }
        "deps" => emit_plain(
            args,
            session,
            session.with_nav(|ctx| deps(ctx, args.one("file")?))?,
        ),
        "overview" => {
            args.no_args(0)?;
            let scope = args.string("scope")?.unwrap_or_default();
            emit_plain(
                args,
                session,
                session.with_nav(|ctx| overview(ctx, &scope))?,
            )
        }
        "map" => {
            args.no_args(0)?;
            let focus = args.string("focus")?;
            let budget = args.budget()?.unwrap_or(DEFAULT_MAP_BUDGET);
            emit_plain(
                args,
                session,
                session.with_nav(|ctx| repo_map(ctx, focus.as_deref(), budget))?,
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
                let mut g =
                    session.with_nav(|ctx| build_graph(ctx, level, focus.as_deref(), depth))?;
                let c = Concealer::new(session)?;
                for n in &mut g.nodes {
                    n.label = c.message(&n.label)?;
                }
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
                session,
                packet,
                0,
                (format == Some(GraphFormat::Json)).then_some(Format::Json),
                None,
            )
        }
        "embed" => {
            let e = embedder(args, args.one("provider (ollama or openai)")?)?;
            emit_plain(args, session, crate::embed::run(session, &e)?)
        }
        "reproduce" => match (args.positionals.as_slice(), args.string("verify")?) {
            ([prefix], None) => emit_plain(
                args,
                session,
                crate::rules::reproduce::record(
                    session,
                    prefix,
                    args.string("out")?
                        .map(|o| npath::resolve(&[&npath::cwd(), &o]))
                        .as_deref(),
                    VERSION,
                )?,
            ),
            ([], Some(path)) => {
                let (packet, code) = crate::rules::reproduce::verify(
                    session,
                    &npath::resolve(&[&npath::cwd(), &path]),
                    VERSION,
                )?;
                emit(args, session, packet, code, None, None)
            }
            _ => usage("reproduce takes <finding-id-prefix> [--out path], or --verify <path>"),
        },
        "contract" => emit_plain(
            args,
            session,
            session.with_nav(|ctx| contract(ctx, args.one("target")?))?,
        ),
        "surface" => {
            args.no_args(0)?;
            let scope = args.string("scope")?.unwrap_or_default();
            emit_plain(args, session, session.with_nav(|ctx| surface(ctx, &scope))?)
        }
        "compare" => match args.positionals.as_slice() {
            [a, b] => emit_plain(args, session, session.with_nav(|ctx| compare(ctx, a, b))?),
            _ => usage("compare takes two targets"),
        },
        "context" => {
            let target = args.one("target")?;
            emit_plain(
                args,
                session,
                if args.has("brief") {
                    ops::brief(session, &Compiler::default(), target)?
                } else {
                    ops::context(session, &Compiler::default(), target)?
                },
            )
        }
        "refs" => {
            let kind = args.string("kind")?.unwrap_or_else(|| "all".into());
            if !is_ref_filter(&kind) {
                return usage("--kind must be one of call, read, write, type, import, all");
            }
            let target = args.one("target")?;
            emit_plain(
                args,
                session,
                session.with_nav(|ctx| refs(ctx, target, &kind))?,
            )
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
                session,
                ops::slice(
                    session,
                    &Compiler::default(),
                    target,
                    mode,
                    args.int("depth", DEFAULT_DEPTH)?,
                    args.has("effects"),
                )?,
            )
        }
        "query" => run_query(args, session),
        "terms" => {
            args.no_args(0)?;
            let (packet, problems) = ops::terms(session)?;
            emit(args, session, packet, i32::from(problems), None, None)
        }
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
                session,
                packet,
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
                session,
                ops::triage(
                    session,
                    prefix,
                    status,
                    &args.string("note")?.unwrap_or_default(),
                    by.as_deref(),
                )?,
            )
        }
        "ask" => {
            if args.positionals.is_empty() {
                return usage(
                    "ask takes one or more targets (file:line, file:start-end or file:symbol)",
                );
            }
            let Some(s) = system1(args)? else {
                return usage(format!(
                    "ask sends source to a model: name the provider with --system1 <{}>",
                    PROVIDERS.join("|")
                ));
            };
            let Some(text) = args.string("questions")? else {
                return usage(r#"ask needs --questions '[{"name":"q","predicate":"..."}]'"#);
            };
            let questions = parse_questions(s.provider, &text).map_err(Error::Usage)?;
            let (packet, failed) = ops::ask(session, &s, &args.positionals, &questions)?;
            emit(args, session, packet, i32::from(failed > 0), None, None)
        }
        "radar" => {
            let view = args.positionals.first().map_or("outliers", String::as_str);
            let scope = args.string("scope")?.unwrap_or_default();
            if view == "siblings" {
                args.no_args(2)?;
                if [
                    "goal",
                    "limit",
                    "base",
                    "head",
                    "system1",
                    "dry-run",
                    "max-requests",
                    "max-tokens",
                ]
                .iter()
                .any(|f| args.has(f))
                {
                    return usage("radar siblings takes a target and --scope only");
                }
                let Some(target) = args.positionals.get(1) else {
                    return usage("radar siblings needs the exemplar's target");
                };
                return emit_plain(args, session, ops::radar_siblings(session, target, &scope)?);
            }
            args.no_args(1)?;
            if view == "change" {
                if args.has("goal") || args.has("limit") {
                    return usage("radar change takes no --goal or --limit");
                }
                let (packet, failed) = ops::radar_change(
                    session,
                    args.string("base")?.as_deref(),
                    args.string("head")?.as_deref(),
                    &scope,
                    system1(args)?.as_ref(),
                )?;
                return emit(args, session, packet, i32::from(failed > 0), None, None);
            }
            if args.has("base") || args.has("head") {
                return usage("radar --base and --head belong to the change view");
            }
            let goal = args.string("goal")?;
            if goal.is_none() && args.has("limit") {
                return usage("radar --limit needs --goal");
            }
            let limit = args.int("limit", ops::GOAL_LIMIT)?;
            if limit > ops::MAX_GOAL_LIMIT {
                return usage(format!("--limit must be at most {}", ops::MAX_GOAL_LIMIT));
            }
            let (packet, failed) = ops::radar(
                session,
                view,
                &scope,
                goal.as_deref().map(|g| (g, limit)),
                system1(args)?.as_ref(),
            )?;
            emit(args, session, packet, i32::from(failed > 0), None, None)
        }
        "audit" => {
            args.no_args(0)?;
            let r = ops::audit(session, args.has("refresh"))?;
            emit(args, session, r.packet, i32::from(r.has_errors), None, None)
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
            emit(args, session, r.packet, r.exit_code, Some(format), None)
        }
        "report" => {
            args.no_args(0)?;
            // the default lives in .skim, which discovery skips, so writing the report never changes the next index
            let out_path = match args.string("out")? {
                Some(o) => npath::resolve(&[&npath::cwd(), &o]),
                None => npath::join(&[&session.root, SKIM_DIR, "report.html"]),
            };
            let mut data = report_data(session, args.string("base")?.as_deref())?;
            data.conceal(&Concealer::new(session)?)?;
            crate::fsx::write_atomic(Path::new(&out_path), render_report(&data).as_bytes())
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
            crate::fsx::write_atomic(Path::new(&out_path), &crate::export::scip_index(session)?)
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
                emit(args, session, r.blast, 0, Some(Format::Text), None)?;
                out("\n");
                emit(args, session, r.check, 0, Some(Format::Text), None)?;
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
                session,
                ops::neighbors(session, &rest[0], direction, args.int("depth", 1)?)?,
            )
        }
        Some("symbol") => {
            arity(1, "one search text")?;
            emit_plain(
                args,
                session,
                ops::symbol_search(session, &rest[0], args.int("limit", 50)? as i64)?,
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
            emit(args, session, packet, i32::from(!found), None, None)
        }
        _ => usage("query needs one of: callers, callees, symbol, path"),
    }
}

/// The System-1 consent of this invocation: --system1 names the provider, the endpoint, model and key come from the
/// process environment only, and the caps from --max-requests and --max-tokens. None without --system1; the other
/// System-1 flags alone are an error, so nothing is ever enabled by implication.
fn system1(args: &Args) -> Result<Option<System1>> {
    let Some(provider) = args.string("system1")? else {
        no_caps_without(&format!("--system1 <{}>", PROVIDERS.join("|")), args)?;
        return Ok(None);
    };
    System1::consent(&provider, caps(args)?, args.has("dry-run"), &|k| {
        std::env::var(k).ok()
    })
    .map(Some)
    .map_err(Error::Usage)
}

/// --dry-run, --max-requests and --max-tokens bound a consent; without one they are a mistake.
fn no_caps_without(consent: &str, args: &Args) -> Result<()> {
    match CAP_FLAGS.into_iter().find(|f| args.has(f)) {
        Some(f) => usage(format!("--{f} needs {consent}")),
        None => Ok(()),
    }
}

fn caps(args: &Args) -> Result<Caps> {
    let defaults = Caps::default();
    Ok(Caps {
        requests: args.int("max-requests", defaults.requests)?,
        tokens: args.int("max-tokens", defaults.tokens)?,
    })
}

/// The embedding consent of this invocation (skim embed <provider>, discover --embed <provider>).
fn embedder(args: &Args, provider: &str) -> Result<crate::embed::Embedder> {
    crate::embed::Embedder::consent(provider, caps(args)?, args.has("dry-run"), &|k| {
        std::env::var(k).ok()
    })
    .map_err(Error::Usage)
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
            system1: system1(args)?,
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
        let sarif = Concealer::new(session)?.data(&sarif)?;
        out(&format!("{}\n", sarif.to_json_pretty()));
        return Ok(code);
    }
    emit(args, session, result.packet, code, Some(format), None)
}

fn run_index(args: &Args) -> Result<i32> {
    args.no_args(1)?;
    let root = match args.positionals.first() {
        None => args.root.clone(),
        Some(p) => npath::resolve(&[&args.root, p]),
    };
    let mut session = Session::open(&root)?;
    index_then(&mut session, |session, report| {
        emit_plain(args, session, ops::index_packet(report))
    })
}

/// Indexes, then answers about that run. A file saved between the two makes the answer stale: both happen once more,
/// and the second answer describes the second run.
fn index_then(
    session: &mut Session,
    answer: impl Fn(&Session, &IndexReport) -> Result<i32>,
) -> Result<i32> {
    let report = session.mending(|| true, |s| s.refresh())?;
    match answer(session, &report) {
        Err(Error::Stale(_)) => {
            let report = session.mending(|| true, |s| s.refresh())?;
            answer(session, &report)
        }
        r => r,
    }
}

/// `--version` and `help` answer from the binary alone: no workspace, index or telemetry, and never a command.
fn is_metadata(args: &Args) -> bool {
    args.has("version") || args.command.as_deref() == Some("help")
}

/// The options a command takes, as its help lists them: in the synopsis and at the start of a description line, since
/// elsewhere a description also names options of other commands.
fn options_of(command: &str) -> Vec<String> {
    /// More than any synopsis line is indented, and less than the description column.
    const DESCRIPTION: usize = 40;
    let help = command_help(command).expect("a listed command has help");
    let mut out = Vec::new();
    for line in help.lines() {
        let text = line.trim_start();
        let listed = if line.len() - text.len() < DESCRIPTION {
            text.split("   ").next()
        } else {
            text.split(' ').next().filter(|w| w.starts_with("--"))
        };
        out.extend(listed.unwrap_or("").split("--").skip(1).filter_map(|s| {
            s.split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .next()
                .map(String::from)
        }));
    }
    if out.iter().any(|o| o == "system1" || o == "embed") {
        out.extend(CAP_FLAGS.map(String::from));
    }
    out
}

/// Refuses an option the command does not take: ignored, it would change what the answer means unnoticed.
fn known_options(args: &Args, command: &str) -> Result<()> {
    let options = options_of(command);
    match args.flags.keys().filter(|f| !options.contains(f)).min() {
        Some(f) => usage(format!("{command} has no option --{f}")),
        None => Ok(()),
    }
}

fn run_version(args: &Args) -> Result<i32> {
    let bare = args.command.is_none()
        && args.positionals.is_empty()
        && args.flags.keys().all(|f| f == "version" || f == "root")
        && matches!(args.flags.get("version"), Some(Flag::On));
    if !bare {
        return usage("--version takes no value, command or other option");
    }
    out(&format!("skim {VERSION}\n"));
    Ok(0)
}

fn run_help(args: &Args) -> Result<i32> {
    if args.flags.keys().any(|f| f != "help" && f != "root") || args.positionals.len() > 1 {
        return usage("help takes at most one command and no other option");
    }
    let Some(command) = args.positionals.first() else {
        out(USAGE);
        return Ok(0);
    };
    match command_help(command) {
        Some(help) => {
            out(&help);
            Ok(0)
        }
        None => usage(format!("unknown command: {command}")),
    }
}

fn run(args: &Args) -> Result<i32> {
    if args.has("version") {
        return run_version(args);
    }
    if args.command.as_deref() == Some("help") {
        return run_help(args);
    }
    let Some(command) = args.command.as_deref() else {
        out(USAGE);
        return Ok(if args.has("help") { 0 } else { 2 });
    };
    if args.has("help") {
        out(&command_help(command).unwrap_or_else(|| recovery(Some(command))));
        return Ok(if command_names().contains(&command) {
            0
        } else {
            2
        });
    }
    if !command_names().contains(&command) {
        return usage(format!("unknown command: {command}"));
    }
    known_options(args, command)?;
    match command {
        "index" => run_index(args),
        "guide" => {
            args.no_args(0)?;
            print_packet(args, &ops::guide(), 0, None, None)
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
        "telemetry" => {
            let sub = match args.positionals.as_slice() {
                [] => "status",
                [s] => s.as_str(),
                _ => return usage("telemetry takes one of status, on, off, clear"),
            };
            print_packet(
                args,
                &crate::telemetry::command(
                    sub,
                    crate::telemetry::dir().as_deref(),
                    &args.root,
                    crate::telemetry::now_ms(),
                )?,
                0,
                None,
                None,
            )
        }
        _ => with_session(args, |session| run_read(command, args, session)),
    }
}

/// blast reserves 0/1/2 for SAFE/WATCH/BREAKING and check 0/1 for its findings, so all their failures exit 3.
fn failure_exit_code(command: Option<&str>, err: &Error) -> i32 {
    if matches!(
        command,
        Some("blast" | "check" | "review" | "ci" | "audit" | "ask")
    ) {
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
    let started = std::time::Instant::now();
    let first_positional = argv.iter().find(|a| !a.starts_with("--")).cloned();
    let (root, command, outcome, code) = match parse_args(&argv, &npath::cwd()) {
        Err(err) => {
            let code = report_failure(first_positional.as_deref(), &err);
            (None, None, Outcome::of(&err), code)
        }
        Ok(args) => match run(&args) {
            Ok(code) => (
                (!is_metadata(&args)).then_some(args.root.clone()),
                args.command.clone(),
                Outcome::Ok,
                code,
            ),
            Err(err) => {
                let subject = if args.command.as_deref() == Some("help") {
                    args.positionals.first().map(String::as_str)
                } else {
                    args.command.as_deref().or(first_positional.as_deref())
                };
                let code = report_failure(subject, &err);
                (
                    (!is_metadata(&args)).then_some(args.root.clone()),
                    args.command.clone(),
                    Outcome::of(&err),
                    code,
                )
            }
        },
    };
    let _ = std::io::stdout().flush();
    // mcp records each tool call itself; telemetry records nothing about itself
    if let Some(root) = root
        && !matches!(command.as_deref(), Some("mcp" | "telemetry"))
    {
        let event = Event {
            surface: TelemetrySurface::Cli,
            command: command
                .as_deref()
                .and_then(|c| command_names().into_iter().find(|n| *n == c))
                .unwrap_or("other"),
            outcome,
            exit: code,
            duration_ms: started.elapsed().as_millis() as u64,
            tokens: OUTPUT_TOKENS.load(Ordering::Relaxed) as u64,
        };
        // recording never changes the command's result
        let _ = telemetry::record(
            telemetry::dir().as_deref(),
            &root,
            &event,
            telemetry::now_ms(),
        );
    }
    code
}

fn report_failure(command: Option<&str>, err: &Error) -> i32 {
    err_out(&format!("skim: {err}\n"));
    if matches!(err, Error::Usage(_)) {
        err_out(&recovery(command));
    }
    failure_exit_code(command, err)
}

#[allow(dead_code)]
const _: &str = BACKUP_SUFFIX;

#[cfg(test)]
mod tests {
    use super::*;

    /// The options each command reads, beside the global ones every command takes.
    #[test]
    fn a_command_takes_the_options_its_help_lists_and_no_other() {
        const CAPS: &str = "dry-run max-requests max-tokens";
        let takes = |command: &str| match command {
            "explore" => "depth scope".to_string(),
            "query" => "depth limit".into(),
            "slice" => "backward depth effects forward intra".into(),
            "context" => "brief".into(),
            "refs" => "kind".into(),
            "discover" => format!("embed in regex scope {CAPS}"),
            "embed" => CAPS.into(),
            "overview" | "surface" => "scope".into(),
            "map" => "focus".into(),
            "reproduce" => "out verify".into(),
            "graph" => "depth focus format level".into(),
            "blast" => "base format head".into(),
            "review" => "all format staged".into(),
            "check" => format!("all format min-risk new-since owner rule system1 {CAPS}"),
            "ask" => format!("questions system1 {CAPS}"),
            "triage" => "by note".into(),
            "radar" => format!("base goal head limit scope system1 {CAPS}"),
            "audit" => "refresh".into(),
            "ci" => "base format sarif".into(),
            "report" => "base out".into(),
            "export" => "format out".into(),
            "watch" => "interval".into(),
            "mcp" => "interval watch".into(),
            "install" | "uninstall" => "dry-run global target".into(),
            "index" | "outline" | "show" | "terms" | "deps" | "compare" | "contract" | "guide"
            | "telemetry" => String::new(),
            other => panic!("{other} has no options listed here"),
        };
        for command in command_names() {
            let mut want: Vec<String> = takes(command)
                .split_whitespace()
                .chain(["root", "json", "budget"])
                .map(String::from)
                .collect();
            want.sort();
            let mut got = options_of(command);
            got.sort();
            got.dedup();
            assert_eq!(got, want, "{command}");
        }
    }

    use crate::tmpdir::TmpDir;
    use std::cell::{Cell, RefCell};

    /// A project with a tainted query, which check reads the source of.
    fn project(label: &str) -> TmpDir {
        let root = TmpDir::canonical(label);
        save_app(&root, 0);
        root
    }

    /// Saves app.py with its sink on another line for each n.
    fn save_app(root: &TmpDir, n: usize) {
        let text = format!(
            "from flask import request\n{}\ndef view(cursor):\n    cursor.execute('SELECT ' + request.args.get('n'))\n",
            "\n".repeat(n)
        );
        std::fs::write(root.join("app.py"), text).unwrap();
    }

    fn session_of(
        command: &str,
        root: &TmpDir,
        f: impl Fn(&Session) -> Result<i32>,
    ) -> Result<i32> {
        let argv = [command.to_string()];
        with_session(&parse_args(&argv, root.str()).unwrap(), f)
    }

    fn check_all(s: &Session) -> Result<ops::CheckResult> {
        ops::check(
            s,
            &CheckOptions {
                system1: None,
                all: false,
                rule: None,
                new_since: None,
                owner: None,
                min_risk: 0,
            },
        )
    }

    #[test]
    fn check_answers_about_a_file_saved_before_the_rules_read_it() {
        let root = project("cli-saved-check");
        let (failures, shown) = (RefCell::new(vec![]), RefCell::new(String::new()));
        let code = session_of("check", &root, |s| {
            if failures.borrow().is_empty() && shown.borrow().is_empty() {
                save_app(&root, 3);
            }
            match check_all(s) {
                Ok(r) => *shown.borrow_mut() = render_text(&r.packet, Surface::Cli, None),
                Err(e) => {
                    // the rules report it as plain text, not as Error::Stale
                    assert!(matches!(e, Error::Other(_)), "{e:?}");
                    failures.borrow_mut().push(e.to_string());
                    return Err(e);
                }
            }
            Ok(0)
        });
        assert_eq!(code.unwrap(), 0);
        let failures = failures.into_inner();
        assert_eq!(failures.len(), 1);
        assert!(
            failures[0].contains("status: stale: app.py"),
            "{failures:?}"
        );
        assert!(shown.borrow().contains("app.py:7"), "{}", shown.borrow());
    }

    #[test]
    fn a_file_saved_on_every_attempt_is_stale_after_one_repeat() {
        let root = project("cli-saved-always");
        let attempts = Cell::new(0);
        let e = session_of("check", &root, |s| {
            attempts.set(attempts.get() + 1);
            save_app(&root, attempts.get());
            check_all(s).map(|_| 0)
        })
        .unwrap_err();
        assert!(e.to_string().contains("status: stale: app.py"), "{e}");
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn an_error_with_no_file_saved_is_not_answered_again() {
        let root = project("cli-saved-none");
        let attempts = Cell::new(0);
        let e = session_of("check", &root, |_| {
            attempts.set(attempts.get() + 1);
            Err(Error::Other("no such thing".into()))
        })
        .unwrap_err();
        assert!(
            matches!(&e, Error::Other(m) if m == "no such thing"),
            "{e:?}"
        );
        assert_eq!(attempts.get(), 1);
    }

    const SECRET: &str = "Zq7Kx2mWp9Tn4Rv8Lb3c";

    /// A repository whose keys.ts holds a planted secret: concealing an answer reads it again.
    fn project_with_secret(label: &str) -> TmpDir {
        let root = TmpDir::canonical(label);
        save_keys(&root, "");
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &["commit", "-q", "-m", "chore: init"],
        ] {
            let status = std::process::Command::new("git")
                .args(["-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .current_dir(&*root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        root
    }

    fn save_keys(root: &TmpDir, more: &str) {
        let text = format!("export const apiToken = \"{SECRET}\";\n{more}");
        std::fs::write(root.join("keys.ts"), text).unwrap();
    }

    #[test]
    fn review_is_answered_again_when_a_file_with_a_secret_is_saved_before_concealing() {
        let root = project_with_secret("cli-saved-review");
        let (attempts, stale) = (Cell::new(0), Cell::new(0));
        let code = session_of("review", &root, |s| {
            attempts.set(attempts.get() + 1);
            let r = review(s, ReviewMode::Worktree)?;
            if attempts.get() == 1 {
                save_keys(&root, "export const more = 1;\n");
            }
            conceal(s, r.packet).inspect_err(|e| {
                stale.set(stale.get() + u32::from(matches!(e, Error::Stale(_))))
            })?;
            Ok(0)
        });
        assert_eq!(code.unwrap(), 0);
        assert_eq!((attempts.get(), stale.get()), (2, 1));
    }

    #[test]
    fn index_reports_again_when_a_file_with_a_secret_is_saved_before_the_report() {
        let root = project_with_secret("cli-saved-index");
        let mut session = Session::open(root.str()).unwrap();
        let reports = RefCell::new(vec![]);
        let code = index_then(&mut session, |s, report| {
            reports.borrow_mut().push(report.reextracted.clone());
            if reports.borrow().len() == 1 {
                save_keys(&root, "export const more = 1;\n");
            }
            conceal(s, ops::index_packet(report)).map(|_| 0)
        });
        assert_eq!(code.unwrap(), 0);
        assert_eq!(reports.into_inner(), [["keys.ts"], ["keys.ts"]]);
    }
}
