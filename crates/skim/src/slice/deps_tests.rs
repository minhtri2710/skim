//! Delivery composed through call arguments (deps.rs, SourceView::deliver): which parameters of a callee take the values
//! of the delivery, for TypeScript and a tree-sitter language, derived lazily from the flow graph and reused across
//! paths.

use std::collections::BTreeSet;

use super::deps::Delivery;
use super::source::SourceView;
use super::stmt::Reason;
use crate::nav::nav_tests::indexed;
use crate::tmpdir::TmpDir;
use skim_core::model::SymbolFact;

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

fn slots(of: &[usize]) -> Delivery {
    Delivery::Slots(of.iter().copied().collect::<BTreeSet<_>>())
}

impl Program {
    fn line(&self, needle: &str) -> usize {
        self.text
            .lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no line with {needle}"))
            + 1
    }

    fn symbol(&self, qualified: &str) -> SymbolFact {
        self.store
            .list_symbols(Some(&self.file))
            .unwrap()
            .into_iter()
            .find(|s| s.id.ends_with(&format!("#{qualified}")))
            .unwrap_or_else(|| panic!("no symbol {qualified}"))
    }

    /// What the entry point's delivery reaches in the callee through the call on the line holding the text.
    fn deliver(&self, view: &SourceView, caller: &str, at: &str, callee: &str) -> Delivery {
        view.deliver(
            &Delivery::Entry,
            &self.symbol(caller),
            self.line(at),
            &self.symbol(callee),
        )
        .unwrap()
    }
}

const TS: &str = "declare function fresh(): string;
export function helper(a: string, b: string, c: string) {}
export function early(a: string, b: string) {}
export function entry(id: string, other: string, flag: boolean) {
  helper(id, fresh(), other);
  const copy = id;
  helper(fresh(), copy, 'x');
  let moved = id;
  moved = fresh();
  helper(moved, 'x', 'y');
  if (flag) {
    return;
  }
  early(other, id);
}
export function shadows(id: string) {
  {
    const id = fresh();
    helper(id, id, id);
  }
  helper(id, 'a', 'b');
}
export function unknowns(items: string[], id: string) {
  helper(...items);
  early(id);
  helper(id, id, id, id);
  helper(id, id, id); helper(id, id, id);
}
";

#[test]
fn a_helper_takes_the_delivery_in_the_slots_its_actuals_derive_from() {
    let p = program("deps-ts", "a.ts", TS);
    let view = SourceView::new(&p.ws, &p.store);
    // different actuals at different calls of one helper
    assert_eq!(
        p.deliver(&view, "entry", "helper(id, fresh()", "helper"),
        slots(&[0, 2])
    );
    assert_eq!(
        p.deliver(&view, "entry", "helper(fresh(), copy", "helper"),
        slots(&[1])
    );
    // a later assignment replaces the parameter: the stale value is not the delivery
    assert_eq!(
        p.deliver(&view, "entry", "helper(moved", "helper"),
        slots(&[])
    );
    // an early exit before the call does not change which values it receives
    assert_eq!(
        p.deliver(&view, "entry", "early(other, id)", "early"),
        slots(&[0, 1])
    );
}

#[test]
fn a_shadowing_binding_is_not_the_delivery() {
    let p = program("deps-shadow", "a.ts", TS);
    let view = SourceView::new(&p.ws, &p.store);
    assert_eq!(
        p.deliver(&view, "shadows", "helper(id, id, id)", "helper"),
        slots(&[])
    );
    assert_eq!(
        p.deliver(&view, "shadows", "helper(id, 'a'", "helper"),
        slots(&[0])
    );
}

#[test]
fn arguments_that_cannot_be_matched_carry_nothing() {
    let p = program("deps-unknown", "a.ts", TS);
    let view = SourceView::new(&p.ws, &p.store);
    // spread: positions unknown
    assert_eq!(
        p.deliver(&view, "unknowns", "helper(...items)", "helper"),
        Delivery::Unknown
    );
    // more arguments than parameters
    assert_eq!(
        p.deliver(&view, "unknowns", "helper(id, id, id, id)", "helper"),
        Delivery::Unknown
    );
    // two calls of the name on one line
    assert_eq!(
        p.deliver(&view, "unknowns", "helper(id, id, id); helper", "helper"),
        Delivery::Unknown
    );
    // fewer arguments than parameters: the missing ones carry nothing
    assert_eq!(
        p.deliver(&view, "unknowns", "early(id)", "early"),
        slots(&[0])
    );
    // an unknown delivery stays unknown, whatever the call passes
    let r = view
        .deliver(
            &Delivery::Unknown,
            &p.symbol("entry"),
            p.line("early(other, id)"),
            &p.symbol("early"),
        )
        .unwrap();
    assert_eq!(r, Delivery::Unknown);
}

#[test]
fn call_summaries_are_derived_on_demand_and_reused() {
    let p = program("deps-lazy", "a.ts", TS);
    let view = SourceView::new(&p.ws, &p.store);
    // opening symbols and units derives no summary
    p.symbol("entry");
    view.unit(&p.symbol("entry")).unwrap();
    assert_eq!(view.derived.get(), 0);
    // an unknown delivery derives none either
    view.deliver(
        &Delivery::Unknown,
        &p.symbol("entry"),
        p.line("early(other, id)"),
        &p.symbol("early"),
    )
    .unwrap();
    assert_eq!(view.derived.get(), 0);
    p.deliver(&view, "entry", "helper(id, fresh()", "helper");
    assert_eq!(view.derived.get(), 1);
    // the same call from another path, and another call on that line of the same function, reuse it
    p.deliver(&view, "entry", "helper(id, fresh()", "helper");
    view.deliver(
        &slots(&[1]),
        &p.symbol("entry"),
        p.line("helper(id, fresh()"),
        &p.symbol("helper"),
    )
    .unwrap();
    assert_eq!(view.derived.get(), 1);
    // another line is another summary
    p.deliver(&view, "entry", "early(other, id)", "early");
    assert_eq!(view.derived.get(), 2);
}

#[test]
fn the_delivery_reaches_a_callee_only_through_the_slots_the_caller_passed() {
    let p = program("deps-chain", "a.ts", TS);
    let view = SourceView::new(&p.ws, &p.store);
    // only the caller's second parameter (other) holds the delivery: copy and id, from the first, do not
    let from = slots(&[1]);
    let r = view
        .deliver(
            &from,
            &p.symbol("entry"),
            p.line("helper(fresh(), copy"),
            &p.symbol("helper"),
        )
        .unwrap();
    assert_eq!(r, slots(&[]));
    let r = view
        .deliver(
            &from,
            &p.symbol("entry"),
            p.line("early(other, id)"),
            &p.symbol("early"),
        )
        .unwrap();
    assert_eq!(r, slots(&[0]));
}

const PY: &str = "def helper(a, b):
    pass

class Repo:
    def save(self, key, extra):
        pass

    @staticmethod
    def make(key):
        pass

def entry(evt, other):
    repo = Repo()
    helper(evt['id'], 'x')
    helper(b=evt['id'], a='x')
    helper(*other)
    repo.save(evt['id'], other)
    Repo.make(evt['id'])
    fresh = make_id()
    helper(fresh, evt)
";

#[test]
fn the_syntax_languages_compose_through_receivers_and_keyword_arguments() {
    let p = program("deps-py", "a.py", PY);
    let view = SourceView::new(&p.ws, &p.store);
    assert_eq!(
        p.deliver(&view, "entry", "helper(evt['id'], 'x')", "helper"),
        slots(&[0])
    );
    assert_eq!(
        p.deliver(&view, "entry", "helper(fresh, evt)", "helper"),
        slots(&[1])
    );
    // keyword arguments and a splat leave the positions unknown
    assert_eq!(
        p.deliver(&view, "entry", "helper(b=", "helper"),
        Delivery::Unknown
    );
    assert_eq!(
        p.deliver(&view, "entry", "helper(*other)", "helper"),
        Delivery::Unknown
    );
    // self is not an argument: the first argument feeds the second slot
    assert_eq!(
        p.deliver(&view, "entry", "repo.save(", "Repo.save"),
        slots(&[1, 2])
    );
    // a decorated method may rebind its first parameter
    assert_eq!(
        p.deliver(&view, "entry", "Repo.make(", "Repo.make"),
        Delivery::Unknown
    );
}

#[test]
fn kept_summaries_live_for_one_index_generation() {
    let src = |actual: &str| {
        format!(
            "export function helper(a: string, b: string) {{}}\nexport function entry(id: string) {{\n  const other = 'x';\n  helper({actual}, 'y');\n}}\n"
        )
    };
    let p = program("deps-gen", "a.ts", &src("id"));
    let compiler = super::source::Compiler::default();
    let derive = |p: &Program, generation: u64| {
        let view = SourceView::kept(&p.ws, &p.store, generation, &compiler);
        let r = p.deliver(&view, "entry", "  helper(", "helper");
        (r, view.derived.get())
    };
    assert_eq!(derive(&p, 1), (slots(&[0]), 1));
    // the next view of the same generation takes the kept summary
    assert_eq!(derive(&p, 1), (slots(&[0]), 0));
    // a same-signature edit that changes the actual: a new generation derives again and agrees with a fresh view
    std::fs::write(
        std::path::Path::new(p._dir.str()).join("a.ts"),
        src("other"),
    )
    .unwrap();
    let (ws, store) = indexed(p._dir.str());
    let q = Program {
        ws,
        store,
        text: src("other"),
        ..p
    };
    let fresh = q.deliver(
        &SourceView::new(&q.ws, &q.store),
        "entry",
        "  helper(",
        "helper",
    );
    assert_eq!(derive(&q, 2), (fresh.clone(), 1));
    assert_eq!(fresh, slots(&[]));
}

#[test]
fn a_compiler_keeps_what_a_request_loaded_only_for_the_same_root_and_generation() {
    let p = program("compiler-keep", "a.ts", TS);
    let other = program("compiler-other", "a.ts", TS);
    let compiler = super::source::Compiler::default();
    assert_eq!(compiler.retained(), (0, 0));
    {
        let view = SourceView::kept(&p.ws, &p.store, 1, &compiler);
        view.loaded("a.ts").unwrap();
    }
    assert_eq!(compiler.retained().0, 1, "kept after the request");
    {
        // the same generation takes what was kept and hands it back
        let view = SourceView::kept(&p.ws, &p.store, 1, &compiler);
        assert_eq!(compiler.retained(), (0, 0), "taken by the view");
        view.loaded("a.ts").unwrap();
    }
    assert_eq!(compiler.retained().0, 1);
    {
        // another generation starts empty, and what it leaves replaces the old generation's
        let view = SourceView::kept(&p.ws, &p.store, 2, &compiler);
        assert_eq!(compiler.retained(), (0, 0));
        drop(view);
    }
    assert_eq!(
        compiler.retained(),
        (0, 0),
        "generation 1 is not kept beside 2"
    );
    {
        let view = SourceView::kept(&p.ws, &p.store, 3, &compiler);
        view.loaded("a.ts").unwrap();
    }
    {
        // another root at the same generation does not see it either
        let view = SourceView::kept(&other.ws, &other.store, 3, &compiler);
        assert_eq!(compiler.retained(), (0, 0));
        drop(view);
    }
    {
        let view = SourceView::kept(&p.ws, &p.store, 4, &compiler);
        view.loaded("a.ts").unwrap();
    }
    assert_eq!(compiler.clear().0, 1);
    assert_eq!(compiler.retained(), (0, 0));
}

const RUST: &str = "mod sys {
    unsafe extern \"C\" {
        fn probe(pid: i32) -> i32;
    }

    pub trait Port {
        fn send(&self, pid: i32) -> i32;
    }

    pub fn denied(pid: i32, port: &dyn Port) -> bool {
        let checked = unsafe { probe(pid) };
        checked == 1 || port.send(pid) == 1
    }
}
";

/// A function declared without a body (a Rust extern or trait signature) is an indexed symbol with no statement unit: a
/// delivery into it is unknown and its caller keeps its own unit, while a symbol whose start holds no declaration of
/// its kind is still a stale index.
#[test]
fn a_declaration_without_a_body_has_no_unit_and_its_caller_keeps_its_evidence() {
    let p = program("deps-rust-bodiless", "lib.rs", RUST);
    let view = SourceView::new(&p.ws, &p.store);
    for name in ["probe", "Port.send"] {
        assert!(view.unit(&p.symbol(name)).unwrap().is_none(), "{name}");
    }
    let call = "let checked = unsafe { probe(pid) };";
    assert_eq!(
        view.deliver(
            &slots(&[0]),
            &p.symbol("denied"),
            p.line(call),
            &p.symbol("probe")
        )
        .unwrap(),
        Delivery::Unknown
    );
    assert_eq!(
        p.deliver(&view, "denied", "port.send(pid)", "Port.send"),
        Delivery::Unknown
    );
    let denied = p.symbol("denied");
    let found = view
        .calls_on_lines(&denied, &[(p.line(call), "probe")])
        .unwrap()
        .remove(0);
    let texts: Vec<&str> = found.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(texts, ["probe(pid)"], "the call of the declaration");
    let slices = view.line_slices(&denied, p.line(call)).unwrap();
    assert!(
        slices
            .iter()
            .any(|s| s.lines.iter().any(|l| l.reason == Reason::Param)),
        "the call's slice reaches the caller's parameter: {slices:?}"
    );
    let mut moved = p.symbol("probe");
    moved.range.start_col += 1;
    let mut not_callable = p.symbol("probe");
    not_callable.kind = "class".into();
    for stale in [moved, not_callable] {
        let err = view.unit(&stale).map(|_| ()).unwrap_err();
        assert!(err.to_string().starts_with("no declaration for "), "{err}");
    }
}

/// An interface method has no statement unit, and an index whose symbol the text does not hold there is still
/// an error.
#[test]
fn interface_methods_have_no_unit_and_a_stale_index_is_an_error() {
    for (file, text) in [
        ("a.go", "package p\n\ntype C interface {\n\tRate() int\n}\n"),
        ("a.ts", "export interface C {\n  Rate(): number;\n}\n"),
        ("a.scala", "trait C {\n  def Rate(): Int\n}\n"),
        ("a.swift", "protocol C {\n  func Rate() -> Int\n}\n"),
    ] {
        let p = program(&format!("interface-unit-{}", &file[2..]), file, text);
        let view = SourceView::new(&p.ws, &p.store);
        let method = p.symbol("C.Rate");
        assert!(view.unit(&method).unwrap().is_none(), "{file}");
        let mut moved = method;
        moved.range.start_col += 1;
        let err = view.unit(&moved).map(|_| ()).unwrap_err();
        assert!(
            err.to_string().starts_with("no declaration for "),
            "{file}: {err}"
        );
    }
}

/// The parameters of an interface method are read however its interface is written, and an index whose symbol the text
/// does not hold there is still an error.
#[test]
fn go_interface_methods_are_read_where_they_stand_and_a_stale_index_is_an_error() {
    let p = program(
        "go-interface-params",
        "a.go",
        "package p\n\nimport \"fmt\"\n\ntype Own interface {\n\tA(x int) int\n\tB(x, y int); C()\n}\n\ntype One interface{ D(x int) }\n\ntype Emb interface {\n\tfmt.Stringer\n\tE(x int) error\n}\n\ntype Open interface { F(x int)\n\tG(x, y int) }\n\nfunc use(c interface{ H(x int) }) {\n\tc.H(1)\n}\n",
    );
    let view = SourceView::new(&p.ws, &p.store);
    let symbols = p.store.list_symbols(Some(&p.file)).unwrap();
    let read: Vec<(String, usize)> = symbols
        .iter()
        .filter(|s| s.name.len() == 1)
        .map(|s| {
            let params = view
                .go_params(s)
                .unwrap_or_else(|e| panic!("{}: {e}", s.id));
            (s.name.clone(), params.unwrap().len())
        })
        .collect();
    let want = [
        ("A", 1),
        ("B", 2),
        ("C", 0),
        ("D", 1),
        ("E", 1),
        ("F", 1),
        ("G", 2),
        ("H", 1),
    ];
    assert_eq!(read, want.map(|(n, k)| (n.to_string(), k)));
    for name in ["Own.A", "Open.F"] {
        let mut moved = p.symbol(name);
        moved.range.start_col += 1;
        let err = view.go_params(&moved).map(|_| ()).unwrap_err();
        assert!(err.to_string().starts_with("no declaration for "), "{err}");
    }
    std::fs::write(p._dir.join("a.go"), format!("{}\n// edited\n", p.text)).unwrap();
    let err = SourceView::new(&p.ws, &p.store)
        .go_params(&p.symbol("Own.A"))
        .map(|_| ())
        .unwrap_err();
    assert!(
        err.to_string().contains("changed since it was indexed"),
        "{err}"
    );
}
