//! Reaching definitions and control dependence of the statement flow graph, asserted on small programs: which
//! statements a call's arguments come from and which decisions guard it, independent of the reference fixtures.

use super::source::SourceView;
use super::stmt::Reason;
use crate::nav::nav_tests::indexed;
use crate::tmpdir::TmpDir;

struct Program {
    _dir: TmpDir,
    ws: crate::workspace::Workspace,
    store: crate::store::Store,
    file: String,
    text: String,
}

fn program(label: &str, file: &str, text: &str) -> Program {
    let dir = TmpDir::new(label);
    std::fs::write(std::path::Path::new(dir.str()).join(file), text).unwrap();
    let (ws, store) = indexed(dir.str());
    Program {
        _dir: dir,
        ws,
        store,
        file: file.into(),
        text: text.into(),
    }
}

impl Program {
    /// The 1-based line holding the text.
    fn line(&self, needle: &str) -> usize {
        self.text
            .lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no line with {needle}"))
            + 1
    }

    fn symbol(&self, name: &str) -> skim_core::model::SymbolFact {
        self.store
            .list_symbols(Some(&self.file))
            .unwrap()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("no symbol {name}"))
    }

    /// Lines of the given reason in the backward slice of the call on the line holding the text.
    fn slice(&self, name: &str, at: &str, reason: Reason) -> Vec<usize> {
        let view = SourceView::new(&self.ws, &self.store);
        let slices = view.line_slices(&self.symbol(name), self.line(at)).unwrap();
        slices
            .iter()
            .flat_map(|s| &s.lines)
            .filter(|l| l.reason == reason)
            .map(|l| l.start_line)
            .collect()
    }

    fn data(&self, name: &str, at: &str) -> Vec<usize> {
        self.slice(name, at, Reason::Data)
    }

    fn guards(&self, name: &str, at: &str) -> Vec<usize> {
        let view = SourceView::new(&self.ws, &self.store);
        view.conditions(&self.symbol(name), self.line(at))
            .unwrap()
            .iter()
            .filter(|c| c.kind == Reason::Guard)
            .map(|c| c.start_line)
            .collect()
    }
}

#[test]
fn a_later_assignment_kills_the_earlier_one() {
    let p = program(
        "flow-kill",
        "a.ts",
        "export function f(a: string) {
  let x = a;
  x = 'safe';
  sink(x);
}
declare function sink(s: string): void;
",
    );
    assert_eq!(p.data("f", "sink(x)"), vec![p.line("x = 'safe'")]);
}

#[test]
fn both_branches_reach_the_join() {
    let p = program(
        "flow-join",
        "a.ts",
        "export function f(a: string, b: string, c: boolean) {
  let x = '';
  if (c) {
    x = a;
  } else {
    x = b;
  }
  sink(x);
}
declare function sink(s: string): void;
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("x = a"), p.line("x = b")]
    );
}

#[test]
fn a_definition_later_in_a_loop_reaches_the_next_pass() {
    let p = program(
        "flow-loop",
        "a.ts",
        "export function f(a: string, c: boolean) {
  let x = 'first';
  while (c) {
    sink(x);
    x = a;
  }
}
declare function sink(s: string): void;
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("let x"), p.line("x = a")]
    );
}

#[test]
fn a_throw_ends_the_path_of_its_definition() {
    let p = program(
        "flow-throw",
        "a.ts",
        "export function f(a: string, c: boolean) {
  let x = 'safe';
  if (c) {
    x = a;
    throw new Error('no');
  }
  sink(x);
}
declare function sink(s: string): void;
",
    );
    assert_eq!(p.data("f", "sink(x)"), vec![p.line("let x")]);
}

#[test]
fn a_definition_in_try_reaches_the_code_after_the_catch() {
    let p = program(
        "flow-try",
        "a.ts",
        "export function f(a: string) {
  let x = 'safe';
  try {
    x = a;
    risky();
  } catch (e) {
    log(e);
  }
  sink(x);
}
declare function risky(): void;
declare function log(e: unknown): void;
declare function sink(s: string): void;
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("let x"), p.line("x = a")]
    );
}

#[test]
fn a_finally_block_runs_on_the_way_out() {
    let p = program(
        "flow-finally",
        "a.ts",
        "export function f(a: string) {
  let x = 'safe';
  try {
    return 1;
  } finally {
    x = a;
    sink(x);
  }
}
declare function sink(s: string): void;
",
    );
    assert_eq!(p.data("f", "sink(x)"), vec![p.line("x = a")]);
}

#[test]
fn switch_cases_fall_through_until_a_break() {
    let p = program(
        "flow-switch",
        "a.ts",
        "export function f(a: string, k: number) {
  let x = 'safe';
  switch (k) {
    case 1:
      x = a;
    case 2:
      one(x);
      break;
    case 3:
      two(x);
  }
}
declare function one(s: string): void;
declare function two(s: string): void;
",
    );
    assert_eq!(
        p.data("f", "one(x)"),
        vec![p.line("let x"), p.line("x = a")]
    );
    assert_eq!(p.data("f", "two(x)"), vec![p.line("let x")]);
}

#[test]
fn break_and_continue_leave_the_right_loop() {
    let p = program(
        "flow-jumps",
        "a.ts",
        "export function f(a: string, rows: string[]) {
  let x = 'start';
  outer: for (const r of rows) {
    for (const q of rows) {
      if (q) {
        x = a;
        break outer;
      }
      x = 'inner';
    }
    x = 'end';
  }
  sink(x);
}
declare function sink(s: string): void;
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("let x"), p.line("x = a"), p.line("x = 'end'"),]
    );
}

#[test]
fn an_early_return_guards_what_follows_not_what_precedes() {
    let p = program(
        "flow-guard",
        "a.ts",
        "export function f(a: string) {
  before(a);
  if (!a) {
    return;
  }
  after(a);
}
declare function before(s: string): void;
declare function after(s: string): void;
",
    );
    assert!(p.guards("f", "before(a)").is_empty());
    assert_eq!(p.guards("f", "after(a)"), vec![p.line("if (!a)")]);
}

#[test]
fn a_case_return_does_not_guard_a_sibling_case() {
    let p = program(
        "flow-case-guard",
        "a.ts",
        "export function f(k: string, d: boolean) {
  switch (k) {
    case 'a':
      if (d) return;
      one();
      break;
    case 'b':
      two();
      break;
  }
}
declare function one(): void;
declare function two(): void;
",
    );
    assert_eq!(p.guards("f", "one()"), vec![p.line("if (d)")]);
    assert!(p.guards("f", "two()").is_empty());
}

#[test]
fn offsets_after_astral_characters_still_resolve() {
    let p = program(
        "flow-utf16",
        "a.ts",
        "export function f(a: string) {
  let x = a; const mark = '😀😀';
  x = mark + a;
  sink(x);
}
declare function sink(s: string): void;
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("const mark"), p.line("x = mark")]
    );
}

#[test]
fn python_redefinition_and_loop_carry() {
    let p = program(
        "flow-py",
        "a.py",
        "def f(a, rows):
    x = a
    x = 'safe'
    for r in rows:
        sink(x)
        x = r
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("x = 'safe'"), p.line("x = r")]
    );
}

#[test]
fn java_switch_falls_through_old_style_cases() {
    let p = program(
        "flow-java",
        "A.java",
        "class A {
    void f(String a, int k) {
        String x = \"safe\";
        switch (k) {
            case 1:
                x = a;
            case 2:
                one(x);
                break;
            case 3:
                two(x);
        }
    }
    void one(String s) {}
    void two(String s) {}
}
",
    );
    assert_eq!(
        p.data("f", "one(x)"),
        vec![p.line("String x"), p.line("x = a")]
    );
    assert_eq!(p.data("f", "two(x)"), vec![p.line("String x")]);
}

#[test]
fn go_branch_definitions_join() {
    let p = program(
        "flow-go",
        "a.go",
        "package a

func f(a string, c bool) {
	x := \"\"
	if c {
		x = a
	} else {
		x = \"safe\"
	}
	sink(x)
}

func sink(s string) {}
",
    );
    assert_eq!(
        p.data("f", "sink(x)"),
        vec![p.line("x = a"), p.line("x = \"safe\"")]
    );
}
