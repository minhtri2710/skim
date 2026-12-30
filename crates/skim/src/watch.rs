//! Keeps the index of a session warm. File system events (FSEvents, inotify, ... through notify) wake it; a burst of
//! them is coalesced into one refresh QUIET_MS after its last event and at most MAX_DELAY_MS after its first. A refresh
//! every interval reconciles what no event shows: events the system dropped, inputs outside the watched roots (a
//! tsconfig extended from elsewhere, git's index and excludes, an LSP server on PATH), a watcher that could not start
//! and a refresh that failed. Each refresh is a full incremental plan, so an event decides only when to look, never
//! what is current; reads plan for themselves in their own snapshot and never trust the watcher, since no event is
//! not proof of no change (delivery lags the write, and not every input is watched).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{
    Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError, channel, sync_channel,
};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode, MetadataKind, ModifyKind};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::index::IndexReport;
use crate::workspace::{NEVER, load_workspace};

/// Default time between reconciling refreshes: a refresh plans the whole workspace (about 0.2 s on 6,000 files).
pub const DEFAULT_INTERVAL_MS: u64 = 10_000;
pub const MIN_INTERVAL_MS: u64 = 100;
/// Quiet time after the last event of a burst before refreshing, so a save of several files refreshes once.
const QUIET_MS: u64 = 200;
/// Longest a burst that does not stop defers its refresh.
const MAX_DELAY_MS: u64 = 2_000;
/// Time before a failed refresh is tried again, when the interval is longer.
const RETRY_MS: u64 = 1_000;
/// Longest the loop waits without looking at stopped().
const SLICE_MS: u64 = 50;
/// Time a watcher may take to start before the log says that changes are found by the interval only.
const START_NOTICE_MS: u64 = 5_000;

/// Directories whose events wake no refresh: those discovery never lists (workspace::NEVER, among them .skim, which
/// a refresh writes), and git's internals, which git rewrites on its own; a discovery change only git's index shows
/// (git add -f, git rm --cached) waits for reconciliation.
fn ignored_dir(name: &std::ffi::OsStr) -> bool {
    name == ".git" || NEVER.iter().any(|d| name == *d)
}

/// The roots to watch: the workspace root and every project root outside it.
fn roots_of(root: &str) -> Result<Vec<PathBuf>, String> {
    let ws = load_workspace(root)?;
    let mut roots = vec![PathBuf::from(&ws.root)];
    for p in &ws.projects {
        let r = PathBuf::from(&p.root);
        if !roots.iter().any(|w| r.starts_with(w)) {
            roots.push(r);
        }
    }
    Ok(roots)
}

/// Whether a path lies in an ignored directory below one of the roots.
fn ignored(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|r| {
        path.strip_prefix(r)
            .is_ok_and(|rel| rel.components().any(|c| ignored_dir(c.as_os_str())))
    })
}

/// Whether an event can change what a refresh finds: any event on a path outside the ignored directories but a read
/// (inotify's open, access and close without writing) or an access time, which the files a refresh reads get, so a
/// refresh never wakes the next one.
fn relevant(event: &Event, roots: &[PathBuf]) -> bool {
    let kind = match event.kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_)
        | EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => false,
        _ => true,
    };
    kind && (event.paths.is_empty() || event.paths.iter().any(|p| !ignored(p, roots)))
}

/// Hands an event of the watcher to the loop. A pending wake covers every change until the next full plan. Never block
/// the OS callback.
fn deliver(
    event: notify::Result<Event>,
    watched: &[PathBuf],
    tx: &SyncSender<notify::Result<Event>>,
) {
    if event
        .as_ref()
        .ok()
        .is_none_or(|e| e.need_rescan() || relevant(e, watched))
    {
        let _ = tx.try_send(event);
    }
}

fn subscribe(
    roots: &[PathBuf],
    tx: SyncSender<notify::Result<Event>>,
) -> Result<RecommendedWatcher, String> {
    let watched = roots.to_vec();
    let mut watcher = RecommendedWatcher::new(
        move |event: notify::Result<Event>| deliver(event, &watched, &tx),
        notify::Config::default().with_follow_symlinks(false),
    )
    .map_err(|e| e.to_string())?;
    let mut paths = watcher.paths_mut();
    for r in roots {
        paths
            .add(r, RecursiveMode::Recursive)
            .map_err(|e| format!("{}: {e}", r.display()))?;
    }
    paths.commit().map_err(|e| e.to_string())?;
    Ok(watcher)
}

/// When the next refresh is due: at once when forced, QUIET_MS after the last event of a burst but at most
/// MAX_DELAY_MS after its first, and otherwise one interval after the last refresh started.
struct Due {
    interval: Duration,
    reconcile: Instant,
    /// First and last relevant event since the last refresh started.
    burst: Option<(Instant, Instant)>,
}

impl Due {
    fn new(interval: Duration, now: Instant) -> Due {
        Due {
            interval,
            reconcile: now,
            burst: None,
        }
    }

    fn event(&mut self, now: Instant) {
        self.burst = Some(self.burst.map_or((now, now), |(first, _)| (first, now)));
    }

    /// Due now: a new watcher missed what changed before it listened.
    fn force(&mut self, now: Instant) {
        self.reconcile = self.reconcile.min(now);
    }

    fn at(&self) -> Instant {
        let quiet = Duration::from_millis(QUIET_MS);
        let max = Duration::from_millis(MAX_DELAY_MS);
        match self.burst {
            Some((first, last)) => self.reconcile.min((last + quiet).min(first + max)),
            None => self.reconcile,
        }
    }

    /// A refresh starts: what happened before it is what it finds.
    fn started(&mut self, now: Instant) {
        self.burst = None;
        self.reconcile = now + self.interval;
    }

    /// The refresh failed: what it should have found is not in the index, so it is tried again soon.
    fn failed(&mut self, now: Instant) {
        self.reconcile = self
            .reconcile
            .min(now + self.interval.min(Duration::from_millis(RETRY_MS)));
    }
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

/// Notes an event received at now in due. Dropped events (an overflowing queue, a kernel or user drop) and watcher
/// errors may hide any change, so they wake a refresh like a change does, coalesced with the burst they come in.
fn take(
    e: notify::Result<Event>,
    due: &mut Due,
    roots: &[PathBuf],
    now: Instant,
    log: &dyn Fn(&str),
) {
    match e {
        Ok(ev) if ev.need_rescan() => {
            log("the file system dropped events; reindexing");
            due.event(now);
        }
        Ok(ev) => {
            if relevant(&ev, roots) {
                due.event(now);
            }
        }
        Err(e) => {
            log(&format!("file system events: {e}; reindexing"));
            due.event(now);
        }
    }
}

/// What the loop waits on: a clock and the events of the watched roots. The system's is the monotonic clock and a
/// file system watcher; a test's drives virtual time and decides which events arrive, late or never.
trait Host {
    fn now(&self) -> Instant;
    /// The next event, waiting at most timeout for it.
    fn recv(&mut self, timeout: Duration) -> Option<notify::Result<Event>>;
    /// An event already delivered, without waiting.
    fn try_recv(&mut self) -> Option<notify::Result<Event>>;
    /// Asks for a watcher of the roots of the workspace at root, without waiting for it.
    fn follow(&mut self, root: &str);
    /// Whether the watcher asked for has started since the last call: a change made before it was listening is only
    /// found by a refresh that starts after it.
    fn arrived(&mut self, log: &dyn Fn(&str)) -> bool;
    /// The roots watched now.
    fn roots(&self) -> &[PathBuf];
}

/// A start the loop asks for: its number and the roots to watch.
type Request = (u64, Vec<PathBuf>);
/// How the start of that number ended.
type Started = (u64, Result<(), String>);

/// Starts and drops the watchers, on a thread of its own, since both may wait for the system without a limit: notify
/// waits until FSEvents accepts a stream and until it has ended one. One watcher at a time, of the newest request. Ends
/// when the requests do; nobody waits for it.
fn start_watchers<W>(
    requests: &Receiver<Request>,
    started: &Sender<Started>,
    mut start: impl FnMut(&[PathBuf]) -> Result<W, String>,
) {
    let mut watcher = None;
    while let Ok(mut request) = requests.recv() {
        while let Ok(newer) = requests.try_recv() {
            request = newer;
        }
        drop(watcher.take());
        let (number, roots) = request;
        let result = start(&roots).map(|w| watcher = Some(w));
        if started.send((number, result)).is_err() {
            return;
        }
    }
}

#[derive(PartialEq)]
enum Start {
    /// Not asked for, or failed: the next follow asks.
    Needed,
    Pending(Instant),
    Done,
}

/// The loop's side of start_watchers: which roots it asked for and what came of it.
struct Watching {
    requests: Sender<Request>,
    started: Receiver<Started>,
    roots: Vec<PathBuf>,
    /// The number of the last request; the answer to an earlier one is of roots no longer wanted.
    number: u64,
    start: Start,
    /// Why the last start failed, logged once.
    failure: String,
    /// The log said that the start is pending for long.
    noticed: bool,
}

impl Watching {
    fn new(requests: Sender<Request>, started: Receiver<Started>) -> Watching {
        Watching {
            requests,
            started,
            roots: Vec::new(),
            number: 0,
            start: Start::Needed,
            failure: String::new(),
            noticed: false,
        }
    }

    /// Asks for a watcher of the roots unless they have one or it is pending.
    fn follow(&mut self, roots: Vec<PathBuf>, now: Instant) {
        if self.start != Start::Needed && roots == self.roots {
            return;
        }
        self.roots = roots;
        self.number += 1;
        // without the thread no answer comes either, which arrived reports
        let _ = self.requests.send((self.number, self.roots.clone()));
        if !matches!(self.start, Start::Pending(_)) {
            self.start = Start::Pending(now);
        }
    }

    fn arrived(&mut self, now: Instant, log: &dyn Fn(&str)) -> bool {
        let Start::Pending(since) = self.start else {
            return false;
        };
        let failure = loop {
            match self.started.try_recv() {
                Ok((number, _)) if number != self.number => {}
                Ok((_, Ok(()))) => {
                    self.start = Start::Done;
                    self.failure.clear();
                    self.noticed = false;
                    return true;
                }
                Ok((_, Err(e))) => break e,
                Err(TryRecvError::Disconnected) => break "its thread ended".to_string(),
                Err(TryRecvError::Empty) => {
                    if !self.noticed && now - since >= Duration::from_millis(START_NOTICE_MS) {
                        self.noticed = true;
                        log(
                            "the system has not started file system events yet; until it does, changes are found \
                             every interval",
                        );
                    }
                    return false;
                }
            }
        };
        self.start = Start::Needed;
        if failure != self.failure {
            log(&format!(
                "file system events unavailable ({failure}); changes are found every interval"
            ));
        }
        self.failure = failure;
        false
    }
}

/// The monotonic clock and the watcher of the current roots, if it could start.
struct System {
    rx: Receiver<notify::Result<Event>>,
    watching: Watching,
}

impl System {
    fn new() -> System {
        System::starting(sync_channel(1), subscribe)
    }

    /// A host whose watchers start starts, to deliver to the channel.
    fn starting<W>(
        (tx, rx): (
            SyncSender<notify::Result<Event>>,
            Receiver<notify::Result<Event>>,
        ),
        start: impl Fn(&[PathBuf], SyncSender<notify::Result<Event>>) -> Result<W, String>
        + Send
        + 'static,
    ) -> System {
        let (requests, asked) = channel();
        let (answer, started) = channel();
        std::thread::spawn(move || {
            start_watchers(&asked, &answer, |roots| start(roots, tx.clone()));
        });
        System {
            rx,
            watching: Watching::new(requests, started),
        }
    }
}

impl Host for System {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn recv(&mut self, timeout: Duration) -> Option<notify::Result<Event>> {
        match self.rx.recv_timeout(timeout) {
            Ok(e) => Some(e),
            Err(RecvTimeoutError::Timeout) => None,
            // the thread that starts watchers ended: only time passes
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(timeout);
                None
            }
        }
    }

    fn try_recv(&mut self) -> Option<notify::Result<Event>> {
        self.rx.try_recv().ok()
    }

    fn follow(&mut self, root: &str) {
        let roots = match roots_of(root) {
            Ok(r) => r,
            Err(_) if self.watching.start != Start::Needed => return,
            // events name real paths
            Err(_) => vec![std::fs::canonicalize(root).unwrap_or_else(|_| PathBuf::from(root))],
        };
        self.watching.follow(roots, Instant::now());
    }

    fn arrived(&mut self, log: &dyn Fn(&str)) -> bool {
        self.watching.arrived(Instant::now(), log)
    }

    fn roots(&self) -> &[PathBuf] {
        &self.watching.roots
    }
}

/// Refreshes until stopped(): once at start, after each burst of relevant events and every interval. Summaries and
/// errors go to log.
pub fn watch_loop(
    root: &str,
    interval_ms: u64,
    stopped: &dyn Fn() -> bool,
    refresh: impl FnMut() -> Result<IndexReport, String>,
    log: &dyn Fn(&str),
) {
    run(root, interval_ms, &mut System::new(), stopped, refresh, log);
}

/// watch_loop on a host.
fn run(
    root: &str,
    interval_ms: u64,
    host: &mut dyn Host,
    stopped: &dyn Fn() -> bool,
    mut refresh: impl FnMut() -> Result<IndexReport, String>,
    log: &dyn Fn(&str),
) {
    host.follow(root);
    let mut due = Due::new(Duration::from_millis(interval_ms), host.now());
    let mut last_error = String::new();
    let mut first = true;
    while !stopped() {
        if host.arrived(log) {
            due.force(host.now());
        }
        let now = host.now();
        let at = due.at();
        if at > now {
            if let Some(e) = host.recv((at - now).min(Duration::from_millis(SLICE_MS))) {
                take(e, &mut due, host.roots(), host.now(), log);
            }
            continue;
        }
        // events already delivered are of changes made before this refresh, which it finds
        while let Some(e) = host.try_recv() {
            take(e, &mut due, host.roots(), host.now(), log);
        }
        due.started(host.now());
        match refresh() {
            Ok(report) => {
                last_error.clear();
                if first || !report.reextracted.is_empty() || !report.removed.is_empty() {
                    log(&watch_summary(&report));
                }
                first = false;
            }
            Err(message) => {
                if message != last_error {
                    log(&format!("error: {message}"));
                }
                last_error = message;
                due.failed(host.now());
            }
        }
        // the workspace file may have added or moved a project root
        host.follow(root);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    use notify::event::{CreateKind, DataChange, Flag, RemoveKind, RenameMode};

    use super::*;
    use crate::ops::Session;
    use crate::tmpdir::TmpDir;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    /// Events name real paths, so a root given through a symlink is watched by its real path also when the workspace
    /// file cannot be read.
    #[cfg(unix)]
    #[test]
    fn a_workspace_that_does_not_load_is_watched_at_its_real_root() {
        let dir = TmpDir::canonical("watch-fallback-root");
        let (real, link) = (dir.join("real"), dir.join("link"));
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("skim.workspace.yaml"), "projects: 1\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let link = link.to_str().unwrap();
        assert!(roots_of(link).is_err());
        let mut host = System::new();
        host.follow(link);
        assert_eq!(host.roots(), std::slice::from_ref(&real));
        assert!(ignored(&real.join(".skim/skim.db"), host.roots()));
    }

    #[test]
    fn a_burst_refreshes_once_after_its_last_event_but_no_later_than_the_max_delay() {
        let t = Instant::now();
        let mut due = Due::new(Duration::from_secs(60), t);
        due.started(t);
        assert_eq!(due.at(), at(t, 60_000), "idle: the next reconciliation");
        for ms in [10, 50, 90] {
            due.event(at(t, ms));
        }
        assert_eq!(due.at(), at(t, 90 + QUIET_MS), "quiet after the last event");
        for ms in (100..5_000).step_by(100) {
            due.event(at(t, ms));
        }
        assert_eq!(
            due.at(),
            at(t, 10 + MAX_DELAY_MS),
            "a burst that never stops"
        );
        due.started(at(t, 2_010));
        assert_eq!(due.at(), at(t, 62_010), "the refresh took the burst");
        due.failed(at(t, 2_500));
        assert_eq!(due.at(), at(t, 2_500 + RETRY_MS), "a failure is retried");
        let mut short = Due::new(Duration::from_millis(200), t);
        short.started(t);
        short.failed(at(t, 10));
        assert_eq!(short.at(), at(t, 200), "never later than the interval");
        due.force(at(t, 2_600));
        assert_eq!(due.at(), at(t, 2_600), "a new watcher");
    }

    #[test]
    fn reads_access_times_and_the_index_own_directories_wake_nothing() {
        let roots = vec![PathBuf::from("/w"), PathBuf::from("/p")];
        let ev = |kind: EventKind, path: &str| Event::new(kind).add_path(PathBuf::from(path));
        let write = EventKind::Modify(ModifyKind::Data(DataChange::Content));
        assert!(relevant(&ev(write, "/w/src/a.ts"), &roots));
        assert!(relevant(&ev(write, "/p/a.ts"), &roots));
        assert!(relevant(
            &ev(EventKind::Create(CreateKind::File), "/w/x"),
            &roots
        ));
        assert!(relevant(
            &ev(EventKind::Remove(RemoveKind::Any), "/w/x"),
            &roots
        ));
        assert!(relevant(
            &ev(
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::WriteTime)),
                "/w/a.ts"
            ),
            &roots
        ));
        assert!(relevant(
            &ev(
                EventKind::Access(AccessKind::Close(AccessMode::Write)),
                "/w/a.ts"
            ),
            &roots
        ));
        assert!(
            relevant(&Event::new(EventKind::Any), &roots),
            "an event without a path may be anything"
        );
        assert!(
            relevant(&ev(write, "/w/.skimmed/a.ts"), &roots),
            "a name that only starts like one"
        );
        for path in [
            "/w/.skim/skim.db-wal",
            "/w/.git/index",
            "/w/node_modules/x/index.d.ts",
            "/p/.skim/lsp-cache.json",
        ] {
            assert!(!relevant(&ev(write, path), &roots), "{path}");
        }
        assert!(!relevant(
            &ev(
                EventKind::Access(AccessKind::Open(AccessMode::Read)),
                "/w/a.ts"
            ),
            &roots
        ));
        assert!(!relevant(
            &ev(
                EventKind::Access(AccessKind::Close(AccessMode::Read)),
                "/w/a.ts"
            ),
            &roots
        ));
        assert!(!relevant(
            &ev(
                EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)),
                "/w/a.ts"
            ),
            &roots
        ));
        let both = ev(write, "/w/.skim/x").add_path(PathBuf::from("/w/src/b.ts"));
        assert!(
            relevant(&both, &roots),
            "a rename out of an ignored directory"
        );
    }

    #[test]
    fn dropped_events_and_watcher_errors_wake_a_refresh() {
        let t = Instant::now();
        let roots = vec![PathBuf::from("/w")];
        for e in [
            Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            Ok(Event::new(EventKind::Other)
                .set_flag(Flag::Rescan)
                .add_path(PathBuf::from("/w/.skim"))),
            Err(notify::Error::generic("queue overflow")),
        ] {
            let mut due = Due::new(Duration::from_secs(60), t);
            due.started(t);
            take(e, &mut due, &roots, at(t, 5), &|_| {});
            assert_eq!(due.at(), at(t, 5 + QUIET_MS));
        }
    }

    #[test]
    fn the_callback_passes_what_wakes_a_refresh_and_never_waits_for_the_loop() {
        let roots = vec![PathBuf::from("/w")];
        let write = |path: &str| {
            Ok(
                Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                    .add_path(PathBuf::from(path)),
            )
        };
        let (tx, rx) = sync_channel(1);
        // an ignored event must not take the only place from a relevant one
        deliver(write("/w/.skim/skim.db"), &roots, &tx);
        deliver(write("/w/a.ts"), &roots, &tx);
        let (done, returned) = std::sync::mpsc::channel();
        let (full, watched) = (tx.clone(), roots.clone());
        std::thread::spawn(move || {
            deliver(write("/w/b.ts"), &watched, &full);
            done.send(()).unwrap();
        });
        returned
            .recv_timeout(Duration::from_secs(10))
            .expect("the callback waited for a place");
        assert_eq!(
            rx.try_recv().unwrap().unwrap().paths,
            [PathBuf::from("/w/a.ts")]
        );
        assert!(rx.try_recv().is_err(), "one pending wake is enough");
        let rescan = Event::new(EventKind::Other)
            .set_flag(Flag::Rescan)
            .add_path(PathBuf::from("/w/.skim"));
        deliver(Ok(rescan), &roots, &tx);
        assert!(rx.try_recv().unwrap().unwrap().need_rescan());
        deliver(Err(notify::Error::generic("queue overflow")), &roots, &tx);
        assert!(rx.try_recv().unwrap().is_err());
    }

    fn project(label: &str) -> TmpDir {
        let dir = TmpDir::canonical(label);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.ts"), "export function a() { return 1; }\n").unwrap();
        dir
    }

    /// The loop over a session of root on its own thread, without a watcher, until dropped.
    struct Running {
        stop: std::sync::Arc<AtomicBool>,
        log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// Where a watcher would deliver.
        tx: SyncSender<notify::Result<Event>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Running {
        fn start(root: &str, interval_ms: u64) -> Running {
            let (tx, rx) = sync_channel(1);
            let host = System::starting((tx.clone(), rx), |_, _| Err::<(), _>("off".to_string()));
            Running::on(host, tx, root, interval_ms)
        }

        fn on(
            mut host: System,
            tx: SyncSender<notify::Result<Event>>,
            root: &str,
            interval_ms: u64,
        ) -> Running {
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let (s, l, root) = (stop.clone(), log.clone(), root.to_string());
            let handle = std::thread::spawn(move || {
                let store = crate::store::open(&root).unwrap();
                let session = RefCell::new(Session::new(&root, store).unwrap());
                run(
                    &root,
                    interval_ms,
                    &mut host,
                    &|| s.load(Ordering::SeqCst),
                    || {
                        let r = session.borrow_mut().refresh().map_err(|e| e.to_string());
                        l.lock().unwrap().push(match &r {
                            Ok(r) => format!("refresh {}", r.reextracted.join(",")),
                            Err(e) => format!("failed {e}"),
                        });
                        r
                    },
                    &|line| l.lock().unwrap().push(line.to_string()),
                );
            });
            Running {
                stop,
                log,
                tx,
                handle: Some(handle),
            }
        }

        fn refreshes(&self) -> Vec<String> {
            self.log
                .lock()
                .unwrap()
                .iter()
                .filter(|l| l.starts_with("refresh") || l.starts_with("failed"))
                .cloned()
                .collect()
        }

        /// Stops the loop and requires it to end; the time is no claim about speed.
        fn ends(&self) {
            self.stop.store(true, Ordering::SeqCst);
            let end = Instant::now() + Duration::from_secs(60);
            while !self.handle.as_ref().unwrap().is_finished() {
                assert!(Instant::now() < end, "the idle loop did not see the stop");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// Waits up to limit for a refresh that satisfies f, returning the refreshes so far.
        fn wait(&self, limit: Duration, f: impl Fn(&[String]) -> bool) -> Vec<String> {
            let end = Instant::now() + limit;
            loop {
                let r = self.refreshes();
                if f(&r) || Instant::now() >= end {
                    return r;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            // no time limit: a stop during a refresh waits for all of it, however slow the machine is
            if !std::thread::panicking() {
                assert!(self.handle.take().unwrap().join().is_ok());
            }
        }
    }

    const LONG: u64 = 600_000;

    #[test]
    fn an_event_in_the_channel_of_the_system_host_wakes_a_refresh() {
        let dir = project("watch-channel");
        let w = Running::start(dir.str(), LONG);
        w.wait(Duration::from_secs(60), |r| !r.is_empty());
        std::fs::write(dir.join("src/b.ts"), "export const b = 1;\n").unwrap();
        let event = recorded(&dir, "src/b.ts", CREATED).remove(0);
        deliver(Ok(event), &[dir.to_path_buf()], &w.tx);
        let r = w.wait(Duration::from_secs(60), |r| r.len() > 1);
        assert_eq!(r[1..], ["refresh src/b.ts"], "{r:?}");
        // no refresh is due for LONG, so only the wait for an event can keep the loop from seeing the stop
        w.ends();
    }

    /// The host's own thread takes the wait: a start that never returns holds up no refresh and no stop, and is not
    /// asked for again.
    #[test]
    fn a_start_that_never_returns_holds_up_neither_refreshes_nor_the_stop() {
        let dir = project("watch-hung-start");
        let (tx, rx) = sync_channel(1);
        let (hung, starts) = channel();
        let (_never, wait) = channel::<()>();
        let host = System::starting((tx.clone(), rx), move |_, _| {
            hung.send(()).unwrap();
            wait.recv().map_err(|e| e.to_string())
        });
        let w = Running::on(host, tx, dir.str(), 100);
        let r = w.wait(Duration::from_secs(60), |r| r.len() > 3);
        assert!(r.len() > 3, "{r:?}");
        w.ends();
        assert_eq!(starts.try_iter().count(), 1);
    }

    /// Dropping a watcher waits for the system too: neither other roots nor the end of the host wait for that.
    #[test]
    fn a_watcher_that_does_not_end_holds_up_neither_other_roots_nor_the_end() {
        struct Stuck(Sender<()>, Receiver<()>);
        impl Drop for Stuck {
            fn drop(&mut self) {
                let _ = self.0.send(());
                let _ = self.1.recv();
            }
        }
        let limit = Duration::from_secs(60);
        for moved in [true, false] {
            let (dropping, dropped) = channel();
            let (never, wait) = channel::<()>();
            let wait = std::sync::Mutex::new(Some(wait));
            let mut host = System::starting(sync_channel(1), move |_, _| {
                let wait = wait.lock().unwrap().take().ok_or("a second start")?;
                Ok(Stuck(dropping.clone(), wait))
            });
            host.watching.follow(vec!["/a".into()], Instant::now());
            let end = Instant::now() + limit;
            while !host.arrived(&|line| panic!("{line}")) {
                assert!(Instant::now() < end, "the watcher did not arrive");
                std::thread::sleep(Duration::from_millis(5));
            }
            let (done, returned) = channel();
            std::thread::spawn(move || {
                if moved {
                    host.watching.follow(vec!["/b".into()], Instant::now());
                    assert!(!host.arrived(&|line| panic!("{line}")));
                }
                drop(host);
                done.send(()).unwrap();
            });
            returned
                .recv_timeout(limit)
                .expect("the loop waited for the old watcher");
            dropped.recv_timeout(limit).expect("the watcher was kept");
            drop(never);
        }
    }

    /// Waits until the host's start arrives (true) or is said to have failed.
    fn outcome(host: &mut System, said: &RefCell<Vec<String>>) -> bool {
        let before = said.borrow().len();
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end {
            if host.arrived(&|line| said.borrow_mut().push(line.to_string())) {
                return true;
            }
            if said.borrow().len() > before {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the start had no outcome");
    }

    /// Roots asked for while a start runs wait for it; then only the newest are started, whether it failed or not.
    #[test]
    fn of_the_requests_made_during_a_start_only_the_newest_is_served() {
        let limit = Duration::from_secs(60);
        for fails in [false, true] {
            let (began, begun) = channel();
            let (go, gate) = channel::<Result<(), String>>();
            let gate = std::sync::Mutex::new(gate);
            let mut host = System::starting(sync_channel(1), move |roots, _| {
                began.send(roots.to_vec()).unwrap();
                gate.lock().unwrap().recv().unwrap()
            });
            let mut follow = |root: &str| host.watching.follow(vec![root.into()], Instant::now());
            follow("/a");
            assert_eq!(begun.recv_timeout(limit).unwrap(), [PathBuf::from("/a")]);
            follow("/b");
            follow("/c");
            let first = if fails { Err("no".into()) } else { Ok(()) };
            go.send(first).unwrap();
            assert_eq!(begun.recv_timeout(limit).unwrap(), [PathBuf::from("/c")]);
            go.send(Ok(())).unwrap();
            let said = RefCell::new(Vec::new());
            assert!(outcome(&mut host, &said), "{said:?}");
            assert!(begun.try_recv().is_err());
        }
    }

    #[test]
    fn a_start_that_fails_on_the_host_thread_is_said_and_the_next_one_can_arrive() {
        let failed = AtomicBool::new(false);
        let mut host = System::starting(sync_channel(1), move |_, _| {
            if failed.swap(true, Ordering::SeqCst) {
                Ok(())
            } else {
                Err("no more streams".to_string())
            }
        });
        let said = RefCell::new(Vec::new());
        for arrives in [false, true] {
            host.watching.follow(vec!["/a".into()], Instant::now());
            assert_eq!(outcome(&mut host, &said), arrives, "{said:?}");
        }
        let said = said.into_inner();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("no more streams"), "{said:?}");
    }

    /// Without its thread the host says so, and still lets the time of a wait pass: else the loop would spin.
    #[test]
    fn a_host_whose_thread_ended_says_so_and_still_waits() {
        let mut host = System::starting(sync_channel(1), |_, _| -> Result<(), String> {
            panic!("the thread ends here")
        });
        let said = RefCell::new(Vec::new());
        host.watching.follow(vec!["/a".into()], Instant::now());
        assert!(!outcome(&mut host, &said));
        assert!(said.borrow()[0].contains("its thread ended"), "{said:?}");
        let (wait, begin) = (Duration::from_millis(50), Instant::now());
        assert!(host.recv(wait).is_none());
        assert!(begin.elapsed() >= wait);
    }

    /// The wiring to the real file system. FSEvents delivers late and drops events without saying so, so what our
    /// watcher must hear is what a plain watcher of the same directory hears: a write the control hears and ours does
    /// not within LIMIT fails. When the control hears no write, the system delivered nothing to judge, and a line on
    /// stderr says so.
    #[test]
    fn our_watcher_hears_every_write_below_its_root_that_a_plain_watcher_hears() {
        use std::collections::BTreeMap;
        use std::io::Write;
        use std::sync::{Arc, Mutex};
        const LIMIT: Duration = Duration::from_secs(10);
        const WRITES: usize = 8;
        let dir = project("watch-real");
        std::fs::create_dir(dir.join(".skim")).unwrap();
        let heard: Arc<Mutex<BTreeMap<PathBuf, Instant>>> = Arc::default();
        let sink = heard.clone();
        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<Event>| {
                for path in event.into_iter().flat_map(|e| e.paths) {
                    sink.lock()
                        .unwrap()
                        .entry(path)
                        .or_insert_with(Instant::now);
                }
            },
            notify::Config::default(),
        )
        .unwrap();
        // the handle itself: the output macros are captured when a test passes
        let mut stderr = std::io::stderr();
        // the system may take any time to accept a watcher, also the control
        let (ready, control) = channel();
        let root = dir.to_path_buf();
        std::thread::spawn(move || {
            watcher.watch(&root, RecursiveMode::Recursive).unwrap();
            let _ = ready.send(watcher);
        });
        // through the host, as the loop does; room for every event: the loop needs one, this test each
        let mut host = System::starting(sync_channel(10_000), subscribe);
        host.follow(dir.str());
        let begun = Instant::now();
        let control = control.recv_timeout(LIMIT);
        let mut ours_started = false;
        while !ours_started && begun.elapsed() < LIMIT {
            ours_started = host.arrived(&|line| panic!("{line}"));
            std::thread::sleep(Duration::from_millis(5));
        }
        if control.is_err() || !ours_started {
            writeln!(stderr, "NOTHING JUDGED: within {LIMIT:?} the system started the control: {}, our watcher: {ours_started}", control.is_ok()).unwrap();
            return;
        }
        let written: Vec<PathBuf> = (0..WRITES)
            .map(|i| dir.join(format!("src/w{i}.ts")))
            .collect();
        for (i, path) in written.iter().enumerate() {
            std::fs::write(path, "export {};\n").unwrap();
            std::fs::write(dir.join(format!(".skim/w{i}")), "x").unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
        let last = Instant::now();
        let mut ours = std::collections::BTreeSet::new();
        let judged = loop {
            while let Some(e) = host.try_recv() {
                ours.extend(e.unwrap().paths);
            }
            let control: Vec<(PathBuf, Instant)> = {
                let heard = heard.lock().unwrap();
                let at = |p: &PathBuf| heard.get(p).map(|at| (p.clone(), *at));
                written.iter().filter_map(at).collect()
            };
            let missing: Vec<_> = control.iter().filter(|(p, _)| !ours.contains(p)).collect();
            for (path, at) in &missing {
                assert!(
                    at.elapsed() < LIMIT,
                    "the control heard {} {:?} ago, our watcher did not",
                    path.display(),
                    at.elapsed()
                );
            }
            if missing.is_empty() && (control.len() == WRITES || last.elapsed() >= LIMIT) {
                break control.len();
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(
            !ours.iter().any(|p| p.starts_with(dir.join(".skim"))),
            "{ours:?}"
        );
        if judged == 0 {
            writeln!(stderr, "NOTHING JUDGED: the system delivered none of {WRITES} writes to the control watcher within {LIMIT:?}").unwrap();
        } else {
            writeln!(stderr, "judged {judged} of {WRITES} writes").unwrap();
        }
    }

    #[test]
    fn without_events_reconciliation_finds_every_change_and_a_failed_refresh_is_retried() {
        let dir = project("watch-reconcile");
        let w = Running::start(dir.str(), 300);
        w.wait(Duration::from_secs(10), |r| !r.is_empty());
        std::fs::write(dir.join("src/missed.ts"), "export const missed = 1;\n").unwrap();
        let r = w.wait(Duration::from_secs(10), |r| {
            r.iter().any(|l| l.contains("missed.ts"))
        });
        assert!(r.iter().any(|l| l.contains("missed.ts")), "{r:?}");
        // a broken workspace file fails the refresh; fixed, the next try finds the edit made meanwhile
        std::fs::write(dir.join("skim.workspace.yaml"), "projects: [").unwrap();
        w.wait(Duration::from_secs(10), |r| {
            r.last().is_some_and(|l| l.starts_with("failed"))
        });
        std::fs::write(dir.join("src/a.ts"), "export function a() { return 4; }\n").unwrap();
        std::fs::remove_file(dir.join("skim.workspace.yaml")).unwrap();
        let recovered = |r: &[String]| {
            let failed = r.iter().rposition(|l| l.starts_with("failed")).unwrap();
            r[failed..].iter().any(|l| l == "refresh src/a.ts")
        };
        let r = w.wait(Duration::from_secs(10), recovered);
        assert!(recovered(&r), "{r:?}");
    }

    // ---- simulated time and events: the loop against generated changes, deliveries and losses ----

    use std::collections::VecDeque;
    use std::rc::Rc;

    use crate::testgen::{Failure, Gen, INVALID, Outcome, run_generated, seeds};

    /// How the event of a change reaches the loop.
    #[derive(Clone, Debug, PartialEq)]
    enum Delivery {
        /// One event after a lag in ms.
        Event(u64),
        /// Several events of the change, after a lag.
        Repeated(u64),
        /// None: the system dropped it without saying so.
        Lost,
        /// An event that says the system dropped events, without a path.
        Rescan(u64),
        /// A watcher error.
        Error(u64),
        /// These events, in batches each after its lag.
        Recorded(Vec<(u64, Vec<Event>)>),
    }

    #[derive(Clone, Debug)]
    enum Change {
        Write(String, String),
        Remove(String),
        Rename(String, String),
        /// A write into the index's own directory: wakes nothing.
        Ignored(String),
        /// None: the events are of files written before the watcher started.
        Before,
        BreakWorkspace,
        FixWorkspace,
    }

    #[derive(Clone, Debug)]
    struct Planned {
        /// Virtual ms of the change; None for a change made while the next refresh runs, after it planned.
        at: Option<u64>,
        change: Change,
        delivery: Delivery,
    }

    struct SimState {
        root: PathBuf,
        /// A change that could not be made: the kept changes are not a runnable list (after shrinking).
        invalid: Option<String>,
        clock: u64,
        end: u64,
        plan: VecDeque<Planned>,
        queue: VecDeque<(u64, notify::Result<Event>)>,
        /// Each change made: when, how many refreshes had started then, how its event was delivered, and what.
        made: Vec<(u64, usize, Delivery, String)>,
        /// Each refresh: when it started and whether it failed.
        refreshes: Vec<(u64, bool)>,
    }

    impl SimState {
        fn apply(&mut self, p: Planned) {
            let path = |rel: &str| self.root.join(rel);
            let write = |rel: &str, text: &str| {
                std::fs::create_dir_all(path(rel).parent().unwrap()).unwrap();
                std::fs::write(path(rel), text).unwrap();
            };
            let made = match &p.change {
                Change::Remove(rel) => std::fs::remove_file(path(rel)),
                Change::Rename(a, b) if path(b).exists() => {
                    Err(std::io::Error::other(format!("{b} exists")))
                }
                Change::Rename(a, b) => std::fs::rename(path(a), path(b)),
                Change::FixWorkspace => std::fs::remove_file(path("skim.workspace.yaml")),
                _ => Ok(()),
            };
            if let Err(e) = made {
                self.invalid.get_or_insert(format!("{:?}: {e}", p.change));
                return;
            }
            let touched = match &p.change {
                Change::Write(rel, text) => {
                    write(rel, text);
                    path(rel)
                }
                Change::Remove(rel) => path(rel),
                Change::Rename(_, b) => path(b),
                Change::Ignored(rel) => {
                    write(rel, "x");
                    path(rel)
                }
                Change::BreakWorkspace => {
                    std::fs::write(path("skim.workspace.yaml"), "projects: [").unwrap();
                    path("skim.workspace.yaml")
                }
                Change::FixWorkspace => path("skim.workspace.yaml"),
                Change::Before => self.root.clone(),
            };
            let write = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
                .add_path(touched);
            let now = self.clock;
            let events: Vec<(u64, notify::Result<Event>)> = match p.delivery.clone() {
                Delivery::Event(lag) => vec![(now + lag, Ok(write))],
                Delivery::Repeated(lag) => (0..4)
                    .map(|i| (now + lag + i * 7, Ok(write.clone())))
                    .collect(),
                Delivery::Lost => vec![],
                Delivery::Rescan(lag) => vec![(
                    now + lag,
                    Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
                )],
                Delivery::Error(lag) => {
                    vec![(now + lag, Err(notify::Error::generic("queue overflow")))]
                }
                Delivery::Recorded(batches) => batches
                    .into_iter()
                    .flat_map(|(lag, events)| events.into_iter().map(move |e| (now + lag, Ok(e))))
                    .collect(),
            };
            for e in events {
                let i = self
                    .queue
                    .iter()
                    .position(|q| q.0 > e.0)
                    .unwrap_or(self.queue.len());
                self.queue.insert(i, e);
            }
            if !matches!(p.change, Change::Ignored(_)) {
                self.made.push((
                    now,
                    self.refreshes.len(),
                    p.delivery,
                    format!("{:?}", p.change),
                ));
            }
        }
    }

    /// The loop's host in virtual time: the clock moves only when the loop waits, changes are made on disk when the
    /// clock reaches them, and their events arrive as their delivery says, through the watcher's callback and a channel
    /// like the system's.
    struct Sim {
        state: Rc<RefCell<SimState>>,
        epoch: Instant,
        tx: SyncSender<notify::Result<Event>>,
        rx: Receiver<notify::Result<Event>>,
        watching: Watching,
        requests: Receiver<Request>,
        answer: Sender<Started>,
        /// When each start asked for ends and how; one not listed ends at once.
        starts: VecDeque<(u64, Result<(), String>)>,
        pending: VecDeque<(u64, Started)>,
        /// From when on the workspace has other roots.
        moved: Option<(u64, PathBuf)>,
        /// The roots of each start asked for.
        asked: Vec<Vec<PathBuf>>,
    }

    impl Sim {
        fn new(root: &Path, end: u64, plan: Vec<Planned>) -> Sim {
            let (tx, rx) = sync_channel(1);
            let (ask, requests) = channel();
            let (answer, started) = channel();
            Sim {
                state: Rc::new(RefCell::new(SimState {
                    root: root.to_path_buf(),
                    invalid: None,
                    clock: 0,
                    end,
                    plan: plan.into(),
                    queue: VecDeque::new(),
                    made: Vec::new(),
                    refreshes: Vec::new(),
                })),
                epoch: Instant::now(),
                tx,
                rx,
                watching: Watching::new(ask, started),
                requests,
                answer,
                starts: VecDeque::new(),
                pending: VecDeque::new(),
                moved: None,
                asked: Vec::new(),
            }
        }

        /// The callback runs for every event due by now.
        fn call_back(&self, s: &mut SimState) {
            while s.queue.front().is_some_and(|q| q.0 <= s.clock) {
                deliver(
                    s.queue.pop_front().unwrap().1,
                    &self.watching.roots,
                    &self.tx,
                );
            }
        }
    }

    impl Host for Sim {
        fn now(&self) -> Instant {
            self.epoch + Duration::from_millis(self.state.borrow().clock)
        }

        fn recv(&mut self, timeout: Duration) -> Option<notify::Result<Event>> {
            let mut s = self.state.borrow_mut();
            assert!(s.clock < s.end + LONG, "the loop does not stop");
            let deadline = s.clock + timeout.as_millis() as u64;
            loop {
                self.call_back(&mut s);
                if let Ok(e) = self.rx.try_recv() {
                    return Some(e);
                }
                let change = s
                    .plan
                    .front()
                    .and_then(|p| p.at)
                    .filter(|at| *at <= deadline);
                let event = s.queue.front().map(|q| q.0).filter(|at| *at <= deadline);
                match (change, event) {
                    (Some(c), e) if e.is_none_or(|e| c <= e) => {
                        s.clock = s.clock.max(c);
                        let p = s.plan.pop_front().unwrap();
                        s.apply(p);
                    }
                    (_, Some(e)) => s.clock = s.clock.max(e),
                    _ => {
                        s.clock = deadline;
                        return None;
                    }
                }
            }
        }

        fn try_recv(&mut self) -> Option<notify::Result<Event>> {
            self.call_back(&mut self.state.borrow_mut());
            self.rx.try_recv().ok()
        }

        fn follow(&mut self, _: &str) {
            let s = self.state.borrow();
            let root = match &self.moved {
                Some((at, root)) if s.clock >= *at => root.clone(),
                _ => s.root.clone(),
            };
            let now = self.epoch + Duration::from_millis(s.clock);
            self.watching.follow(vec![root], now);
            for (number, roots) in self.requests.try_iter() {
                let (at, result) = self.starts.pop_front().unwrap_or((s.clock, Ok(())));
                self.pending.push_back((at, (number, result)));
                self.asked.push(roots);
            }
        }

        fn arrived(&mut self, log: &dyn Fn(&str)) -> bool {
            let clock = self.state.borrow().clock;
            while self.pending.front().is_some_and(|p| p.0 <= clock) {
                self.answer
                    .send(self.pending.pop_front().unwrap().1)
                    .unwrap();
            }
            self.watching.arrived(self.now(), log)
        }

        fn roots(&self) -> &[PathBuf] {
            &self.watching.roots
        }
    }

    // The kinds notify 8.2.2 gives on macOS for one path, in order, recorded from FSEvents while these steps ran on real
    // files. The flags of a path add up over its recent history: an edited file is also Created, a renamed one Modified.
    const CREATED: &[EventKind] = &[
        EventKind::Create(CreateKind::File),
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)),
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
    ];
    const FOLDER: &[EventKind] = &[
        EventKind::Create(CreateKind::Folder),
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)),
    ];
    const EDITED: &[EventKind] = &[
        EventKind::Create(CreateKind::File),
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)),
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
    ];
    /// An edit of a file whose creation was delivered long before.
    const EDITED_LATER: &[EventKind] = &[
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
    ];
    const RENAMED_FROM: &[EventKind] = &[
        EventKind::Create(CreateKind::File),
        EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Extended)),
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
    ];
    const RENAMED_TO: &[EventKind] = &[EventKind::Modify(ModifyKind::Name(RenameMode::Any))];
    const REMOVED: &[EventKind] = &[
        EventKind::Remove(RemoveKind::File),
        EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
    ];

    fn recorded(dir: &Path, rel: &str, kinds: &[EventKind]) -> Vec<Event> {
        let path = if rel.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(rel)
        };
        kinds
            .iter()
            .map(|k| Event::new(*k).add_path(path.clone()))
            .collect()
    }

    /// The events of project's files and of the index the first refresh writes, as one batch.
    fn setup(dir: &Path) -> Vec<Event> {
        [
            ("", FOLDER),
            ("src", FOLDER),
            ("src/a.ts", CREATED),
            (".skim", FOLDER),
            (".skim/skim.db", CREATED),
            (".skim/skim.db-wal", CREATED),
        ]
        .iter()
        .flat_map(|(rel, kinds)| recorded(dir, rel, kinds))
        .collect()
    }

    fn step(at: u64, change: Change, batches: Vec<(u64, Vec<Event>)>) -> Planned {
        Planned {
            at: Some(at),
            change,
            delivery: Delivery::Recorded(batches),
        }
    }

    fn write(rel: &str, text: &str) -> Change {
        Change::Write(rel.into(), text.into())
    }

    /// The writes that change nothing a refresh finds (another process's index, a dependency), with their events.
    fn ignored_writes(dir: &Path, at: u64, lag: u64) -> Vec<Planned> {
        let index = recorded(dir, ".skim/other.db", CREATED);
        let mut dependency = recorded(dir, "node_modules", FOLDER);
        dependency.extend(recorded(dir, "node_modules/dep", FOLDER));
        dependency.extend(recorded(dir, "node_modules/dep/index.d.ts", CREATED));
        vec![
            step(
                at,
                Change::Ignored(".skim/other.db".into()),
                vec![(lag, index)],
            ),
            step(
                at,
                write("node_modules/dep/index.d.ts", "export {};\n"),
                vec![(lag, dependency)],
            ),
        ]
    }

    /// Runs the loop over the plan until virtual ms end: each refresh with its start, what it extracted and what it
    /// removed. Every refresh must leave the index equal to a fresh one.
    fn play(
        dir: &TmpDir,
        interval: u64,
        end: u64,
        plan: Vec<Planned>,
    ) -> Vec<(u64, String, String)> {
        play_on(&mut Sim::new(dir, end, plan), dir, interval, &|_| {})
    }

    fn play_on(
        host: &mut Sim,
        dir: &TmpDir,
        interval: u64,
        log: &dyn Fn(&str),
    ) -> Vec<(u64, String, String)> {
        let state = host.state.clone();
        let end = state.borrow().end;
        let store = crate::store::open(dir.str()).unwrap();
        let mut session = Session::new(dir.str(), store).unwrap();
        let mut out = Vec::new();
        run(
            dir.str(),
            interval,
            host,
            &|| state.borrow().clock >= end,
            || {
                let r = session.refresh().map_err(|e| e.to_string())?;
                assert_eq!(
                    Some(session.store.dump().unwrap().to_json()),
                    fresh_dump(dir.str())
                );
                let mut s = state.borrow_mut();
                out.push((s.clock, r.reextracted.join(","), r.removed.join(",")));
                while s.plan.front().is_some_and(|p| p.at.is_none()) {
                    let p = s.plan.pop_front().unwrap();
                    s.apply(p);
                }
                Ok(r)
            },
            log,
        );
        let s = state.borrow();
        assert_eq!(s.invalid, None);
        assert!(
            s.plan.is_empty() && s.queue.is_empty(),
            "the end is too early"
        );
        out
    }

    /// Each refresh as (start, extracted, removed).
    fn refreshes(expected: &[(u64, &str, &str)]) -> Vec<(u64, String, String)> {
        expected
            .iter()
            .map(|(at, found, gone)| (*at, found.to_string(), gone.to_string()))
            .collect()
    }

    #[test]
    fn an_edit_add_rename_and_delete_each_wake_one_refresh_and_index_writes_wake_none() {
        let dir = project("watch-events");
        let mut plan = vec![step(0, Change::Before, vec![(60, setup(&dir))])];
        plan.extend(ignored_writes(&dir, 2_000, 10));
        let mut renamed = recorded(&dir, "src/b.ts", RENAMED_FROM);
        renamed.extend(recorded(&dir, "src/c.ts", RENAMED_TO));
        plan.extend([
            step(
                4_000,
                write("src/a.ts", "export function a() { return 2; }\n"),
                vec![(100, recorded(&dir, "src/a.ts", EDITED))],
            ),
            step(
                6_000,
                write("src/b.ts", "export const b = 1;\n"),
                vec![(90, recorded(&dir, "src/b.ts", CREATED))],
            ),
            step(
                8_000,
                Change::Rename("src/b.ts".into(), "src/c.ts".into()),
                vec![(146, renamed)],
            ),
            step(
                10_000,
                Change::Remove("src/c.ts".into()),
                vec![(50, recorded(&dir, "src/c.ts", REMOVED))],
            ),
        ]);
        assert_eq!(
            play(&dir, LONG, 20_000, plan),
            refreshes(&[
                (0, "src/a.ts", ""),
                // the files written before the watcher started: nothing new
                (260, "", ""),
                (4_300, "src/a.ts", ""),
                (6_290, "src/b.ts", ""),
                (8_346, "src/c.ts", "src/b.ts"),
                (10_250, "", "src/c.ts"),
            ])
        );
    }

    /// The lags of a recorded run: the events of the files written before the watcher started came after the edit and
    /// before its own.
    #[test]
    fn late_events_wake_one_refresh_that_finds_what_changed_and_one_that_finds_nothing() {
        let dir = project("watch-late");
        let mut plan = vec![step(0, Change::Before, vec![(5_681, setup(&dir))])];
        plan.extend(ignored_writes(&dir, 3_100, 2_850));
        plan.extend([
            step(
                4_104,
                write("src/a.ts", "export function a() { return 2; }\n"),
                vec![(2_546, recorded(&dir, "src/a.ts", EDITED))],
            ),
            step(
                7_500,
                write("src/b.ts", "export const b = 1;\n"),
                vec![(90, recorded(&dir, "src/b.ts", CREATED))],
            ),
        ]);
        assert_eq!(
            play(&dir, LONG, 20_000, plan),
            refreshes(&[
                (0, "src/a.ts", ""),
                (5_881, "src/a.ts", ""),
                (6_850, "", ""),
                (7_790, "src/b.ts", ""),
            ])
        );
    }

    /// The events are recorded ones, their split is made here.
    #[test]
    fn an_edit_delivered_in_two_parts_is_one_refresh_within_the_quiet_time_and_two_beyond_it() {
        let dir = project("watch-split");
        let edit = |at, k, second| {
            let mut first = recorded(&dir, "src/a.ts", EDITED_LATER);
            let rest = first.split_off(1);
            step(
                at,
                write(
                    "src/a.ts",
                    &format!("export function a() {{ return {k}; }}\n"),
                ),
                vec![(100, first), (second, rest)],
            )
        };
        let plan = vec![
            edit(1_000, 2, 100 + QUIET_MS - 1),
            edit(3_000, 3, 100 + QUIET_MS + 1),
        ];
        assert_eq!(
            play(&dir, LONG, 10_000, plan),
            refreshes(&[
                (0, "src/a.ts", ""),
                (1_499, "src/a.ts", ""),
                (3_300, "src/a.ts", ""),
                (3_501, "", ""),
            ])
        );
    }

    /// Saves of new files f0.ts, f1.ts, ... every gap ms from 1,000 on, their events in batches of three as recorded.
    fn saves(dir: &Path, n: u64, gap: u64) -> Vec<Planned> {
        (0..n)
            .map(|i| {
                let rel = format!("src/f{i}.ts");
                let last_of_batch = (i / 3 * 3 + 2).min(n - 1);
                step(
                    1_000 + i * gap,
                    write(&rel, &format!("export const f{i} = {i};\n")),
                    vec![((last_of_batch - i) * gap + 41, recorded(dir, &rel, CREATED))],
                )
            })
            .collect()
    }

    fn saved(files: std::ops::Range<u64>) -> String {
        let mut names: Vec<String> = files.map(|i| format!("src/f{i}.ts")).collect();
        names.sort();
        names.join(",")
    }

    #[test]
    fn a_burst_of_saves_is_one_refresh() {
        let dir = project("watch-burst");
        let plan = saves(&dir, 30, 5);
        // the last save is at 1,145 and its event 41 ms later
        assert_eq!(
            play(&dir, LONG, 10_000, plan),
            refreshes(&[(0, "src/a.ts", ""), (1_186 + QUIET_MS, &saved(0..30), "")])
        );
    }

    #[test]
    fn a_burst_that_does_not_stop_is_refreshed_at_the_max_delay() {
        let dir = project("watch-long-burst");
        let plan = saves(&dir, 45, 50);
        // the first event is at 1,141; the refresh finds the 43 files saved by then and the rest wake the next one
        assert_eq!(
            play(&dir, LONG, 10_000, plan),
            refreshes(&[
                (0, "src/a.ts", ""),
                (1_141 + MAX_DELAY_MS, &saved(0..43), ""),
                (3_241 + QUIET_MS, &saved(43..45), ""),
            ])
        );
    }

    /// The second refresh is overtaken by a save it does not see, as an editor saving while it runs.
    #[test]
    fn a_change_made_while_refreshing_wakes_the_next_refresh() {
        for lag in [0, 80] {
            let dir = project(&format!("watch-during-{lag}"));
            let plan = vec![
                step(
                    1_000,
                    write("src/a.ts", "export function a() { return 3; }\n"),
                    vec![(100, recorded(&dir, "src/a.ts", EDITED))],
                ),
                Planned {
                    at: None,
                    change: write("src/late.ts", "export const late = 1;\n"),
                    delivery: Delivery::Recorded(vec![(
                        lag,
                        recorded(&dir, "src/late.ts", CREATED),
                    )]),
                },
            ];
            assert_eq!(
                play(&dir, LONG, 10_000, plan),
                refreshes(&[
                    (0, "src/a.ts", ""),
                    (1_300, "src/a.ts", ""),
                    (1_300 + lag + QUIET_MS, "src/late.ts", ""),
                ])
            );
        }
    }

    fn lost(at: u64, rel: &str) -> Planned {
        Planned {
            at: Some(at),
            change: write(rel, "export {};\n"),
            delivery: Delivery::Lost,
        }
    }

    /// Runs the loop over starts that end as given: its refreshes, its log without the summaries, and the host.
    fn play_starts(
        dir: &TmpDir,
        interval: u64,
        end: u64,
        plan: Vec<Planned>,
        starts: Vec<(u64, Result<(), String>)>,
        moved: Option<(u64, PathBuf)>,
    ) -> (Vec<(u64, String, String)>, Vec<String>, Sim) {
        let mut host = Sim::new(dir, end, plan);
        host.starts = starts.into();
        host.moved = moved;
        let said = RefCell::new(Vec::new());
        let r = play_on(&mut host, dir, interval, &|line| {
            if !line.starts_with("reindexed") {
                said.borrow_mut().push(line.to_string());
            }
        });
        (r, said.into_inner(), host)
    }

    const NEVER_STARTS: u64 = u64::MAX;

    #[test]
    fn while_a_start_is_pending_the_loop_refreshes_reconciles_and_stops_and_says_so_once() {
        let dir = project("watch-pending");
        let plan = vec![lost(1_000, "src/b.ts")];
        let starts = vec![(NEVER_STARTS, Ok(()))];
        let (r, said, host) = play_starts(&dir, 3_000, 13_000, plan, starts, None);
        assert_eq!(
            r,
            refreshes(&[
                (0, "src/a.ts", ""),
                (3_000, "src/b.ts", ""),
                (6_000, "", ""),
                (9_000, "", ""),
                (12_000, "", ""),
            ])
        );
        assert_eq!(host.state.borrow().clock, 13_000);
        assert_eq!(host.asked.len(), 1);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("has not started"), "{said:?}");
    }

    #[test]
    fn a_watcher_that_starts_late_forces_one_refresh() {
        let dir = project("watch-late-start");
        let plan = vec![lost(1_000, "src/b.ts")];
        let (r, said, _) = play_starts(&dir, LONG, 10_000, plan, vec![(1_500, Ok(()))], None);
        assert_eq!(
            r,
            refreshes(&[(0, "src/a.ts", ""), (1_500, "src/b.ts", "")])
        );
        assert_eq!(said, [""; 0]);
    }

    /// The roots change at 1000 and are asked for after the refresh at 2000. The old watcher starts at 5000 and is not
    /// taken for the new one, which can only start after it.
    #[test]
    fn a_watcher_of_roots_no_longer_wanted_is_not_taken_for_the_new_one() {
        let dir = project("watch-moved-start");
        let other = PathBuf::from("/other");
        let (r, _, host) = play_starts(
            &dir,
            2_000,
            8_000,
            vec![lost(4_500, "src/b.ts"), lost(5_300, "src/c.ts")],
            vec![(5_000, Ok(())), (5_700, Ok(()))],
            Some((1_000, other.clone())),
        );
        assert_eq!(
            r,
            refreshes(&[
                (0, "src/a.ts", ""),
                (2_000, "", ""),
                (4_000, "", ""),
                (5_700, "src/b.ts,src/c.ts", ""),
                (7_700, "", ""),
            ])
        );
        assert_eq!(host.asked, [vec![dir.to_path_buf()], vec![other]]);
    }

    #[test]
    fn a_failed_start_is_said_once_and_tried_again_after_each_refresh() {
        let dir = project("watch-failed-start");
        let off = || Err("no more streams".to_string());
        let starts = vec![(0, off()), (1_000, off()), (2_000, off()), (3_500, Ok(()))];
        let (r, said, host) = play_starts(&dir, 1_000, 4_200, vec![], starts, None);
        let at: Vec<u64> = r.iter().map(|r| r.0).collect();
        assert_eq!(at, [0, 1_000, 2_000, 3_000, 3_500]);
        assert_eq!(host.asked.len(), 4);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("no more streams"), "{said:?}");
    }

    /// A stop is seen within a slice of an idle loop and right after a running refresh, and no refresh starts after it,
    /// also when one is due by then.
    #[test]
    fn a_stop_ends_an_idle_loop_within_a_slice_and_no_refresh_starts_after_it() {
        // interval, how long a refresh takes, when the stop comes; when the loop ends
        for (interval, took, stop, end) in [
            (LONG, 0, 1_020, 1_050),
            (6_000, 0, 5_980, 6_000),
            (300, 5_000, 1_000, 5_000),
        ] {
            let dir = project(&format!("watch-stop-{stop}"));
            let mut host = Sim::new(&dir, end, Vec::new());
            let state = host.state.clone();
            let store = crate::store::open(dir.str()).unwrap();
            let mut session = Session::new(dir.str(), store).unwrap();
            let mut started = Vec::new();
            run(
                dir.str(),
                interval,
                &mut host,
                &|| state.borrow().clock >= stop,
                || {
                    let mut s = state.borrow_mut();
                    started.push(s.clock);
                    s.clock += took;
                    session.refresh().map_err(|e| e.to_string())
                },
                &|_| {},
            );
            assert_eq!((started, state.borrow().clock), (vec![0], end));
        }
    }

    /// Discovery reads git's exclude file, whose events are ignored: reconciliation is what finds the change.
    #[test]
    fn a_change_in_an_ignored_directory_is_found_by_reconciliation() {
        let dir = project("watch-ignored");
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.str())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(git.success());
        std::fs::write(dir.join("src/hidden.ts"), "export const hidden = 1;\n").unwrap();
        let plan = vec![step(
            1_000,
            write(".git/info/exclude", "src/hidden.ts\n"),
            vec![(50, recorded(&dir, ".git/info/exclude", EDITED_LATER))],
        )];
        assert_eq!(
            play(&dir, 6_000, 11_000, plan),
            refreshes(&[
                (0, "src/a.ts,src/hidden.ts", ""),
                (6_000, "", "src/hidden.ts"),
            ])
        );
    }

    fn py(name: &str, k: usize) -> String {
        format!("def {name}(n):\n    return n + {k}\n")
    }

    fn stem(path: &str) -> &str {
        path.trim_end_matches(".py")
    }

    /// The changes of a seed: edits, adds, removals and renames of Python files, writes into .skim and a workspace
    /// file that breaks and is fixed, each delivered, repeated, late, lost, as a rescan or as an error, some made while
    /// a refresh runs.
    fn changes(seed: u64) -> (u64, Vec<Planned>) {
        let mut g = Gen::new(seed);
        let interval = *g.pick(&[300, 2_000, 30_000]);
        let mut files: Vec<String> = vec!["a.py".into()];
        let mut at = 0;
        let mut out = Vec::new();
        let mut broken = false;
        for i in 0..14 {
            at += g.below(3_000) as u64;
            let name = format!("m{i}.py");
            let change = match g.below(9) {
                0 | 1 => {
                    let f = g.pick(&files).clone();
                    Change::Write(f.clone(), py(stem(&f), i))
                }
                2 => {
                    files.push(name.clone());
                    Change::Write(name, py(&format!("m{i}"), i))
                }
                3 if files.len() > 1 => Change::Remove(files.remove(g.below(files.len()))),
                4 => {
                    let k = g.below(files.len());
                    let from = std::mem::replace(&mut files[k], name.clone());
                    Change::Rename(from, name)
                }
                5 => Change::Ignored(".skim/other.db".into()),
                6 if !broken => {
                    broken = true;
                    Change::BreakWorkspace
                }
                6 | 7 if broken => {
                    broken = false;
                    Change::FixWorkspace
                }
                _ => {
                    let f = g.pick(&files).clone();
                    Change::Write(f.clone(), py(stem(&f), 100 + i))
                }
            };
            let lag = g.below(400) as u64;
            let delivery = match g.below(8) {
                0 => Delivery::Lost,
                1 => Delivery::Repeated(lag),
                2 => Delivery::Rescan(lag),
                3 => Delivery::Error(lag),
                _ => Delivery::Event(lag),
            };
            let during = g.chance(15);
            out.push(Planned {
                at: (!during).then_some(at),
                change,
                delivery,
            });
        }
        if broken {
            out.push(Planned {
                at: Some(at + 100),
                change: Change::FixWorkspace,
                delivery: Delivery::Event(0),
            });
        }
        (interval, out)
    }

    /// The longest a change may wait for the refresh that finds it: one interval when its event is lost, else the
    /// burst's longest delay after its event arrives (or the interval, when that is sooner).
    fn bound(d: &Delivery, interval: u64) -> u64 {
        match d {
            Delivery::Lost => interval,
            Delivery::Event(l)
            | Delivery::Repeated(l)
            | Delivery::Rescan(l)
            | Delivery::Error(l) => interval.min(l + 21 + MAX_DELAY_MS),
            Delivery::Recorded(_) => unreachable!("no seed makes one"),
        }
    }

    fn fresh_dump(root: &str) -> Option<String> {
        let ws = load_workspace(root).ok()?;
        let fresh = crate::store::open_database(":memory:").unwrap();
        crate::index::index_workspace(&ws, &fresh, &crate::index::frontend::Native).ok()?;
        Some(fresh.dump().unwrap().to_json())
    }

    /// Runs the kept changes of a seed through the loop and checks each property under its own failure identity.
    fn run_watch(seed: u64, keep: &[usize]) -> Outcome {
        // one directory per run: tests in other threads run seeds too
        static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = RUNS.fetch_add(1, Ordering::SeqCst);
        let dir = TmpDir::canonical(&format!("watch-sim-{seed}-{n}"));
        std::fs::write(dir.join("a.py"), py("a", 0)).unwrap();
        let (interval, all) = changes(seed);
        let plan: Vec<Planned> = keep.iter().map(|i| all[*i].clone()).collect();
        let fail = |identity: &'static str, step: usize, detail: String| {
            Outcome::Fail(Failure {
                identity,
                step,
                detail: format!("interval {interval}: {detail}"),
            })
        };
        let last = plan.iter().filter_map(|p| p.at).max().unwrap_or(0);
        let mut host = Sim::new(&dir, last + interval + MAX_DELAY_MS + 1_000, plan);
        let state = host.state.clone();
        let store = crate::store::open(dir.str()).unwrap();
        let mut session = Session::new(dir.str(), store).unwrap();
        let mut stale = Vec::new();
        run(
            dir.str(),
            interval,
            &mut host,
            &|| {
                let s = state.borrow();
                s.clock >= s.end || s.invalid.is_some()
            },
            || {
                let r = session.refresh().map_err(|e| e.to_string());
                let mut s = state.borrow_mut();
                let clock = s.clock;
                s.refreshes.push((clock, r.is_err()));
                if r.is_ok()
                    && Some(session.store.dump().unwrap().to_json()) != fresh_dump(dir.str())
                {
                    stale.push(clock);
                }
                // a change made after this refresh planned: a later one finds it
                while s.plan.front().is_some_and(|p| p.at.is_none()) {
                    let p = s.plan.pop_front().unwrap();
                    s.apply(p);
                }
                r
            },
            &|_| {},
        );
        let s = state.borrow();
        if let Some(e) = &s.invalid {
            return fail(INVALID, s.made.len(), e.clone());
        }
        if !stale.is_empty() {
            return fail(
                "stale-refresh",
                s.made.len(),
                format!("refreshes at {stale:?} left an index unlike a fresh one"),
            );
        }
        for (i, (at, seen, delivery, what)) in s.made.iter().enumerate() {
            match s.refreshes.get(*seen) {
                Some((start, _)) if *start <= at + bound(delivery, interval) => {}
                r => {
                    return fail(
                        "change-not-found-in-bound",
                        i,
                        format!(
                            "{what} at {at} ms ({delivery:?}) waited for {r:?}; refreshes {:?}",
                            s.refreshes
                        ),
                    );
                }
            }
        }
        for w in s.refreshes.windows(2) {
            let (gap, failed) = (w[1].0 - w[0].0, w[0].1);
            if failed && gap > interval.min(RETRY_MS) {
                return fail(
                    "failed-refresh-not-retried",
                    s.made.len(),
                    format!(
                        "a failed refresh was retried after {gap} ms; all {:?}",
                        s.refreshes
                    ),
                );
            }
        }
        if s.refreshes.last().is_none_or(|r| r.1) {
            return fail(
                "no-good-last-refresh",
                s.made.len(),
                format!("the run did not end on a good refresh: {:?}", s.refreshes),
            );
        }
        Outcome::Pass {
            checks: s.refreshes.len(),
        }
    }

    /// A kept list whose rename or removal names a file an earlier, dropped change made cannot run: it is its own
    /// failure, which shrinking never keeps in place of the one it shrinks.
    #[test]
    fn a_change_that_cannot_be_made_alone_is_invalid() {
        let (seed, i) = (1..200)
            .find_map(|seed| {
                changes(seed).1.iter().position(|p| matches!(&p.change, Change::Rename(a, _) | Change::Remove(a) if a != "a.py")).map(|i| (seed, i))
            })
            .unwrap();
        assert!(
            matches!(run_watch(seed, &[i]), Outcome::Fail(f) if f.identity == INVALID),
            "seed {seed} change {i}"
        );
    }

    /// The loop in virtual time over generated changes: every change is found by a refresh within its bound (one
    /// interval when its event is lost, the burst's longest delay after a late, repeated, rescan or error event),
    /// every good refresh leaves the index equal to a fresh one, and a failed refresh is retried within RETRY_MS. No
    /// sleep, no timing luck: SKIM_SEED=<n> replays one seed; a failure is shrunk to the changes it needs and saved
    /// under target/skim-replays (SKIM_REPLAY=<file> runs it again).
    #[test]
    fn simulated() {
        run_generated(
            "watch-simulated",
            "cargo test -p skim --lib watch::tests::simulated",
            &std::env::var_os("SKIM_REPLAY_DIR").map_or_else(
                || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/skim-replays"),
                PathBuf::from,
            ),
            &seeds(1, 24),
            |seed| changes(seed).1.len(),
            run_watch,
        );
    }
}
