//! How much work it is to read the head of a definition and the untracked files of a change, counted in bytes allocated,
//! not in seconds. A program of its own, as the counting allocator holds for all of it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use skim::blast::git::{Revision, diff, path_map};
use skim::blast::heads::Heads;
use skim::tmpdir::TmpDir;
use skim_core::model::{Range, SymbolFact};

struct Counting;

thread_local! {
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: every call goes on to the system's allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = BYTES.try_with(|b| b.set(b.get() + layout.size()));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Bytes allocated to read one Python head with n parameters, each with a comment behind it.
fn bytes(n: usize) -> usize {
    let parameters: String = (0..n)
        .map(|i| format!("    p{i:05}=0,  # note {i:05}\n"))
        .collect();
    let text = format!("def f(\n{parameters}):\n    return 1\n");
    let held: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let symbol = SymbolFact {
        id: "m.py#f".into(),
        kind: "function".into(),
        name: "f".into(),
        file: "m.py".into(),
        range: Range {
            start_line: 1,
            start_col: 1,
            end_line: n as i64 + 3,
            end_col: 13,
        },
        exported: true,
        signature: held[..200].into(),
        body_hash: "1".into(),
        decorators: vec![],
        concealed: String::new(),
    };
    let symbols = std::slice::from_ref(&symbol);
    let before = BYTES.get();
    let heads = Heads::read((&["m.py"], &[]), (symbols, &[]), |_, _| Some(text.clone()));
    let used = BYTES.get() - before;
    let head = heads.bare(true, &symbol).expect("the head was read");
    assert!(head.ends_with(&format!("p{:05}=0, )", n - 1)) && !head.contains("note"));
    used
}

/// Bytes allocated to read a Rust file with 300 functions over several lines, the last one's head with a note.
fn rust_bytes(note: &str) -> usize {
    let (mut text, mut symbols) = (String::new(), Vec::new());
    for i in 0..300 {
        let line = text.matches('\n').count() as i64 + 1;
        let note = if i == 299 { note } else { "" };
        let body = "    let b = a + 1;\n".repeat(20);
        text += &format!("fn f{i}(\n    a: i32,{note}\n) -> i32 {{\n{body}    a\n}}\n");
        symbols.push(SymbolFact {
            id: format!("m.rs#f{i}"),
            kind: "function".into(),
            name: format!("f{i}"),
            file: "m.rs".into(),
            range: Range {
                start_line: line,
                start_col: 1,
                end_line: line + 24,
                end_col: 2,
            },
            exported: false,
            signature: format!("fn f{i}( a: i32,{note} ) -> i32"),
            body_hash: "1".into(),
            decorators: vec![],
            concealed: String::new(),
        });
    }
    let before = BYTES.get();
    let heads = Heads::read((&["m.rs"], &[]), (&symbols, &[]), |_, _| Some(text.clone()));
    let used = BYTES.get() - before;
    for (i, s) in symbols.iter().enumerate() {
        let head = format!("fn f{i}( a: i32, ) -> i32");
        assert_eq!(heads.bare(true, s), Some(head.as_str()));
    }
    used
}

/// A file of which the index holds every head is not parsed again; a comment in one head shows what that takes.
#[test]
fn a_file_whose_heads_the_index_holds_is_not_parsed() {
    rust_bytes(" /* n */");
    let (held, parsed) = (rust_bytes(""), rust_bytes(" /* n */"));
    println!("GOT held {held} parsed {parsed}");
    assert!(3 * held < parsed, "{held} bytes held, {parsed} parsed");
}

/// Skim's own index and a large binary file are not read into memory when git lists them as untracked.
#[test]
fn an_untracked_index_or_binary_is_not_read_whole() {
    const SIZE: usize = 8 << 20;
    let root = TmpDir::canonical("untracked-work");
    std::fs::create_dir(root.join(".skim")).unwrap();
    let top = root.str();
    let git = |args: &[&str]| skim::git::git(top, args).unwrap();
    git(&["init", "-q"]);
    std::fs::write(root.join("a.ts"), "one\n").unwrap();
    git(&["add", "a.ts"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-q",
        "-m",
        "base",
    ]);
    // no NUL near its start: only its place says that it is not to be read
    std::fs::write(root.join(".skim/skim.db"), vec![b'x'; SIZE]).unwrap();
    std::fs::write(root.join("big.bin"), vec![0; SIZE]).unwrap();
    std::fs::write(root.join("new.txt"), "one\r\ntwo").unwrap();

    let ws = skim::workspace::load_workspace(top).unwrap();
    let repo = skim::git::repo_of(top).unwrap();
    let paths = path_map(&ws, &repo);
    let before = BYTES.get();
    let got = diff(&repo, &paths, "HEAD", &Revision::Worktree).unwrap();
    let used = BYTES.get() - before;

    let files: Vec<_> = got
        .iter()
        .map(|d| (d.new_path.as_deref().unwrap(), d.lines_added))
        .collect();
    assert_eq!(files, [("big.bin", 0), ("new.txt", 2)]);
    assert_eq!(got[1].added, [(1, "one".into()), (2, "two".into())]);
    assert!(used < SIZE / 8, "{used} bytes for a file of {SIZE}");
}

/// Twice the comments in one head are about twice the work, not four times.
#[test]
fn a_head_with_many_comments_is_read_once() {
    bytes(10);
    let (one, two) = (bytes(2000), bytes(4000));
    println!("GOT {one} {two} ratio {:.2}", two as f64 / one as f64);
    assert!(
        two < 3 * one,
        "{one} bytes for 2000 comments, {two} for 4000"
    );
}
