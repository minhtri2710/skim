//! The operations the CLI and the MCP server share: one session over one workspace, and one packet per question
//! (src/ops.ts).

mod brief;
mod check;
mod context;
mod explore;
mod graph;
mod radar;

pub use brief::brief;
pub use check::{
    AuditResult, BASE_CAVEAT, CheckOptions, CheckResult, assessed_js, audit, blast, blast_next,
    blast_sections, check, head_revision, open_errors, resolve_base, short_rev, signature_lines,
    triage,
};
pub use context::context;
pub use explore::{ExploreDepth, ExploreOptions, explore, guide, terms};
pub use graph::{SliceMode, call_path, neighbors, slice};
pub use radar::{
    CHANGE_COMMITS, GOAL_LIMIT, MAX_GOAL_LIMIT, RADAR_VIEWS, ask, radar, radar_change,
    radar_siblings,
};

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::blast::git::{LineRange, Revision, diff, path_map};
use crate::error::{Error, Result};
use crate::git::{repo_of, try_git};
use crate::index::frontend::Native;
use crate::index::{IndexReport, index_workspace};
use crate::nav::context::ast;
use crate::npath;
use crate::review::change::ChangeContext;
use crate::slice::query::search_symbols;
use crate::slice::stmt::IntraSlice;
use crate::store::{self, Store};
use crate::workspace::{Workspace, load_workspace};
use skim_core::js::{self, Value};
use skim_core::model::{Provenance, SymbolFact};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, Section};

/// A NavContext over a session, with its call graph, bound to the given names.
macro_rules! nav {
    ($session:expr, $graph:ident, $ctx:ident) => {
        let $graph = $crate::slice::graph::CallGraph::new(&$session.store);
        let $ctx =
            $crate::nav::context::NavContext::new(&$session.store, &$session.workspace, &$graph);
    };
}
pub(super) use nav;

/// Replaces what is damaged of the index at root: the index itself, and cached revision indexes, which are built again
/// when they are needed. False when nothing was.
fn mend(root: &str) -> Result<bool> {
    let revisions = crate::blast::git::remove_damaged_revisions(root);
    let Some(repair) = store::Repair::begin(root)? else {
        return Ok(revisions);
    };
    repair.replace(|new| {
        let mut session = Session::new(root, new)?;
        session.refresh()?;
        // sources edited during the long first run
        session.refresh()?;
        Ok(session.store)
    })?;
    Ok(true)
}

/// Damage that SQLite reports again after mend, when it had made this many reports: its own check finds the file sound,
/// or it was damaged once more. Any other error stays as it is, also one that quotes the words of such a report.
fn still_damaged(root: &str, reports: u64, e: Error) -> Error {
    if store::damage_reports() == reports || !store::reports_damage(&e.to_string()) {
        return e;
    }
    let path = npath::join(&[root, store::SKIM_DIR, "skim.db"]);
    Error::Other(format!(
        "{e}: {path} is left as it is, since SQLite's own check finds no damage in it or the damage came back at once: \
         move it away together with skim.db-wal and skim.db-shm, if they are there, and run skim index"
    ))
}

pub type ChangedRanges = Arc<HashMap<String, Vec<LineRange>>>;

/// Facts of one workspace, refreshed incrementally before every read. Every refresh reloads the workspace file and
/// .skim-rules.yaml, so a long-running MCP server sees edits to either.
pub struct Session {
    pub root: String,
    pub store: Store,
    pub workspace: Workspace,
    /// The generation of the indexed facts (meta.generation, advanced in the transaction that changes them, by
    /// whichever connection): what was derived from another generation is stale.
    generation: Cell<u64>,
    /// A damaged index is replaced at most once per command or request (see mending).
    mended: bool,
    changes: Mutex<Option<(String, ChangedRanges)>>,
}

impl Session {
    /// A session over the index of the workspace at root, which is replaced first when it is damaged.
    pub fn open(root: &str) -> Result<Session> {
        match store::open(root) {
            Err(e) if store::reports_damage(&e.to_string()) => {
                mend(root)?;
                let reports = store::damage_reports();
                let store =
                    store::open(root).map_err(|e| still_damaged(root, reports, e.into()))?;
                let mut session = Session::new(root, store)?;
                session.mended = true;
                Ok(session)
            }
            opened => Session::new(root, opened?),
        }
    }

    pub fn new(root: &str, store: Store) -> Result<Session> {
        Ok(Session {
            root: root.to_string(),
            store,
            workspace: load_workspace(root)?,
            generation: Cell::new(0),
            mended: false,
            changes: Mutex::new(None),
        })
    }

    /// A session over a store and workspace the caller already holds, at the generation of the facts it read.
    pub fn at(root: &str, store: Store, workspace: Workspace, generation: u64) -> Session {
        Session {
            root: root.to_string(),
            store,
            workspace,
            generation: Cell::new(generation),
            mended: false,
            changes: Mutex::new(None),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    /// Runs f over one read snapshot of the index when the index already equals the workspace on disk, at the
    /// generation of the facts that snapshot holds; Ok(None) when it must be written first (refresh a session that
    /// may write, then ask again). Takes no write lock, so it works on a read-only connection and is not held up by
    /// a long writer.
    pub fn read_current<R>(&mut self, f: impl FnOnce(&Session) -> Result<R>) -> Result<Option<R>> {
        self.workspace = load_workspace(&self.root)?;
        let this: &Session = self;
        this.store.transaction(|| -> Result<Option<R>> {
            let Some(report) = crate::index::read_current(&this.workspace, &this.store, &Native)?
            else {
                return Ok(None);
            };
            this.generation.set(report.generation);
            f(this).map(Some)
        })
    }

    /// Starts a request of a long-running session: what an earlier one repaired does not count for it.
    pub fn begin_request(&mut self) {
        self.mended = false;
    }

    /// Runs f. When it meets damage in the index, the index is replaced, and f runs once more if may_repeat still
    /// allows it then (nothing printed, written elsewhere or sent). An index that turns out to be sound is kept, and
    /// the error of f stands if it comes again.
    pub fn mending<R>(
        &mut self,
        may_repeat: impl Fn() -> bool,
        mut f: impl FnMut(&mut Session) -> Result<R>,
    ) -> Result<R> {
        let failed = match f(self) {
            Err(e) if !self.mended && store::reports_damage(&e.to_string()) => e,
            r => return r,
        };
        self.mended = true;
        let replaced = mend(&self.root)?;
        let reports = store::damage_reports();
        self.store = store::open(&self.root)?;
        *self.changes.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.refresh()
            .map_err(|e| still_damaged(&self.root, reports, e))?;
        if may_repeat() {
            f(self).map_err(|e| still_damaged(&self.root, reports, e))
        } else if replaced {
            Err(Error::Other(
                "the index was damaged and is rebuilt now: run the command again (it is not repeated by itself, as it \
                 may already have sent, written or printed something)"
                    .into(),
            ))
        } else {
            Err(failed)
        }
    }

    pub fn refresh(&mut self) -> Result<IndexReport> {
        self.workspace = load_workspace(&self.root)?;
        let report = index_workspace(&self.workspace, &self.store, &Native)?;
        self.generation.set(report.generation);
        Ok(report)
    }

    /// Runs f with a navigation context over this session's store, workspace and call graph.
    pub fn with_nav<R>(&self, f: impl FnOnce(&crate::nav::context::NavContext) -> R) -> R {
        nav!(self, graph, ctx);
        f(&ctx)
    }

    pub fn change_context(&self) -> ChangeContext<'_> {
        ChangeContext {
            root: &self.root,
            store: &self.store,
            workspace: &self.workspace,
        }
    }

    /// The lines changed against HEAD (staged, unstaged, untracked) per file. Cached per index generation and HEAD;
    /// outside git or before the first commit nothing is changed.
    fn changed_ranges(&self) -> Result<Option<ChangedRanges>> {
        let Some(head) = try_git(
            &self.root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        )?
        else {
            return Ok(None);
        };
        let key = format!("{}|{head}", self.generation());
        let mut cache = self.changes.lock().expect("changes cache");
        if cache.as_ref().map(|c| c.0 != key).unwrap_or(true) {
            let mut ranges: HashMap<String, Vec<LineRange>> = HashMap::new();
            match repo_of(&self.root) {
                Ok(repo) => match diff(
                    &repo,
                    &path_map(&self.workspace, &repo),
                    &head,
                    &Revision::Worktree,
                ) {
                    Ok(diffs) => {
                        for d in diffs {
                            if let Some(p) = d.new_path {
                                ranges.insert(p, d.new_ranges);
                            }
                        }
                    }
                    Err(crate::git::GitError::Failed(_)) => {}
                    Err(e) => return Err(e.into()),
                },
                Err(crate::git::GitError::Failed(_)) => {}
                Err(e) => return Err(e.into()),
            }
            *cache = Some((key, Arc::new(ranges)));
        }
        Ok(cache.as_ref().map(|c| c.1.clone()))
    }

    /// Whether a symbol overlaps uncommitted changes.
    pub fn changed(&self) -> Result<impl Fn(&SymbolFact) -> bool + use<>> {
        let ranges = self.changed_ranges()?;
        Ok(move |s: &SymbolFact| {
            ranges
                .as_ref()
                .and_then(|r| r.get(&s.file))
                .is_some_and(|rs| {
                    rs.iter()
                        .any(|r| r.start <= s.range.end_line && r.end >= s.range.start_line)
                })
        })
    }
}

pub fn st(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

pub fn num(n: usize) -> Value {
    Value::Number(n as f64)
}

pub fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

pub(super) fn ev(p: &Provenance) -> EvidenceSource {
    EvidenceSource::new(&p.source, p.confidence)
}

pub(super) fn n(x: f64) -> String {
    js::number_to_string(x)
}

pub(super) fn intra_lines(s: &IntraSlice) -> Vec<String> {
    let mut lines: Vec<String> = s
        .lines
        .iter()
        .map(|l| {
            format!(
                "{:>4}{} [{}] {}",
                l.start_line,
                if l.end_line != l.start_line {
                    format!("-{}", l.end_line)
                } else {
                    String::new()
                },
                l.reason.as_str(),
                l.text
            )
        })
        .collect();
    if !s.inputs.is_empty() {
        lines.push(format!("inputs from outside: {}", s.inputs.join(", ")));
    }
    lines
}

pub(super) fn step(tool: &'static str, args: Vec<(&str, Value)>) -> NextStep {
    NextStep::new(tool, args)
}

pub(super) fn packet(
    title: String,
    sections: Vec<Section>,
    evidence: Vec<EvidenceSource>,
    caveats: Vec<String>,
    next: Vec<NextStep>,
    data: Value,
) -> Packet {
    Packet {
        title,
        sections,
        evidence,
        caveats,
        next,
        data,
    }
}

pub(super) fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

// ---------------------------------------------------------------- index, search

pub fn index_packet(r: &IndexReport) -> Packet {
    let mut sections = vec![Section::new(
        "Summary",
        vec![
            format!(
                "files: {} scanned, {} re-extracted, {} removed",
                r.scanned,
                r.reextracted.len(),
                r.removed.len()
            ),
            format!(
                "facts: {} symbols, {} edges, {} effects, {} entry points",
                r.symbols, r.edges, r.effects, r.entry_points
            ),
            format!(
                "services: {}, routes: {}, cross-service links: {}",
                r.services, r.routes, r.links
            ),
        ],
    )];
    if !r.reextracted.is_empty() {
        sections.push(Section::new("Re-extracted", r.reextracted.clone()));
    }
    if !r.removed.is_empty() {
        sections.push(Section::new("Removed", r.removed.clone()));
    }
    packet(
        "index".into(),
        sections,
        vec![],
        r.warnings.iter().chain(&r.caveats).cloned().collect(),
        vec![step("check", vec![]), step("guide", vec![])],
        r.to_js(),
    )
}

pub fn symbol_search(session: &Session, query: &str, limit: i64) -> Result<Packet> {
    let (hits, total) = search_symbols(&session.store, query, limit, "")?;
    let shown = hits.len() as i64;
    let lines: Vec<String> = if hits.is_empty() {
        vec!["no matches".into()]
    } else {
        hits.iter()
            .map(|h| {
                format!(
                    "{}  [{}{}] lines {}{}",
                    h.target,
                    h.kind,
                    if h.exported { ", exported" } else { "" },
                    h.lines,
                    if h.signature.is_empty() {
                        String::new()
                    } else {
                        format!("  {}", h.signature)
                    }
                )
            })
            .collect()
    };
    let next = match hits.first() {
        Some(f) => vec![
            step("context", vec![("target", st(f.target.clone()))]),
            step(
                "outline",
                vec![(
                    "file",
                    st(f.target[..f.target.rfind(':').unwrap_or(f.target.len())].to_string()),
                )],
            ),
        ],
        None => vec![],
    };
    Ok(packet(
        format!("symbols matching \"{query}\""),
        vec![
            Section::new(
                format!(
                    "Matches ({})",
                    if total > shown {
                        format!("{shown} of {total}")
                    } else {
                        shown.to_string()
                    }
                ),
                lines,
            )
            .items(&[], 0, 0..hits.len()),
        ],
        if hits.is_empty() { vec![] } else { vec![ast()] },
        if total > shown {
            vec![format!(
                "{} more matches beyond the limit of {limit}; raise --limit or refine the query",
                total - shown
            )]
        } else {
            vec![]
        },
        next,
        Value::Array(hits.iter().map(|h| h.to_js()).collect()),
    ))
}
