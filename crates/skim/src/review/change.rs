//! One change under analysis: its diff, blast radius, findings and drift (src/review/change.ts).

use std::collections::HashMap;

use super::drift::{ArchitectureDrift, CoChangeSource, architecture_drift};
use crate::blast::blast::{BlastInputs, BlastReport, blast_radius};
use crate::blast::git::{
    FileDiff, PathMap, Revision, Texts, diff, index_revision, path_map, renames, revision_label,
};
use crate::blast::heads::{Heads, wanted};
use crate::blast::pairs::{Pairs, changed_symbols};
use crate::error::Result;
use crate::git::{Repo, repo_of};
use crate::lang::{is_typescript_family, language_of};
use crate::slice::graph::CallGraph;
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::model::FindingFact;

/// The session state a change analysis reads.
pub struct ChangeContext<'a> {
    pub root: &'a str,
    pub store: &'a Store,
    pub workspace: &'a Workspace,
}

pub struct FindingDiff {
    /// Findings of head that base does not have.
    pub introduced: Vec<FindingFact>,
    /// Findings of base that head no longer has.
    pub resolved: Vec<FindingFact>,
    /// Pairs with a new id but the same rule, file and message: the code moved, the finding did not change.
    pub moved: usize,
}

/// Findings are matched by id first. An id covers the location, so an unmatched head finding whose rule, file
/// and message equal an unmatched base finding is the same finding on shifted lines, not a new one.
pub fn diff_findings(base: &[FindingFact], head: &[FindingFact]) -> FindingDiff {
    let key = |f: &FindingFact| format!("{}\0{}\0{}", f.rule_id, f.location.file, f.message);
    let base_ids: std::collections::HashSet<&str> = base.iter().map(|f| f.id.as_str()).collect();
    let head_ids: std::collections::HashSet<&str> = head.iter().map(|f| f.id.as_str()).collect();
    let left_base: Vec<&FindingFact> = base
        .iter()
        .filter(|f| !head_ids.contains(f.id.as_str()))
        .collect();
    let mut pool: HashMap<String, usize> = HashMap::new();
    for f in &left_base {
        *pool.entry(key(f)).or_default() += 1;
    }
    let mut consumed: HashMap<String, usize> = HashMap::new();
    let mut introduced = Vec::new();
    for f in head {
        if base_ids.contains(f.id.as_str()) {
            continue;
        }
        let k = key(f);
        if pool.get(&k).copied().unwrap_or(0) > consumed.get(&k).copied().unwrap_or(0) {
            *consumed.entry(k).or_default() += 1;
        } else {
            introduced.push(f.clone());
        }
    }
    let moved = consumed.values().sum();
    let mut resolved = Vec::new();
    for f in left_base {
        let k = key(f);
        let left = consumed.get(&k).copied().unwrap_or(0);
        if left == 0 {
            resolved.push(f.clone());
        } else {
            consumed.insert(k, left - 1);
        }
    }
    FindingDiff {
        introduced,
        resolved,
        moved,
    }
}

pub struct Change {
    pub repo: Repo,
    /// Repository paths of the workspace projects as index paths.
    pub paths: PathMap,
    pub base: String,
    pub head: Revision,
    pub diffs: Vec<FileDiff>,
    /// Files git takes for renamed, as (old, new) logical paths.
    pub renames: Vec<(String, String)>,
    /// Which symbol of the changed files is which.
    pub pairs: Pairs,
    pub report: BlastReport,
    /// Findings of the head revision (for the working tree: the current rules on the current index).
    pub head_findings: Vec<FindingFact>,
    pub findings: FindingDiff,
    /// Architecture drift between the base and head indexes (with findings only).
    pub drift: Option<ArchitectureDrift>,
    /// The index of the base commit.
    pub base_store: Store,
    /// The index of a committed or staged head; None for the working tree, whose index is the session's.
    pub head_store: Option<Store>,
}

impl Change {
    /// The index of the head revision: its own, or the session's for the working tree.
    pub fn head<'a>(&'a self, live: &'a Store) -> &'a Store {
        self.head_store.as_ref().unwrap_or(live)
    }
}

/// Blast radius of one change, and with with_findings the finding diff; base (and committed or staged head)
/// indexes and findings come from the per-revision cache.
pub fn analyze_change(
    session: &ChangeContext,
    base: &str,
    head: &Revision,
    with_findings: bool,
) -> Result<Change> {
    let repo = repo_of(session.root)?;
    let paths = path_map(session.workspace, &repo);
    let diffs = diff(&repo, &paths, base, head)?;
    let ws = session.workspace;
    let base_store = index_revision(
        ws,
        &repo,
        &Revision::Commit(base.to_string()),
        "base",
        with_findings,
        None,
    )?;
    let head_owned: Option<Store> = if *head == Revision::Worktree {
        None
    } else {
        Some(index_revision(
            ws,
            &repo,
            head,
            "head",
            with_findings,
            Some(&base_store),
        )?)
    };
    let head_store: &Store = head_owned.as_ref().unwrap_or(session.store);
    let moved = renames(&repo, &paths, base, head)?;
    let before = changed_symbols(&base_store, &diffs, true)?;
    let after = changed_symbols(head_store, &diffs, false)?;
    let cut = wanted(&diffs, &before, &after);
    let tests = session.workspace.config.tests();
    let old = Revision::Commit(base.to_string());
    // the languages whose text says what a file passes on or how it is built; of tests it is hardly asked
    let read = |f: &&String| {
        let lang = language_of(f);
        (is_typescript_family(lang) || matches!(lang, Some("python" | "rust" | "go")))
            && tests.why(f).is_none()
    };
    let of = |side: fn(&FileDiff) -> Option<&String>, more: &[&str]| -> Vec<&str> {
        diffs
            .iter()
            .filter_map(side)
            .filter(|f| read(f) || more.contains(&f.as_str()))
            .map(String::as_str)
            .collect()
    };
    let git = Default::default();
    let old_texts = Texts::new(
        &repo,
        &paths,
        &old,
        of(|d| d.old_path.as_ref(), &cut.0),
        &git,
    );
    let new_texts = Texts::new(
        &repo,
        &paths,
        head,
        of(|d| d.new_path.as_ref(), &cut.1),
        &git,
    );
    let heads = Heads::read((&cut.0, &cut.1), (&before, &after), |in_base, file| {
        if in_base { &old_texts } else { &new_texts }.peek(file)
    });
    let pairs = Pairs::of_change((&base_store, head_store), &before, &after, &moved, heads)?;
    let report = blast_radius(&BlastInputs {
        base: &base_store,
        head: head_store,
        diffs: &diffs,
        pairs: &pairs,
        renamed: moved.len(),
        base_label: base,
        head_label: &revision_label(head),
        is_test: &|file| tests.why(file).is_some(),
        read: &|in_base, file| {
            if in_base {
                old_texts.lines(file)
            } else {
                new_texts.lines(file)
            }
        },
        fetch: &|in_base, files| {
            let texts = if in_base { &old_texts } else { &new_texts };
            texts.fetch(files);
        },
    })?;
    if !with_findings {
        return Ok(Change {
            repo,
            paths,
            base: base.into(),
            head: head.clone(),
            diffs,
            renames: moved,
            pairs,
            report,
            head_findings: vec![],
            findings: FindingDiff {
                introduced: vec![],
                resolved: vec![],
                moved: 0,
            },
            drift: None,
            base_store,
            head_store: head_owned,
        });
    }
    let head_findings = if *head == Revision::Worktree {
        let graph = CallGraph::new(session.store);
        crate::rules::check::run_checks(ws, session.store, &ws.root, &graph, Some(&base_store))?
    } else {
        head_store.list_findings()?
    };
    let drift = architecture_drift(
        &base_store,
        head_store,
        &report.changed_files,
        Some(CoChangeSource {
            repo: &repo,
            base,
            to_logical: &|p| paths.to_logical(p),
        }),
    )?;
    let findings = diff_findings(&base_store.list_findings()?, &head_findings);
    Ok(Change {
        repo,
        paths,
        base: base.into(),
        head: head.clone(),
        diffs,
        renames: moved,
        pairs,
        report,
        head_findings,
        findings,
        drift: Some(drift),
        base_store,
        head_store: head_owned,
    })
}

/// Findings of the base revision (rules of that revision, run on its sources).
pub fn base_findings(session: &ChangeContext, base: &str) -> Result<Vec<FindingFact>> {
    let store = index_revision(
        session.workspace,
        &repo_of(session.root)?,
        &Revision::Commit(base.to_string()),
        "base",
        true,
        None,
    )?;
    Ok(store.list_findings()?)
}
