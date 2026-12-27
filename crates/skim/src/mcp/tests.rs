//! The worker pool: what a worker keeps is its own and is released when it is idle, and a lane holds a bounded number
//! of requests.

use std::sync::mpsc::channel;
use std::time::Duration;

use super::*;
use crate::nav::nav_tests::indexed;
use crate::slice::source::SourceView;
use crate::tmpdir::TmpDir;

fn pool(label: &str, idle: Duration) -> (TmpDir, Pool) {
    let dir = TmpDir::new(label);
    std::fs::write(
        std::path::Path::new(dir.str()).join("a.ts"),
        "export function a() { return 1; }\n",
    )
    .unwrap();
    let (_, store) = indexed(dir.str());
    let session = Session::new(dir.str(), store).unwrap();
    let root = session.root.clone();
    (dir, Pool::start(&root, session, idle, 0))
}

fn retained_after(pool: &Pool, load: bool) -> usize {
    on_writer(pool, load, true)
}

/// What the writer keeps after a job that loads a project when load, sent as a request or as background work.
fn on_writer(pool: &Pool, load: bool, request: bool) -> usize {
    let (tx, rx) = channel();
    let place = futures_lite_block(pool.writer.admit());
    let send = if request {
        Lane::send
    } else {
        Lane::send_background
    };
    send(
        &pool.writer,
        place,
        Box::new(move |w| {
            if load {
                let session = w.session.as_ref().unwrap();
                let view = SourceView::kept(&session.workspace, &session.store, 1, &w.compiler);
                view.loaded("a.ts").unwrap();
            }
            tx.send(w.compiler.retained().0).unwrap();
        }),
    );
    rx.recv_timeout(Duration::from_secs(10)).unwrap()
}

fn futures_lite_block<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(f)
}

#[test]
fn an_idle_worker_releases_what_it_kept_and_closing_the_pool_ends_its_threads() {
    let (_dir, pool) = pool("pool-idle", Duration::from_millis(150));
    assert_eq!(
        retained_after(&pool, true),
        1,
        "kept when the request's view ends"
    );
    // asking resets the idle timer, so wait without asking, then look once
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        retained_after(&pool, false),
        0,
        "released after the idle time"
    );
    pool.close();
}

/// The watcher refreshes on the writer between requests: that is not use, so it neither keeps the worker from going
/// idle nor keeps what it loads afterwards.
#[test]
fn background_work_neither_postpones_the_idle_release_nor_keeps_what_it_loads() {
    let (_dir, pool) = pool("pool-background", Duration::from_millis(300));
    assert_eq!(retained_after(&pool, true), 1);
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(900) {
        on_writer(&pool, false, false);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        on_writer(&pool, false, false),
        0,
        "released while the background ran"
    );
    std::thread::sleep(Duration::from_millis(400));
    on_writer(&pool, true, false);
    assert_eq!(
        on_writer(&pool, false, false),
        0,
        "not kept from background work"
    );
    pool.close();
}

/// A worker that loads the project again for each new index generation holds what the kept project holds: the
/// replaced project's compiler memory goes back, so the worker's own arena does not grow with the generations.
#[test]
fn reloading_for_new_generations_does_not_grow_the_worker() {
    let (_dir, pool) = pool("pool-generations", IDLE);
    let load_at = |generation: u64| {
        let (tx, rx) = channel();
        let place = futures_lite_block(pool.writer.admit());
        Lane::send(
            &pool.writer,
            place,
            Box::new(move |w| {
                let session = w.session.as_ref().unwrap();
                let view =
                    SourceView::kept(&session.workspace, &session.store, generation, &w.compiler);
                view.loaded("a.ts").unwrap().checker("a.ts").unwrap();
                drop(view);
                tx.send(tsrs_core::ptr::arena_used_bytes()).unwrap();
            }),
        );
        rx.recv_timeout(Duration::from_secs(30)).unwrap()
    };
    let settled = load_at(1);
    for generation in 2..5 {
        load_at(generation);
    }
    let after = load_at(5);
    assert!(
        after < settled + (16 << 10),
        "the worker's arena went from {settled} to {after} bytes over four generations"
    );
    pool.close();
}

#[test]
fn a_lane_admits_its_capacity_and_the_next_request_waits_for_a_place() {
    let (_dir, pool) = pool("pool-capacity", IDLE);
    let held: Vec<_> = (0..LANE_CAPACITY)
        .map(|_| pool.writer.try_admit().expect("room"))
        .collect();
    assert!(pool.writer.try_admit().is_none(), "full");
    drop(held);
    assert!(pool.writer.try_admit().is_some(), "places come back");
    pool.close();
}

fn sent_packet(title: &str, sections: &[(&str, &str)]) -> Packet {
    Packet {
        title: title.into(),
        sections: sections
            .iter()
            .map(|(t, l)| {
                Section::new(*t, vec![format!("{l}: a line long enough to reference"); 8])
            })
            .collect(),
        evidence: vec![],
        caveats: vec![],
        next: vec![],
        data: obj(vec![]),
    }
}

/// Across generations a reuse of the same request lists what each section became against the client's whole answer;
/// what it holds stays within its caps whatever the session asks.
#[test]
fn a_delta_classifies_sections_and_the_memory_stays_bounded() {
    let mut sent = SentSections::default();
    let none = |_: &str| None;
    let before = sent_packet(
        "context of a",
        &[("Symbol", "s"), ("Callers (2)", "x"), ("Effects", "e")],
    );
    sent.apply("a", before, 1, true, None, &none);
    let now = sent_packet(
        "context of a",
        &[("Symbol", "s"), ("Callers (1)", "y"), ("Callees (1)", "z")],
    );
    let out = sent.apply("a", now, 2, true, None, &none);
    let delta = &out.sections[0];
    assert_eq!(delta.title, "Delta since generation 1");
    assert_eq!(
        delta.lines[1..],
        [
            "unchanged: Symbol",
            "changed (sent again): Callers (1)",
            "added: Callees (1)",
            "removed (no longer holds): Effects",
        ]
    );
    assert_eq!(out.sections[1].lines[0], "unchanged since \"context of a\"");
    // a request answered over and over keeps one baseline; many requests keep the newest BASELINE_CAP
    for g in 3..10 {
        sent.apply(
            "a",
            sent_packet("context of a", &[("Symbol", "s")]),
            g,
            true,
            None,
            &none,
        );
    }
    for i in 0..(BASELINE_CAP * 3) {
        let p = sent_packet(&format!("t{i}"), &[(&format!("S{i}"), "l")]);
        sent.apply(&format!("r{i}"), p, 10, true, None, &none);
    }
    assert_eq!(sent.baselines.len(), BASELINE_CAP);
    assert!(sent.baselines.iter().all(|b| b.request != "a"));
    let big: Vec<(String, String)> = (0..SENT_CAP + 5)
        .map(|i| (format!("S{i}"), "l".to_string()))
        .collect();
    let big: Vec<(&str, &str)> = big.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    sent.apply("big", sent_packet("big", &big), 10, true, None, &none);
    assert_eq!(sent.sent.len(), SENT_CAP);
    assert!(
        sent.baselines.iter().all(|b| b.request != "big"),
        "too many sections for a baseline"
    );
}

/// A reader still on an older generation answers whole: it neither resets what the client was sent of the newer one nor
/// states a delta back to it.
#[test]
fn an_answer_of_an_older_generation_leaves_what_was_sent_alone() {
    let mut sent = SentSections::default();
    let none = |_: &str| None;
    let packet = |s: &str| sent_packet("context of a", &[("Symbol", s), ("Callers", "c")]);
    sent.apply("a", packet("new"), 2, true, None, &none);
    let late = sent.apply("a", packet("old"), 1, true, None, &none);
    let lines =
        |p: &Packet| -> Vec<Vec<String>> { p.sections.iter().map(|s| s.lines.clone()).collect() };
    assert_eq!(lines(&late), lines(&packet("old")));
    let again = sent.apply("a", packet("new"), 2, true, None, &none);
    assert!(
        again.sections.len() == 2
            && again
                .sections
                .iter()
                .all(|s| s.lines[0].starts_with(REFERENCE)),
        "{:?}",
        lines(&again)
    );
}

#[test]
fn the_tools_that_store_findings_are_not_announced_read_only() {
    for t in tools() {
        let hint = t.annotations.as_ref().and_then(|a| a.read_only_hint);
        assert_eq!(hint, Some(reads_only(&t.name)), "{}", t.name);
    }
}

#[test]
fn the_instructions_name_every_mode_of_the_tools() {
    for t in tools() {
        let entry = MCP_INSTRUCTIONS
            .split("\n  skim_")
            .find(|e| format!("skim_{e}").starts_with(&format!("{} ", t.name)))
            .unwrap_or_else(|| panic!("{} is not listed", t.name));
        let modes = &t.input_schema["properties"]["mode"]["enum"];
        for mode in modes.as_array().into_iter().flatten() {
            assert!(entry.contains(mode.as_str().unwrap()), "{} {mode}", t.name);
        }
    }
}
