//! Function summaries of the taint analyzers: what a run of a function yields for exact argument values, and the
//! hits it made. A summary exists only for a function some root reached (demand-driven) and lives as long as the
//! analyzer family that made it (one compiler program, or one worker of a check run): nothing is kept between runs or
//! shared between sessions. What a summary depends on is fixed for that lifetime: the rules, the resolved call
//! edges and the source text of the run; the run's arguments, receiver and call depth are in its key. Each summary
//! also lists the files its subtree read: the dependencies of any result that used it, which the check cache keeps
//! with the file's findings (rules/cache.rs).
//!
//! Two stores. The memo is the analyzed file's: every run walked or reused since the file began, reused whatever
//! its subtree (the behavior of the per-file memo this replaces). The shared store holds the runs that are a pure
//! function of their key: no recursion or depth cut below them, no cut run reused, no failure, a bounded subtree.
//! A shared summary stands for a walk in a later file only where the walk would give the same result: the subtree
//! meets no depth limit from the call's depth, none of its functions is running higher up (recursion) and none has a
//! memo entry yet (a walk would reuse that one). Its hits replay under the frames of the call that reuses it, so a
//! file's findings do not depend on which files were analyzed before it, or on which thread.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use super::taint_model::{Frame, TaintHit};

/// Runs of a subtree a shared summary may hold; a bigger one is not shared.
const MAX_MEMBERS: usize = 64;
/// Shared summaries kept before the store starts over.
const MAX_SHARED: usize = 20_000;

struct Entry<R> {
    run: R,
    /// The subtree's hits with the frames from the callee down; the reusing call's frames go in front.
    hits: Vec<TaintHit>,
    /// Files whose code or declarations the subtree read.
    files: BTreeSet<String>,
    /// The runs of the subtree below this one, by key.
    members: Vec<(String, Rc<Entry<R>>)>,
    /// Levels of nested runs below this one.
    height: usize,
    /// A pure function of its key.
    clean: bool,
    /// Depth of the call that ran it; the depth limit cut the run or one it reused.
    depth: usize,
    truncated: bool,
}

/// What a run being walked has collected so far.
struct Acc<R> {
    hits: Vec<TaintHit>,
    files: BTreeSet<String>,
    members: Vec<(String, Rc<Entry<R>>)>,
    height: usize,
    cut: bool,
}

impl<R> Acc<R> {
    fn new(file: &str) -> Self {
        Acc {
            hits: Vec::new(),
            files: BTreeSet::from([file.to_string()]),
            members: Vec::new(),
            height: 0,
            cut: false,
        }
    }

    /// Takes in a finished or reused run below this one.
    fn take(&mut self, key: &str, e: &Rc<Entry<R>>, impure: bool) {
        self.files.extend(e.files.iter().cloned());
        self.height = self.height.max(e.height + 1);
        self.cut |= impure;
        for m in e
            .members
            .iter()
            .chain(std::iter::once(&(key.to_string(), e.clone())))
        {
            if self.members.iter().all(|(k, _)| *k != m.0) {
                if self.members.len() >= MAX_MEMBERS {
                    self.cut = true;
                    return;
                }
                self.members.push(m.clone());
            }
        }
    }
}

/// What a reused summary gives the caller.
pub struct Reused<R> {
    pub run: R,
    /// The depth limit cut it: the caller's own run is cut short too.
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Runs walked, summaries reused in the file that made them, and in a later file.
    pub walked: usize,
    pub reused_in_file: usize,
    pub reused_across_files: usize,
}

pub struct Summaries<R> {
    max_depth: usize,
    memo: HashMap<String, Rc<Entry<R>>>,
    shared: HashMap<String, Rc<Entry<R>>>,
    active: HashSet<String>,
    accs: Vec<Acc<R>>,
    /// Files the current file's analysis read.
    walked: BTreeSet<String>,
    pub stats: Stats,
}

fn replayed(hits: &[TaintHit], frames: &[Frame]) -> Vec<TaintHit> {
    hits.iter()
        .map(|h| {
            let mut all = frames.to_vec();
            all.extend(h.frames.iter().cloned());
            TaintHit {
                frames: all,
                ..h.clone()
            }
        })
        .collect()
}

impl<R: Clone> Summaries<R> {
    pub fn new(max_depth: usize) -> Self {
        Summaries {
            max_depth,
            memo: HashMap::new(),
            shared: HashMap::new(),
            active: HashSet::new(),
            accs: Vec::new(),
            walked: BTreeSet::new(),
            stats: Stats::default(),
        }
    }

    /// A file's analysis starts: nothing of the last file's memo applies.
    pub fn begin_file(&mut self) {
        self.memo.clear();
        self.active.clear();
        self.accs.clear();
        self.walked.clear();
    }

    /// The files the current file's analysis read: those of every function it ran, reused or walked, and every file
    /// touched.
    pub fn walked(&self) -> &BTreeSet<String> {
        &self.walked
    }

    /// The run in progress read something of a file (a callee's declaration it did not run, say).
    pub fn touch(&mut self, file: &str) {
        self.walked.insert(file.to_string());
        if let Some(a) = self.accs.last_mut() {
            a.files.insert(file.to_string());
        }
    }

    pub fn shared_len(&self) -> usize {
        self.shared.len()
    }

    pub fn is_active(&self, key: &str) -> bool {
        self.active.contains(key)
    }

    /// A call that is not followed (recursion, the depth limit): the run it is in is no longer a function of its key.
    pub fn cut(&mut self) {
        if let Some(a) = self.accs.last_mut() {
            a.cut = true;
        }
    }

    /// A hit the walk made, before it joins the file's list.
    pub fn record(&mut self, hit: &TaintHit) {
        if let Some(a) = self.accs.last_mut() {
            a.hits.push(hit.clone());
        }
    }

    fn fits(&self, e: &Entry<R>, frames: &[Frame]) -> bool {
        frames.len() + e.height < self.max_depth
            && e.members.iter().all(|(k, _)| !self.active.contains(k))
    }

    /// The summary standing for a run at frames, if one applies. key identifies the run within one file; ident
    /// (everything the run's inputs say) identifies it across files. A shared summary made in an earlier file adds
    /// its hits (under frames) to hits, the file's list; a run of this file already did.
    pub fn lookup(
        &mut self,
        key: &str,
        ident: &str,
        frames: &[Frame],
        hits: &mut Vec<TaintHit>,
    ) -> Option<Reused<R>> {
        if let Some(e) = self.memo.get(key).cloned() {
            if e.truncated && frames.len() < e.depth {
                return None;
            }
            self.stats.reused_in_file += 1;
            self.walked.extend(e.files.iter().cloned());
            let impure = !(e.clean && self.fits(&e, frames));
            let again = replayed(&e.hits, frames);
            if let Some(a) = self.accs.last_mut() {
                a.hits.extend(again);
                a.take(key, &e, impure);
            }
            return Some(Reused {
                run: e.run.clone(),
                truncated: e.truncated,
            });
        }
        let e = self.shared.get(ident).cloned()?;
        if !self.fits(&e, frames) || e.members.iter().any(|(k, _)| self.memo.contains_key(k)) {
            return None;
        }
        self.stats.reused_across_files += 1;
        self.walked.extend(e.files.iter().cloned());
        let replay = replayed(&e.hits, frames);
        hits.extend(replay.iter().cloned());
        for (k, m) in &e.members {
            self.memo.insert(k.clone(), m.clone());
        }
        let own = Rc::new(Entry {
            run: e.run.clone(),
            hits: e.hits.clone(),
            files: e.files.clone(),
            members: e.members.clone(),
            height: e.height,
            clean: true,
            depth: frames.len(),
            truncated: false,
        });
        self.memo.insert(key.to_string(), own.clone());
        if let Some(a) = self.accs.last_mut() {
            a.hits.extend(replay);
            a.take(key, &own, false);
        }
        Some(Reused {
            run: e.run.clone(),
            truncated: false,
        })
    }

    /// A walk of the function with this key, whose code is in file, starts.
    pub fn enter(&mut self, key: &str, file: &str) {
        self.active.insert(key.to_string());
        self.walked.insert(file.to_string());
        self.accs.push(Acc::new(file));
    }

    /// The run entered last is done; it joins the memo and, when pure, the shared store. truncated: the depth limit
    /// cut it or a run it reused. failed: the analysis met an error while it ran.
    pub fn finish(
        &mut self,
        key: &str,
        ident: String,
        run: R,
        frames: &[Frame],
        truncated: bool,
        failed: bool,
    ) {
        self.active.remove(key);
        let a = self.accs.pop().expect("a run in progress");
        self.stats.walked += 1;
        let depth = frames.len();
        let e = Rc::new(Entry {
            run,
            hits: a
                .hits
                .iter()
                .map(|h| TaintHit {
                    frames: h.frames.get(depth..).unwrap_or_default().to_vec(),
                    ..h.clone()
                })
                .collect(),
            files: a.files,
            members: a.members,
            height: a.height,
            clean: !a.cut && !truncated && !failed,
            depth,
            truncated,
        });
        self.memo.insert(key.to_string(), e.clone());
        if e.clean {
            if self.shared.len() >= MAX_SHARED {
                self.shared.clear();
            }
            self.shared.insert(ident, e.clone());
        }
        if let Some(p) = self.accs.last_mut() {
            p.hits.extend(a.hits);
            p.take(key, &e, !e.clean);
        }
    }
}
