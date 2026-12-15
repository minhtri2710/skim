//! Keeps the index of a session current by polling, not file system events (on macOS FSEvents drops events and lags
//! under load). Indexes once at start, then each tick compares (path, size, mtime) of the watched paths with the
//! previous tick; a change reindexes incrementally after DEBOUNCE_MS without further changes, where the Merkle
//! hashes decide what is re-extracted (src/watch.ts).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::config::RULES_FILE;
use crate::index::IndexReport;
use crate::npath;
use crate::workspace::{WORKSPACE_FILE, discover_files, load_workspace};

pub const DEFAULT_INTERVAL_MS: u64 = 500;
pub const MIN_INTERVAL_MS: u64 = 100;
/// Quiet time after the last seen change before reindexing, so a burst of saves reindexes once.
const DEBOUNCE_MS: u64 = 300;
/// Ticks between rediscoveries (git ls-files or a walk); in between only the known paths are stat'ed.
const REDISCOVER_EVERY: u64 = 10;
/// Granularity of the sleep, so a stop request is seen quickly.
const SLICE_MS: u64 = 20;

/// Absolute paths polled every tick: the discovered files (the same discovery and excludes as indexing), every
/// directory holding one (adding or removing a file changes its directory's mtime), the project roots, and the
/// workspace and rules files.
fn watched_paths(root: &str) -> Result<Vec<String>, String> {
    let ws = load_workspace(root)?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut paths: Vec<String> = Vec::new();
    fn add(p: String, seen: &mut HashSet<String>, paths: &mut Vec<String>) {
        if seen.insert(p.clone()) {
            paths.push(p);
        }
    }
    for p in [
        ws.root.clone(),
        npath::join(&[&ws.root, WORKSPACE_FILE]),
        npath::join(&[&ws.root, RULES_FILE]),
    ] {
        add(p, &mut seen, &mut paths);
    }
    for p in &ws.projects {
        add(p.root.clone(), &mut seen, &mut paths);
        for f in discover_files(&ws, p)? {
            let abs = npath::join(&[&p.root, &f]);
            add(abs.clone(), &mut seen, &mut paths);
            let mut d = npath::dirname(&abs);
            while d.len() > p.root.len() && !seen.contains(&d) {
                add(d.clone(), &mut seen, &mut paths);
                d = npath::dirname(&d);
            }
        }
    }
    Ok(paths)
}

type Snapshot = HashMap<String, String>;

fn snapshot(paths: &[String]) -> Snapshot {
    paths
        .iter()
        .map(|p| {
            let state = match std::fs::metadata(p) {
                Ok(m) => format!(
                    "{}:{}",
                    m.len(),
                    m.modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos())
                ),
                Err(_) => "missing".to_string(),
            };
            (p.clone(), state)
        })
        .collect()
}

fn names(files: &[String]) -> String {
    let shown = files
        .iter()
        .take(10)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if files.len() > 10 {
        format!("{shown}, +{} more", files.len() - 10)
    } else {
        shown
    }
}

fn watch_summary(r: &IndexReport) -> String {
    let mut parts = vec![format!(
        "{} re-extracted{}",
        r.reextracted.len(),
        if r.reextracted.is_empty() {
            String::new()
        } else {
            format!(" ({})", names(&r.reextracted))
        }
    )];
    if !r.removed.is_empty() {
        parts.push(format!(
            "{} removed ({})",
            r.removed.len(),
            names(&r.removed)
        ));
    }
    format!(
        "reindexed {} files: {}; {} symbols, {} edges",
        r.scanned,
        parts.join(", "),
        r.symbols,
        r.edges
    )
}

/// Polls until stopped(); refresh reindexes the session. Summaries and errors go to log.
pub fn watch_loop(
    root: &str,
    interval_ms: u64,
    stopped: &dyn Fn() -> bool,
    mut refresh: impl FnMut() -> Result<IndexReport, String>,
    log: &dyn Fn(&str),
) {
    let mut paths = watched_paths(root).unwrap_or_default();
    let mut base = snapshot(&paths);
    let mut last_error = String::new();
    let mut tick: u64 = 0;
    // before the first round the index is stale by definition
    let mut force = true;
    let mut dirty_at: Option<Instant> = None;
    let mut first = true;
    let interval = Duration::from_millis(interval_ms);
    let debounce = Duration::from_millis(DEBOUNCE_MS);
    while !stopped() {
        let wait = if force {
            Duration::ZERO
        } else {
            match dirty_at {
                None => interval,
                Some(at) => interval.min((at + debounce).saturating_duration_since(Instant::now())),
            }
        };
        let until = Instant::now() + wait;
        while Instant::now() < until && !stopped() {
            std::thread::sleep(
                Duration::from_millis(SLICE_MS)
                    .min(until.saturating_duration_since(Instant::now())),
            );
        }
        if stopped() {
            break;
        }
        tick += 1;
        let round = (|| -> Result<(), String> {
            if tick.is_multiple_of(REDISCOVER_EVERY) {
                paths = watched_paths(root)?;
            }
            let next = snapshot(&paths);
            if base != next {
                base = next;
                dirty_at = Some(Instant::now());
            }
            if force || dirty_at.is_some_and(|at| at.elapsed() >= debounce) {
                force = false;
                dirty_at = None;
                // the baseline is taken before reindexing, so edits made while it runs trigger another round
                paths = watched_paths(root)?;
                base = snapshot(&paths);
                let report = refresh()?;
                if first || !report.reextracted.is_empty() || !report.removed.is_empty() {
                    log(&watch_summary(&report));
                }
                first = false;
            }
            Ok(())
        })();
        match round {
            Ok(()) => last_error.clear(),
            Err(message) => {
                if message != last_error {
                    log(&format!("error: {message}"));
                }
                last_error = message;
            }
        }
    }
}
