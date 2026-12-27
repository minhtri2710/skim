//! Citation integrity: source lines are shown only from text equal to the indexed text of the snapshot the answer
//! reads, inside the file's project, and text and JSON carry the same lines.

use std::path::Path;

use crate::error::Error;
use crate::nav::context::NavContext;
use crate::nav::outline::outline;
use crate::nav::show::show;
use crate::ops::{Session, SliceMode, context, slice};
use crate::refs::refs::refs;
use crate::slice::graph::CallGraph;
use crate::slice::source::Compiler;
use crate::tmpdir::TmpDir;
use skim_core::model::sha256;
use skim_core::output::packet::{Basis, Packet, Surface, envelope, render_text};

const RULES: &str = "// rules\nexport function lateFee(days: number): number {\n  if (days > 30) {\n    return 2500;\n  }\n  return 0;\n}\n\nexport function lateFeeFor(days: number): number {\n  return lateFee(days);\n}\n";

fn write(root: &Path, file: &str, text: &str) {
    let p = root.join(file);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A session over an indexed copy of files at root.
fn session(dir: &TmpDir, files: &[(&str, &str)]) -> Session {
    for (f, t) in files {
        write(dir, f, t);
    }
    let mut s = Session::new(dir.str(), crate::store::open(dir.str()).unwrap()).unwrap();
    s.refresh().unwrap();
    s
}

fn stale(r: Result<Packet, Error>) -> String {
    match r {
        Err(Error::Stale(m)) => m,
        Err(e) => panic!("want a stale error, got {e:?}"),
        Ok(p) => panic!(
            "want a stale error, got {}",
            render_text(&p, Surface::Cli, None)
        ),
    }
}

fn cited(p: &Packet) -> Vec<(String, usize, Vec<String>)> {
    p.sections
        .iter()
        .flat_map(|s| &s.citations)
        .map(|c| (c.file.clone(), c.start, c.lines.clone()))
        .collect()
}

/// Every numbered line the text shows equals the line the JSON citations hold, and both are the file's own.
fn agree(p: &Packet, files: &[(&str, &str)]) {
    let json = serde_json::to_value(envelope(p, Surface::Cli, None)).unwrap();
    let cites = json["citations"].as_array().cloned().unwrap_or_default();
    assert!(!cites.is_empty(), "the envelope carries the citations");
    for c in &cites {
        let file = c["file"].as_str().unwrap();
        let start = c["start"].as_u64().unwrap() as usize;
        let text = files.iter().find(|(f, _)| *f == file).unwrap().1;
        let lines: Vec<&str> = text.split('\n').collect();
        for (i, l) in c["lines"].as_array().unwrap().iter().enumerate() {
            assert_eq!(
                l.as_str().unwrap(),
                lines[start + i - 1],
                "{file}:{}",
                start + i
            );
        }
        assert_eq!(c["basis"]["sourceHash"], sha256(text));
    }
    let text = render_text(p, Surface::Cli, None);
    for (file, start, lines) in cited(p) {
        for (i, l) in lines.iter().enumerate() {
            let n = start + i;
            assert!(
                text.lines().any(|t| t.trim_start() == format!("{n}| {l}")),
                "{file}:{n} is in the text"
            );
        }
    }
}

#[test]
fn context_cites_the_indexed_lines_and_json_carries_the_same() {
    let dir = TmpDir::canonical("cite-context");
    let files = [("ledger/rules.ts", RULES), ("package.json", "{}\n")];
    let s = session(&dir, &files);
    let p = context(&s, &Compiler::default(), "ledger/rules.ts:lateFee").unwrap();
    assert_eq!(
        cited(&p),
        vec![(
            "ledger/rules.ts".into(),
            2,
            RULES.lines().skip(1).take(6).map(String::from).collect()
        )]
    );
    agree(&p, &files);
    let json = serde_json::to_value(envelope(&p, Surface::Cli, None)).unwrap();
    assert_eq!(json["citations"][0]["basis"]["kind"], "indexed");
    assert_eq!(json["citations"][0]["basis"]["generation"], s.generation());
}

#[test]
fn a_span_ending_on_the_line_after_the_final_newline_cites_it() {
    let dir = TmpDir::canonical("cite-final-line");
    let files = [("ledger/rules.ts", RULES), ("package.json", "{}\n")];
    let s = session(&dir, &files);
    let p = context(&s, &Compiler::default(), "ledger/rules.ts").unwrap();
    let n = RULES.lines().count();
    let c = &p.sections.iter().flat_map(|s| &s.citations).next().unwrap();
    assert_eq!(
        (c.start, c.end, c.lines.last().unwrap().as_str()),
        (1, n + 1, "")
    );
    agree(&p, &files);
    // a file view ends at the last line of text
    let shown = s.with_nav(|ctx| show(ctx, "ledger/rules.ts")).unwrap();
    assert_eq!(shown.sections[0].citations[0].end, n);
}

#[test]
fn a_same_length_edit_after_the_index_is_stale_not_shown() {
    let dir = TmpDir::canonical("cite-same-length");
    let s = session(
        &dir,
        &[("ledger/rules.ts", RULES), ("package.json", "{}\n")],
    );
    // the span the index holds is unchanged, only the text in it: no line count or offset tells
    write(&dir, "ledger/rules.ts", &RULES.replace("2500", "9999"));
    let m = stale(context(&s, &Compiler::default(), "ledger/rules.ts:lateFee"));
    assert!(
        m.starts_with("status: stale: ledger/rules.ts changed since it was indexed"),
        "{m}"
    );
    let m = stale(s.with_nav(|ctx| show(ctx, "ledger/rules.ts:2-7")));
    assert!(m.contains("ledger/rules.ts"), "{m}");
    let m = stale(s.with_nav(|ctx| refs(ctx, "ledger/rules.ts:lateFee", "all")));
    assert!(m.contains("ledger/rules.ts"), "{m}");
    let m = stale(slice(
        &s,
        &Compiler::default(),
        "ledger/rules.ts:lateFeeFor",
        SliceMode::Forward,
        2,
        false,
    ));
    assert!(m.contains("ledger/rules.ts"), "{m}");
}

#[test]
fn a_unicode_edit_that_moves_spans_and_a_deletion_are_stale() {
    let dir = TmpDir::canonical("cite-unicode");
    let s = session(
        &dir,
        &[("ledger/rules.ts", RULES), ("package.json", "{}\n")],
    );
    // two lines with characters of 2, 3 and 4 UTF-8 bytes above the function move it two lines down
    write(
        &dir,
        "ledger/rules.ts",
        &format!("// phí trễ hạn é\n// 😀 ✓\n{RULES}"),
    );
    stale(context(&s, &Compiler::default(), "ledger/rules.ts:lateFee"));
    std::fs::remove_file(dir.join("ledger/rules.ts")).unwrap();
    let m = stale(context(&s, &Compiler::default(), "ledger/rules.ts:lateFee"));
    assert!(m.contains("cannot be read"), "{m}");
}

#[test]
fn after_a_refresh_the_moved_span_is_cited_from_the_new_text() {
    let dir = TmpDir::canonical("cite-refresh");
    let mut s = session(
        &dir,
        &[("ledger/rules.ts", RULES), ("package.json", "{}\n")],
    );
    let moved = format!("// phí trễ hạn é\n// 😀 ✓\n{RULES}");
    write(&dir, "ledger/rules.ts", &moved);
    s.refresh().unwrap();
    let p = context(&s, &Compiler::default(), "ledger/rules.ts:lateFee").unwrap();
    assert_eq!(cited(&p)[0].1, 4);
    agree(&p, &[("ledger/rules.ts", &moved)]);
}

#[test]
fn a_renamed_file_is_stale_until_a_refresh_cites_it_at_its_new_path() {
    let dir = TmpDir::canonical("cite-rename");
    let mut s = session(
        &dir,
        &[("ledger/rules.ts", RULES), ("package.json", "{}\n")],
    );
    std::fs::rename(dir.join("ledger/rules.ts"), dir.join("ledger/fees.ts")).unwrap();
    let m = stale(context(&s, &Compiler::default(), "ledger/rules.ts:lateFee"));
    assert!(m.contains("ledger/rules.ts cannot be read"), "{m}");
    s.refresh().unwrap();
    let p = context(&s, &Compiler::default(), "ledger/fees.ts:lateFee").unwrap();
    assert_eq!(cited(&p)[0].0, "ledger/fees.ts");
    agree(&p, &[("ledger/fees.ts", RULES)]);
}

#[test]
fn overloads_and_projects_cite_their_own_file_and_span() {
    let dir = TmpDir::canonical("cite-projects");
    let over = "export function pick(a: string): string;\nexport function pick(a: number): number;\nexport function pick(a: any): any {\n  return a;\n}\n";
    let other = "export function pick(a: string): string {\n  return a + \"!\";\n}\n";
    let files = [
        (
            "skim.workspace.yaml",
            "projects:\n  - { name: one, path: one }\n  - { name: two, path: two }\n",
        ),
        ("one/package.json", "{}\n"),
        ("one/src/pick.ts", over),
        ("two/package.json", "{}\n"),
        ("two/src/pick.ts", other),
    ];
    let s = session(&dir, &files);
    let p = context(&s, &Compiler::default(), "one/src/pick.ts:pick").unwrap();
    let c = cited(&p);
    assert_eq!((c[0].0.as_str(), c.len()), ("one/src/pick.ts", 1));
    agree(&p, &[("one/src/pick.ts", over)]);
    let p = context(&s, &Compiler::default(), "two/src/pick.ts:pick").unwrap();
    assert_eq!(cited(&p)[0].0, "two/src/pick.ts");
    agree(&p, &[("two/src/pick.ts", other)]);
    // the same text in another project's file is not that file's citation
    write(&dir, "one/src/pick.ts", other);
    stale(context(&s, &Compiler::default(), "one/src/pick.ts:pick"));
}

#[test]
fn a_file_the_index_does_not_hold_is_read_once_and_says_so() {
    let dir = TmpDir::canonical("cite-unindexed");
    let notes = "first\nsecond é\nthird\n";
    let s = session(&dir, &[("docs/notes.txt", notes), ("package.json", "{}\n")]);
    let p = s.with_nav(|ctx| show(ctx, "docs/notes.txt:2-3")).unwrap();
    agree(&p, &[("docs/notes.txt", notes)]);
    assert!(matches!(
        p.sections[0].citations[0].basis,
        Basis::Read { .. }
    ));
}

#[test]
fn a_link_out_of_the_project_is_no_file_and_never_read() {
    let dir = TmpDir::canonical("cite-link");
    let outside = TmpDir::canonical("cite-link-outside");
    write(
        &outside,
        "secret.ts",
        "export const canary = \"OUTSIDE-CANARY\";\n",
    );
    write(&dir, "package.json", "{}\n");
    write(&dir, "src/a.ts", "export const a = 1;\n");
    std::os::unix::fs::symlink(outside.join("secret.ts"), dir.join("src/leak.ts")).unwrap();
    std::os::unix::fs::symlink(dir.join("src/a.ts"), dir.join("src/alias.ts")).unwrap();
    let mut s = Session::new(dir.str(), crate::store::open(dir.str()).unwrap()).unwrap();
    s.refresh().unwrap();
    assert!(s.store.get_file("src/leak.ts").unwrap().is_none());
    // a link inside the project stays a file of it
    assert!(s.store.get_file("src/alias.ts").unwrap().is_some());
    for r in [
        s.with_nav(|ctx| show(ctx, "src/leak.ts")),
        s.with_nav(|ctx| outline(ctx, "src/leak.ts")),
    ] {
        let e = r.unwrap_err();
        assert!(matches!(e, Error::Target(_)), "{e:?}");
        assert!(!e.to_string().contains("CANARY"));
    }
    // the reader refuses the link even when it is asked directly
    let graph = CallGraph::new(&s.store);
    let ctx = NavContext::new(&s.store, &s.workspace, &graph);
    let e = ctx.sources.text("src/leak.ts").err().unwrap();
    assert!(
        e.to_string()
            .starts_with("status: unavailable: src/leak.ts resolves outside its project"),
        "{e}"
    );
}

/// A file is verified once per Sources: its text stays the one verified when the file is deleted later. A file never
/// verified is stale once deleted, and one read without being in the index is never taken for an indexed one.
#[test]
fn a_file_verified_once_keeps_its_text_and_only_an_indexed_file_counts_as_indexed() {
    let dir = TmpDir::canonical("cite-once");
    let s = session(
        &dir,
        &[
            ("ledger/rules.ts", RULES),
            ("ledger/other.ts", RULES),
            ("notes.txt", "a note\n"),
            ("package.json", "{}\n"),
        ],
    );
    let sources = super::Sources::new(&s.workspace, &s.store);
    let first = sources.indexed("ledger/rules.ts").unwrap();
    for f in ["ledger/rules.ts", "ledger/other.ts"] {
        std::fs::remove_file(dir.join(f)).unwrap();
    }
    let again = sources.indexed("ledger/rules.ts").unwrap();
    assert_eq!(
        (again.text.as_str(), &again.basis),
        (RULES, &first.basis),
        "the text verified before the file was deleted"
    );
    let error = |file: &str| match sources.indexed(file) {
        Err(Error::Stale(m)) => m,
        Err(e) => panic!("{file}: want a stale error, got {e:?}"),
        Ok(_) => panic!("{file}: want a stale error, got its text"),
    };
    assert!(error("ledger/other.ts").contains("cannot be read"));
    let note = sources.text("notes.txt").unwrap().unwrap();
    assert!(matches!(note.basis, Basis::Read { .. }));
    assert!(error("notes.txt").contains("is not in the index"));
}

/// What f returns; fails when it is still running after a time no read of a small project takes.
fn ended<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(f()));
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .expect("the read ends")
}

#[test]
fn a_file_replaced_by_a_fifo_is_refused_without_waiting_for_a_writer() {
    let got = ended(|| {
        let dir = TmpDir::canonical("cite-fifo");
        let s = session(
            &dir,
            &[("ledger/rules.ts", RULES), ("package.json", "{}\n")],
        );
        let path = dir.join("ledger/rules.ts");
        std::fs::remove_file(&path).unwrap();
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo only reads the NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let sources = super::Sources::new(&s.workspace, &s.store);
        [
            sources.indexed("ledger/rules.ts").err(),
            sources.text("ledger/rules.ts").err(),
        ]
        .map(|e| e.map(|e| e.to_string()).unwrap_or_default())
    });
    for e in got {
        assert!(e.contains("is not a regular file"), "{e}");
    }
}

/// The file is sparse and larger than memory: it can only be answered for by not reading it.
#[test]
fn a_too_large_file_is_not_read() {
    let none = ended(|| {
        let dir = TmpDir::canonical("cite-large");
        let s = session(&dir, &[("package.json", "{}\n")]);
        std::fs::File::create(dir.join("dump.txt"))
            .unwrap()
            .set_len(1 << 43)
            .unwrap();
        let sources = super::Sources::new(&s.workspace, &s.store);
        sources
            .text("dump.txt")
            .map(|t| t.is_none())
            .map_err(|e| e.to_string())
    });
    assert_eq!(none, Ok(true));
}
