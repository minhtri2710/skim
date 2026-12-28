//! Cross-file name resolution of Go, Python, Java and Rust, each with the case that must stay unresolved.

mod support;

use std::path::Path;

use skim::tmpdir::TmpDir;
use support::skim;

fn project(name: &str, files: &[(&str, &str)]) -> TmpDir {
    let root = TmpDir::canonical(&format!("res-{name}"));
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let run = skim(&root, &["index"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    root
}

fn callees(root: &Path, target: &str) -> String {
    let run = skim(root, &["query", "callees", target]);
    assert_eq!(run.code, 0, "{target}: {}", run.stderr);
    run.stdout
}

#[test]
fn go_import_is_named_by_the_package_clause() {
    let files = |pkg: &str| {
        vec![
            ("go.mod", "module example.com/app\ngo 1.21\n".to_string()),
            (
                "main.go",
                "package main\n\nimport \"example.com/app/util/v2\"\n\nfunc main() { helper.Run() }\n".to_string(),
            ),
            ("util/v2/u.go", format!("package {pkg}\n\nfunc Run() {{}}\n")),
        ]
    };
    let run = |name: &str, pkg: &str| {
        let f = files(pkg);
        let refs: Vec<(&str, &str)> = f.iter().map(|(a, b)| (*a, b.as_str())).collect();
        callees(&project(name, &refs), "main.go:main")
    };
    assert!(run("go-yes", "helper").contains("util/v2/u.go:Run"));
    // the name used at the call site is not the files' package: nothing may be guessed
    assert!(!run("go-no", "other").contains("util/v2/u.go:Run"));
}

#[test]
fn go_atomic_pointer_load_gives_the_type_it_points_to() {
    let main = "package app\n\nimport (\n\t\"sync/atomic\"\n\n\t\"example.com/app/src/rule\"\n)\n\ntype Hooks struct{}\n\nfunc (h *Hooks) Apply() {}\n\ntype State struct {\n\trules atomic.Pointer[rule.Set]\n\thooks atomic.Pointer[Hooks]\n}\n\ntype Sink struct{ s *State }\n\nfunc (k *Sink) Rules() {\n\tset := k.s.rules.Load()\n\tset.Apply()\n}\n\nfunc (k *Sink) Hooks() { k.s.hooks.Load().Apply() }\n\nfunc (k *Sink) Swapped() { k.s.rules.Swap(nil).Apply() }\n";
    let rule = "package rule\n\ntype Set struct{}\n\nfunc (s *Set) Apply() {}\n";
    let root = project(
        "go-atomic",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            ("src/app.go", main),
            ("src/rule/rule.go", rule),
        ],
    );
    assert_eq!(
        listed(&root, "callers", "src/rule/rule.go:Set.Apply"),
        ["src/app.go:Sink.Rules"]
    );
    assert_eq!(
        listed(&root, "callers", "src/app.go:Hooks.Apply"),
        ["src/app.go:Sink.Hooks"]
    );
    // a type of that name in another package is not the standard library's
    let own = main.replace("sync/atomic", "example.com/vendored/atomic");
    std::fs::write(root.join("src/app.go"), own).unwrap();
    assert!(listed(&root, "callers", "src/rule/rule.go:Set.Apply").is_empty());
}

#[test]
fn go_function_literals_bind_their_parameters() {
    let root = project(
        "go-literal",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            (
                "src/a.go",
                "package app\n\nimport \"io\"\n\ntype A struct{}\n\nfunc (a *A) Run() {}\n\ntype B struct{}\n\nfunc (b *B) Run() {}\n\ntype Log struct{}\n\nfunc (l *Log) Write(p []byte) {}\n\nfunc each(f any) {}\n\nfunc shadowed(x *A) { each(func(x *B) { x.Run() }) }\n\nfunc after(x *A) {\n\teach(func(x *B) {})\n\tx.Run()\n}\n\nfunc nested(x *A) { each(func(y *B) { each(func(z int) { y.Run() }) }) }\n\nfunc unnamed(x *A) { each(func(*B, int) { x.Run() }) }\n\nfunc blank(x *A) { each(func(_ *B) { x.Run() }) }\n\nfunc external() { each(func(w io.Writer) { w.Write(nil) }) }\n",
            ),
        ],
    );
    assert_eq!(
        listed(&root, "callers", "src/a.go:A.Run"),
        ["src/a.go:after", "src/a.go:blank", "src/a.go:unnamed"]
    );
    assert_eq!(
        listed(&root, "callers", "src/a.go:B.Run"),
        ["src/a.go:nested", "src/a.go:shadowed"]
    );
    // the only Write of the project is not the writer's
    assert!(listed(&root, "callers", "src/a.go:Log.Write").is_empty());
}

const OPEN_GO: &str = "package app\n\nimport (\n\t\"slices\"\n\t\"strings\"\n\t\"sync\"\n\t\"sync/atomic\"\n\n\t\"example.com/other/lib\"\n)\n\ntype Set struct{ hook func() }\n\nfunc (s *Set) Apply() {}\n\nfunc (s *Set) String() string { return \"\" }\n\nvar pool atomic.Pointer[Set]\n\nvar ready = func() {}\n\nfunc direct(s *Set) { s.Apply() }\n\nfunc stored() {\n\told := pool.Swap(nil)\n\told.Apply()\n}\n\nfunc third() { lib.Get().Apply() }\n\nfunc generic(all []*Set) { slices.MaxFunc(all, nil).Apply() }\n\nfunc param(ready func(), direct func()) { direct() }\n\nfunc field(s *Set) { s.hook() }\n\nfunc global() { ready() }\n\nfunc element(all []func()) { all[0]() }\n\nfunc made() func() { return nil }\n\nfunc result() { made()() }\n\nfunc known(b *strings.Builder, mu *sync.Mutex) string {\n\tmu.Lock()\n\tdone := func() { mu.Unlock() }\n\tdefer done()\n\tfunc() {}()\n\tb.Reset()\n\t_ = []byte(b.String())\n\treturn string(rune(len(b.String())))\n}\n\nfunc absent(v any) { v.(interface{ Nowhere() }).Nowhere() }\n";

/// The Unknown lines of contract that are about calls.
fn open_calls(root: &Path, target: &str) -> Vec<String> {
    let run = skim(root, &["contract", target]);
    assert_eq!(run.code, 0, "{target}: {}", run.stderr);
    let (_, unknown) = run.stdout.split_once("## Unknown").unwrap();
    unknown
        .lines()
        .filter(|l| l.starts_with("call ") || l.starts_with("none"))
        .map(str::to_string)
        .collect()
}

#[test]
fn go_calls_that_may_reach_the_project_are_said_to_be_unknown() {
    let root = project(
        "go-open",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            ("src/a.go", OPEN_GO),
            ("src/a_test.go", "package app\n"),
        ],
    );
    let value =
        |name: &str, line: i64| format!("call {name} at line {line} goes through a function value");
    let cases = [
        ("stored", "call Apply at line 26 not resolved".to_string()),
        ("third", "call Apply at line 29 not resolved".to_string()),
        ("generic", "call Apply at line 31 not resolved".to_string()),
        ("param", value("direct", 33)),
        ("field", value("hook", 35)),
        ("global", value("ready", 37)),
        ("element", value("all[0]", 39)),
        ("result", value("made()", 43)),
    ];
    for (f, want) in cases {
        assert_eq!(open_calls(&root, &format!("src/a.go:{f}")), [want], "{f}");
    }
    // external and builtin calls, closures, and a name nothing of the project has raise no alarm
    for f in ["direct", "known", "absent"] {
        assert_eq!(
            open_calls(&root, &format!("src/a.go:{f}")),
            ["none: every call and effect target above resolved"],
            "{f}"
        );
    }
    let may = "3 unresolved calls named Apply may reach it: src/a.go:26, src/a.go:29, src/a.go:31";
    for args in [
        &["refs", "src/a.go:Set.Apply"][..],
        &["refs", "src/a.go:Set.Apply", "--budget", "110"],
        &["query", "callers", "src/a.go:Set.Apply"],
    ] {
        let run = skim(&root, args);
        assert!(run.stdout.contains(may), "{args:?}: {}", run.stdout);
    }
    let run = skim(&root, &["refs", "src/a.go:Set.Apply"]);
    assert!(run.stdout.contains(": 1 of 1 call"), "{}", run.stdout);
    // a parameter of that name is not a call of the function
    let run = skim(&root, &["query", "callers", "src/a.go:direct"]);
    assert!(!run.stdout.contains("may reach it"), "{}", run.stdout);
}

const EMBED_GO: &str = "package app\n\nimport (\n\t\"sync\"\n\t\"sync/atomic\"\n\n\t\"example.com/other/lib\"\n)\n\ntype Set struct{}\n\nfunc (s *Set) Apply(x int) int { return x }\n\nfunc (s *Set) Lock() {}\n\ntype Value struct{ atomic.Pointer[Set] }\n\ntype Ref struct{ *atomic.Pointer[Set] }\n\ntype Deep struct {\n\tsync.Mutex\n\tValue\n}\n\ntype Case struct{ lib.Store[Set] }\n\ntype Client struct{ *lib.Client }\n\ntype Own struct {\n\tsync.Mutex\n\tSet\n}\n\ntype Guard struct{ sync.Mutex }\n\nfunc value(t *Value) int { return t.Load().Apply(1) }\n\nfunc ref(t *Ref) int { return t.Load().Apply(1) }\n\nfunc deep(t *Deep) int {\n\ts := t.Load()\n\treturn s.Apply(1)\n}\n\nfunc own(t *Own) int { return t.Apply(1) }\n\nfunc box(t *Case) int { return t.Get().Apply(1) }\n\nfunc client(t *Client) int { return t.Get().Apply(1) }\n\nfunc direct(c *lib.Client) int { return c.Get().Apply(1) }\n\nfunc guard(t *Guard) { t.Lock() }\n";

#[test]
fn go_members_of_embedded_external_types_may_give_project_values() {
    let root = project(
        "go-embed",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            ("src/a.go", EMBED_GO),
            ("src/a_test.go", "package app\n"),
        ],
    );
    let mut callers = listed(&root, "callers", "src/a.go:Set.Apply");
    callers.sort();
    assert_eq!(
        callers,
        ["deep", "own", "ref", "value"].map(|f| format!("src/a.go:{f}"))
    );
    for f in ["box", "client", "direct"] {
        let open = open_calls(&root, &format!("src/a.go:{f}"));
        assert!(
            matches!(&open[..], [l] if l.starts_with("call Apply at line")),
            "{f}: {open:?}"
        );
    }
    assert_eq!(
        open_calls(&root, "src/a.go:guard"),
        ["none: every call and effect target above resolved"]
    );
}

#[test]
fn go_later_results_of_a_call_have_their_declared_types() {
    let root = project(
        "go-later",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            (
                "src/a.go",
                "package app\n\nimport \"strings\"\n\nfunc own() {\n\t_, s, _ := parts()\n\ts.Apply(1)\n}\n\nfunc handle() {\n\t_, _, p := handles()\n\tp.Load().Apply(1)\n}\n\nfunc swap() {\n\t_, _, p := handles()\n\tp.Swap(nil).Apply(1)\n}\n\nfunc client() {\n\t_, c, _ := handles()\n\tc.Get().Apply(1)\n}\n\nfunc generic() {\n\t_, v := two[interface{ Apply(int) int }]()\n\tv.Apply(1)\n}\n\nfunc outside() {\n\t_, _, hits := parts()\n\thits.Load()\n\t_, b, _ := texts()\n\tb.Reset()\n}\n\nfunc iface() {\n\t_, h, _, _ := outer()\n\th.ServeHTTP(nil, nil)\n}\n\nfunc field() {\n\t_, _, s, _ := outer()\n\ts.Handler.ServeHTTP(nil, nil)\n}\n\nfunc hook() {\n\t_, _, _, c := outer()\n\tc.Apply(1)\n}\n\nfunc again() {\n\t_, err := strings.NewReader(\"\").ReadByte()\n\t_, _, err = texts()\n\t_ = err.Error()\n}\n\nfunc failed() {\n\t_, _, err := texts()\n\t_ = err.Error()\n}\n\nfunc declared() {\n\tvar _, _, hits = parts()\n\thits.Load()\n}\n",
            ),
            (
                "src/b.go",
                "package app\n\nimport (\n\t\"net/http\"\n\t\"strings\"\n\t\"sync/atomic\"\n\n\t\"example.com/app/src/bag\"\n\t\"example.com/other/lib\"\n)\n\nfunc outer() (int, http.Handler, *http.Server, *lib.Client) { return 0, nil, nil, nil }\n\nfunc parts() (int, *bag.Set, *atomic.Int64) { return 0, nil, nil }\n\nfunc texts() (n int, b *strings.Builder, err error) { return 0, nil, nil }\n\nfunc handles() (int, *lib.Client, *atomic.Pointer[bag.Set]) { return 0, nil, nil }\n\nfunc two[T any]() (n int, v T) { return }\n",
            ),
            (
                "src/bag/bag.go",
                "package bag\n\nimport \"net/http\"\n\ntype Set struct{}\n\nfunc (s *Set) Apply(x int) int { return x }\n\ntype Other struct{}\n\nfunc (o *Other) Apply(x int) int { return x }\n\nfunc (o *Other) Load() {}\n\nfunc (o *Other) Reset() {}\n\nfunc (o *Other) ServeHTTP(w http.ResponseWriter, r *http.Request) {}\n\nfunc (o *Other) Error() string { return \"\" }\n",
            ),
            ("src/a_test.go", "package app\n"),
        ],
    );
    let mut callers = listed(&root, "callers", "src/bag/bag.go:Set.Apply");
    callers.sort();
    assert_eq!(callers, ["src/a.go:handle", "src/a.go:own"]);
    // an interface may hold a value of the project, a field of another module's type a function of it
    for (f, name) in [
        ("swap", "Apply"),
        ("client", "Apply"),
        ("generic", "Apply"),
        ("hook", "Apply"),
        ("iface", "ServeHTTP"),
        ("field", "ServeHTTP"),
        ("failed", "Error"),
        ("again", "Error"),
    ] {
        let open = open_calls(&root, &format!("src/a.go:{f}"));
        assert!(
            matches!(&open[..], [l] if l.starts_with(&format!("call {name} at line"))),
            "{f}: {open:?}"
        );
    }
    for f in ["outside", "declared"] {
        assert_eq!(
            open_calls(&root, &format!("src/a.go:{f}")),
            ["none: every call and effect target above resolved"],
            "{f}"
        );
    }
}

#[test]
fn go_short_declarations_keep_the_type_of_a_variable_they_reuse() {
    let root = project(
        "go-reuse",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            (
                "src/a.go",
                "package app\n\nimport \"example.com/app/src/bag\"\n\nfunc variable() {\n\tvar h bag.Applier = &bag.Other{}\n\tn, h := pair()\n\t_ = n\n\th = &bag.Other{}\n\th.Apply(1)\n}\n\nfunc param(h bag.Applier) {\n\tn, h := pair()\n\t_ = n\n\th.Apply(1)\n}\n\nfunc result() (h bag.Applier) {\n\tn, h := pair()\n\t_ = n\n\th.Apply(1)\n\treturn\n}\n\nfunc literal() {\n\t_ = func(h bag.Applier) {\n\t\tn, h := pair()\n\t\t_ = n\n\t\th.Apply(1)\n\t}\n}\n\nfunc received(c chan bag.Applier) {\n\tselect {\n\tcase h := <-c:\n\t\tn, h := pair()\n\t\t_ = n\n\t\th.Apply(1)\n\t}\n}\n\nfunc switched(v any) {\n\tswitch h := v.(type) {\n\tcase bag.Applier:\n\t\tn, h := pair()\n\t\t_ = n\n\t\th.Apply(1)\n\t}\n}\n\nfunc again() {\n\t_, h := pair()\n\tn, h := pair()\n\t_ = n\n\th.Apply(1)\n}\n\nfunc block(h bag.Applier) {\n\t{\n\t\t_, h := pair()\n\t\th.Apply(1)\n\t}\n}\n\nfunc after(h bag.Applier) {\n\tif n, h := pair(); n > 0 && h != nil {\n\t\tm, h := pair()\n\t\t_ = m\n\t\th.Apply(1)\n\t}\n}\n\nfunc beside() {\n\tif h := bag.Applier(nil); h != nil {\n\t\treturn\n\t}\n\t_, h := pair()\n\th.Apply(1)\n}\n\nfunc loop() {\n\tfor h := bag.Applier(nil); h == nil; {\n\t\t_, h := pair()\n\t\th.Apply(1)\n\t}\n}\n\nfunc first() {\n\tvar h bag.Applier = &bag.Other{}\n\th, n := one(), 1\n\t_ = n\n\th.Apply(1)\n}\n\nfunc several(h bag.Applier) {\n\th, n := swapped()\n\t_ = n\n\th.Apply(1)\n}\n\nfunc inferred() {\n\th := applier()\n\th, n := one(), 1\n\t_ = n\n\th.Apply(1)\n}\n\nfunc outside(h bag.Applier) {\n\tif h := one(); h != nil {\n\t\treturn\n\t}\n\tswitch h := one(); h {\n\t}\n\tn, h := pair()\n\t_ = n\n\th.Apply(1)\n}\n\nfunc same() {\n\th := one()\n\th, n := one(), 1\n\t_ = n\n\th.Apply(1)\n}\n\nfunc value() {\n\tf := func() {}\n\tf, n := picked(), 1\n\t_ = n\n\tf()\n}\n",
            ),
            (
                "src/b.go",
                "package app\n\nimport \"example.com/app/src/bag\"\n\nfunc pair() (int, *bag.Set) { return 0, nil }\n\nfunc one() *bag.Set { return nil }\n\nfunc swapped() (*bag.Set, int) { return nil, 0 }\n\nfunc applier() bag.Applier { return nil }\n\nfunc picked() func() { return nil }\n",
            ),
            (
                "src/bag/bag.go",
                "package bag\n\ntype Applier interface{ Apply(x int) int }\n\ntype Set struct{}\n\nfunc (s *Set) Apply(x int) int { return x }\n\ntype Other struct{}\n\nfunc (o *Other) Apply(x int) int { return x }\n",
            ),
        ],
    );
    let callers = |target: &str| {
        let mut callers = listed(&root, "callers", target);
        callers.retain(|c| c.starts_with("src/a.go"));
        callers.sort();
        callers
    };
    let named =
        |forms: &[&str]| -> Vec<String> { forms.iter().map(|f| format!("src/a.go:{f}")).collect() };
    let applier = callers("src/bag/bag.go:Applier.Apply");
    assert_eq!(
        applier,
        named(&[
            "first", "inferred", "literal", "outside", "param", "result", "several", "variable",
        ])
    );
    // those calls may reach Set.Apply by dispatch; the others are typed as *Set
    let mut set = callers("src/bag/bag.go:Set.Apply");
    set.retain(|c| !applier.contains(c));
    assert_eq!(
        set,
        named(&["after", "again", "beside", "block", "loop", "same"])
    );
    for (f, call) in [
        ("received", "call Apply at line"),
        ("switched", "call Apply at line"),
        ("value", "call f at line"),
    ] {
        let open = open_calls(&root, &format!("src/a.go:{f}"));
        assert!(open.iter().any(|l| l.starts_with(call)), "{f}: {open:?}");
    }
}

#[test]
fn go_variables_of_external_types_may_hold_values_of_the_project() {
    let root = project(
        "go-named",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            (
                "src/a.go",
                "package app\n\nimport \"net/http\"\n\nfunc iface() (h http.Handler) {\n\th = &Mine{}\n\th.ServeHTTP(nil, nil)\n\treturn\n}\n\nfunc field() (s *http.Server) {\n\ts = &http.Server{Handler: &Mine{}}\n\ts.Handler.ServeHTTP(nil, nil)\n\treturn\n}\n\nfunc alias() (s *http.Server) {\n\th := s.Handler\n\th.ServeHTTP(nil, nil)\n\treturn\n}\n\nfunc literal() {\n\t_ = func() (h http.Handler) {\n\t\th.ServeHTTP(nil, nil)\n\t\treturn\n\t}\n}\n\nfunc inBox() (b *Box) {\n\tb.Handler.ServeHTTP(nil, nil)\n\treturn\n}\n\nfunc laterBox() {\n\t_, b := box()\n\tb.Handler.ServeHTTP(nil, nil)\n}\n\nfunc laterEmbeds() {\n\t_, e := embeds()\n\te.ServeHTTP(nil, nil)\n}\n\nfunc reused(s *http.Server) {\n\tn, s := server()\n\t_ = n\n\ts.Handler.ServeHTTP(nil, nil)\n}\n\nfunc reusedBox(b *Box) {\n\tn, b := box()\n\t_ = n\n\tb.Handler.ServeHTTP(nil, nil)\n}\n\nfunc reusedFirst(h http.Handler) {\n\th, n := mine(), 1\n\t_ = n\n\th.ServeHTTP(nil, nil)\n}\n\nfunc hook() {\n\t_, s := server()\n\ts.ConnState(nil, 0)\n}\n\nfunc certain() (b *Box) {\n\tb.hits.Load()\n\tb.Own()\n\treturn\n}\n",
            ),
            (
                "src/h.go",
                "package app\n\nimport (\n\t\"net/http\"\n\t\"sync/atomic\"\n)\n\ntype Mine struct{}\n\nfunc (m *Mine) ServeHTTP(w http.ResponseWriter, r *http.Request) {}\n\nfunc (m *Mine) ConnState() {}\n\nfunc (m *Mine) Load() {}\n\nfunc (m *Mine) Close() {}\n\ntype Box struct {\n\tHandler http.Handler\n\thits    atomic.Int64\n}\n\nfunc (b *Box) Own() {}\n\ntype Embeds struct{ http.Handler }\n\nfunc box() (int, *Box) { return 0, nil }\n\nfunc embeds() (int, *Embeds) { return 0, nil }\n\nfunc server() (int, *http.Server) { return 0, nil }\n\nfunc mine() *Mine { return nil }\n",
            ),
        ],
    );
    let callers = |target: &str| {
        let mut callers = listed(&root, "callers", target);
        callers.sort();
        callers
    };
    assert_eq!(
        callers("src/h.go:Mine.ServeHTTP"),
        [
            "alias",
            "field",
            "iface",
            "inBox",
            "laterBox",
            "laterEmbeds",
            "literal",
            "reused",
            "reusedBox",
            "reusedFirst",
        ]
        .map(|f| format!("src/a.go:{f}"))
    );
    // ConnState is a function field of http.Server, Load a method of atomic.Int64
    assert_eq!(callers("src/h.go:Mine.ConnState"), ["src/a.go:hook"]);
    assert!(callers("src/h.go:Mine.Load").is_empty());
    assert_eq!(callers("src/h.go:Box.Own"), ["src/a.go:certain"]);
}

#[test]
fn go_types_declared_in_a_function_are_seen_only_in_their_block() {
    let package_type = "\ntype A struct{}\n\nfunc (a *A) Go() {}\n\ntype Holder struct{ a A }\n";
    let users = "package app\n\nimport \"example.com/app/src/bag\"\n\ntype B struct{}\n\nfunc (b *B) Go() {}\n\ntype C struct{}\n\nfunc (c *C) Go() {}\n\ntype Goer interface{ Go() }\n\nvar _ bag.Bag\n\nfunc pair() (int, A) { return 0, A{} }\n\nfunc own() {\n\ttype A struct{ B }\n\tvar a A\n\ta.Go()\n}\n\nfunc second() {\n\ttype A struct{ C }\n\ta := A{}\n\ta.Go()\n}\n\nfunc inner() {\n\ttype A struct{ B }\n\t{\n\t\ttype A struct{ C }\n\t\tvar a A\n\t\ta.Go()\n\t}\n\t_ = A{}\n}\n\nfunc outer() {\n\ttype A struct{ B }\n\t{\n\t\ttype A struct{ C }\n\t\t_ = A{}\n\t}\n\tvar a A\n\ta.Go()\n}\n\nfunc itself() {\n\ttype A struct {\n\t\tB\n\t\tnext *A\n\t}\n\tvar a A\n\ta.next.Go()\n}\n\nfunc converted() {\n\ttype A struct{ B }\n\tx := struct{ B }{}\n\ta := A(x)\n\ta.Go()\n}\n\nfunc imported() {\n\ttype bag struct{ B }\n\tb := bag{}\n\tb.Go()\n}\n\nvar literal = func() {\n\ttype A struct{ B }\n\tvar a A\n\ta.Go()\n}\n\nfunc early() {\n\tvar a A\n\ta.Go()\n\ttype A struct{ B }\n\t_ = A{}\n}\n\nfunc param(a A) { a.Go() }\n\nfunc variable() {\n\tvar a A\n\ta.Go()\n}\n\nfunc named() (a A) {\n\ta.Go()\n\treturn\n}\n\nfunc later() {\n\t_, a := pair()\n\ta.Go()\n}\n\nfunc composite() {\n\ta := A{}\n\ta.Go()\n}\n\nfunc conversion() {\n\tx := struct{}{}\n\ta := A(x)\n\ta.Go()\n}\n\nfunc field(h Holder) { h.a.Go() }\n\nfunc alias() {\n\ttype A = C\n\tvar a A\n\ta.Go()\n}\n\nfunc generic[A Goer](a A) { a.Go() }\n\ntype Box[A Goer] struct{ v A }\n\nfunc (b *Box[A]) run(a A) { a.Go() }\n";
    let bag = "package bag\n\ntype Bag struct{}\n";
    let beside = format!("package app\n{package_type}");
    let together = format!("{users}{package_type}");
    for (name, a, main) in [
        ("go-local-two", beside.as_str(), users),
        ("go-local-one", "package app\n", together.as_str()),
    ] {
        let root = project(
            name,
            &[
                ("go.mod", "module example.com/app\ngo 1.21\n"),
                ("src/a.go", a),
                ("src/main.go", main),
                ("src/bag/bag.go", bag),
            ],
        );
        let reached = |f: &str| {
            let mut out = listed(&root, "callees", &format!("src/main.go:{f}"));
            out.retain(|c| c.ends_with(".Go"));
            out.iter()
                .map(|c| c.rsplit(':').next().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        for f in ["own", "outer", "itself", "converted", "imported"] {
            assert_eq!(reached(f), ["B.Go"], "{name} {f}");
        }
        for f in ["second", "inner"] {
            assert_eq!(reached(f), ["C.Go"], "{name} {f}");
        }
        for f in [
            "early",
            "param",
            "variable",
            "named",
            "later",
            "composite",
            "conversion",
            "field",
        ] {
            assert_eq!(reached(f), ["A.Go"], "{name} {f}");
        }
        let mut callers = listed(&root, "callers", "src/main.go:B.Go");
        callers.sort();
        assert_eq!(
            callers,
            [
                "<module>",
                "converted",
                "imported",
                "itself",
                "outer",
                "own"
            ]
            .map(|f| format!("src/main.go:{f}")),
            "{name}"
        );
        // what the name of an alias or a type parameter stands for is not known
        for f in ["alias", "generic", "Box.run"] {
            let open = open_calls(&root, &format!("src/main.go:{f}"));
            assert!(
                open.iter().any(|l| l.starts_with("call Go at line")),
                "{name} {f}: {open:?}"
            );
        }
    }
}

#[test]
fn python_calls_that_may_reach_the_project_are_said_to_be_unknown() {
    let root = project(
        "py-open",
        &[
            ("pyproject.toml", "[project]\nname = \"app\"\n"),
            (
                "src/a.py",
                "import json\n\nclass Set:\n    def apply(self): pass\n\ndef typed(s: Set): s.apply()\n\ndef param(cb): cb()\n\ndef element(all): all[0]()\n\ndef known(path):\n    local = lambda: None\n    local()\n    names = []\n    names.append(str(path))\n    return json.dumps(sorted(names)).strip()\n",
            ),
            ("src/b.py", "def unknown(s): s.apply()\n"),
            ("tests/test_a.py", ""),
        ],
    );
    assert_eq!(
        open_calls(&root, "src/a.py:param"),
        ["call cb at line 8 goes through a function value"]
    );
    assert_eq!(
        open_calls(&root, "src/a.py:element"),
        ["call all[0] at line 10 goes through a function value"]
    );
    assert_eq!(
        open_calls(&root, "src/b.py:unknown"),
        ["call apply at line 1 not resolved"]
    );
    assert_eq!(
        open_calls(&root, "src/a.py:known"),
        ["none: every call and effect target above resolved"]
    );
}

#[test]
fn a_language_that_does_not_record_every_unresolved_call_claims_nothing() {
    let root = project(
        "ts-open",
        &[
            ("package.json", "{}"),
            (
                "src/a.ts",
                "export function run(cb: () => void): void { cb(); }\n",
            ),
            ("src/a.test.ts", "export {};\n"),
        ],
    );
    assert_eq!(
        open_calls(&root, "src/a.ts:run"),
        ["none recorded: a call the index could not resolve may be missing"]
    );
}

#[test]
fn contract_counts_go_test_files() {
    let root = project(
        "go-tests",
        &[
            ("go.mod", "module example.com/app\ngo 1.21\n"),
            ("src/a.go", "package app\n\nfunc Run() {}\n"),
            (
                "src/a_test.go",
                "package app\n\nimport \"testing\"\n\nfunc TestRun(t *testing.T) { Run() }\n",
            ),
        ],
    );
    let run = skim(&root, &["contract", "src/a.go:Run"]);
    assert!(run.stdout.contains("## Tests (1)"), "{}", run.stdout);
}

const PKG_INIT: &str = "from .impl import work\n";
const PKG_IMPL: &str = "def work(): pass\n";

#[test]
fn python_imports_follow_aliases_and_package_reexports() {
    let main = "from pkg import work\nfrom pkg.impl import work as w\nimport pkg.impl\n\nclass K:\n    def m(self): pass\n\ndef make() -> K: return K()\n\ndef run():\n    work()\n    w()\n    pkg.impl.work()\n    make().m()\n";
    let root = project(
        "py-yes",
        &[
            ("pkg/__init__.py", PKG_INIT),
            ("pkg/impl.py", PKG_IMPL),
            ("main.py", main),
        ],
    );
    let out = callees(&root, "main.py:run");
    assert!(out.contains("pkg/impl.py:work"), "{out}");
    assert!(out.contains("main.py:K.m"), "{out}");
    // a module that is not in the project is external, never one of the project's functions
    let external = project(
        "py-no",
        &[
            ("pkg/impl.py", PKG_IMPL),
            (
                "main.py",
                "from vendor import work\n\ndef run():\n    work()\n",
            ),
        ],
    );
    assert!(!callees(&external, "main.py:run").contains("pkg/impl.py"));
}

#[test]
fn rust_module_paths_resolve_and_ambiguous_globs_do_not() {
    let lib = "pub mod b; pub mod c; pub mod m; pub mod n;\n";
    let base: Vec<(&str, &str)> = vec![
        ("Cargo.toml", "[package]\nname = \"x\"\n"),
        ("src/lib.rs", lib),
        ("src/b.rs", "pub fn dup() {}\npub fn only_b() {}\n"),
        ("src/c.rs", "pub fn dup() {}\n"),
        ("src/n/mod.rs", "pub mod deep;\n"),
        ("src/n/deep.rs", "pub fn leaf() {}\n"),
    ];
    let with = |m: &'static str| {
        let mut f = base.clone();
        f.push(("src/m.rs", m));
        f
    };
    let m = "use crate::b::*;\nuse crate::c::*;\nuse crate::n::deep::leaf;\nuse crate::b::only_b as ob;\nmod inline { pub fn f() {} }\npub fn user() { dup(); ob(); leaf(); inline::f(); }\n";
    let out = callees(&project("rs-yes", &with(m)), "src/m.rs:user");
    assert!(
        out.contains("src/b.rs:only_b") && out.contains("src/n/deep.rs:leaf"),
        "{out}"
    );
    // dup() is exported by both glob imports: neither is chosen
    assert!(!out.contains(":dup"), "{out}");
    let unique = "use crate::c::*;\npub fn user() { dup(); }\n";
    let out = callees(&project("rs-uniq", &with(unique)), "src/m.rs:user");
    assert!(
        out.contains("src/c.rs:dup") && !out.contains("src/b.rs:dup"),
        "{out}"
    );
}

#[test]
fn rust_trait_calls_reach_every_implementation_and_only_those() {
    let lib = "pub trait Speak { fn speak(&self); }\npub struct D; pub struct C; pub struct Other;\nimpl Speak for D { fn speak(&self) {} }\nimpl Speak for C { fn speak(&self) {} }\nimpl Other { fn speak(&self) {} }\npub fn go(s: &dyn Speak) { s.speak(); }\n";
    let root = project(
        "rs-trait",
        &[
            ("Cargo.toml", "[package]\nname = \"x\"\n"),
            ("src/lib.rs", lib),
        ],
    );
    let out = callees(&root, "src/lib.rs:go");
    assert!(
        out.contains("D.speak") && out.contains("C.speak") && out.contains("Speak.speak"),
        "{out}"
    );
    assert!(!out.contains("Other.speak"), "{out}");
}

const REPO: &str = "package p;\npublic interface Repo { void save(); }\n";
const IMPL: &str = "package p;\nimport org.springframework.stereotype.Repository;\n@Repository\npublic class A implements Repo { public void save() {} }\n";
const UNRELATED: &str = "package p;\npublic class Unrelated { public void save() {} }\n";

#[test]
fn java_injected_fields_dispatch_to_implementations_only() {
    let svc = "package p;\nimport org.springframework.beans.factory.annotation.Autowired;\npublic class Svc {\n  @Autowired private Repo repo;\n  public void go() { repo.save(); }\n}\n";
    let root = project(
        "java",
        &[
            ("src/p/Repo.java", REPO),
            ("src/p/A.java", IMPL),
            ("src/p/Unrelated.java", UNRELATED),
            ("src/p/Svc.java", svc),
        ],
    );
    let out = callees(&root, "src/p/Svc.java:Svc.go");
    assert!(out.contains("A.save") && out.contains("Repo.save"), "{out}");
    assert!(!out.contains("Unrelated.save"), "{out}");
    // an untyped receiver is not guessed from the method name when several classes declare it
    let untyped = "package p;\npublic class Svc2 {\n  public void go(Object o) { o.save(); }\n}\n";
    let root = project(
        "java-untyped",
        &[
            ("src/p/A.java", IMPL),
            ("src/p/Unrelated.java", UNRELATED),
            ("src/p/Svc2.java", untyped),
        ],
    );
    let out = callees(&root, "src/p/Svc2.java:Svc2.go");
    assert!(!out.contains(".save"), "{out}");
}

const CALC: &str = "package p;\n\npublic class Calc {\n    public int add(int a, int b) { return a + b; }\n    public double add(double a, double b) { return a + b; }\n    public int add(int a, int b, int c) { return add(add(a, b), c); }\n    public long sum(long... xs) { return 0; }\n    public long sum(int a, int b) { return a + b; }\n    public void put(Object o) {}\n    public void put(String s) {}\n    public void box(Integer a) {}\n    public void box(long a) {}\n}\n";
const OTHER: &str =
    "package p;\n\npublic class Other {\n    public int add(int a, int b) { return a - b; }\n}\n";
const SUB: &str = "package p;\n\npublic class Sub extends Calc {\n    public double add(double a, double b) { return a * b; }\n}\n";
const USE: &str = "package p;\n\nimport ext.Thing;\n\npublic class Use {\n    private Calc calc = new Calc();\n    private int count = 3;\n\n    public int lit() { return calc.add(1, 2); }\n    public double dbl() { return calc.add(1.0, 2); }\n    public int typed(int x, int y) { return calc.add(x, y); }\n    public double typedD(double x) { return calc.add(x, x); }\n    public int nested(int x) { return calc.add(calc.add(x, x), count); }\n    public int unknown(Thing t) { return (int) calc.add(t.value(), 1); }\n    public int other(Other o) { return o.add(1, 2); }\n    public long var3() { return calc.sum(1, 2, 3); }\n    public long var2() { return calc.sum(1, 2); }\n    public void str(int x) { calc.put(\"a\" + x); }\n    public void obj() { calc.put(calc); }\n    public void boxed() { calc.box(1); }\n    public double inherited(Sub s) { return s.add(1, 2) + s.add(1.5, 2); }\n    public double expr(int x, double y) { return calc.add(-x + 1, x * 2) + calc.add(x + y, 'c'); }\n}\n";

/// The project callees (or callers) query lists of a target, one "target via kind at line" per item.
fn listed(root: &Path, which: &str, target: &str) -> Vec<String> {
    let run = skim(root, &["query", which, target]);
    assert_eq!(run.code, 0, "{target}: {}", run.stderr);
    run.stdout
        .lines()
        .filter(|l| l.starts_with("src/"))
        .map(|l| l.split("  [").next().unwrap().to_string())
        .collect()
}

#[test]
fn java_calls_bind_to_the_overload_their_arguments_select() {
    let root = project(
        "java-overload",
        &[
            ("src/p/Calc.java", CALC),
            ("src/p/Other.java", OTHER),
            ("src/p/Sub.java", SUB),
            ("src/p/Use.java", USE),
        ],
    );
    let (ii, dd) = ("src/p/Calc.java:Calc.add", "src/p/Calc.java:Calc.add@5");
    let callees = |m: &str| listed(&root, "callees", &format!("src/p/Use.java:Use.{m}"));
    // literals and declared parameter types: int arguments take the most specific int overload, never the double one
    // (nor Sub's override of it); a double argument only the double one, with its override
    for m in ["lit", "typed", "nested"] {
        assert_eq!(callees(m), [ii], "{m}");
    }
    for m in ["dbl", "typedD"] {
        assert_eq!(callees(m), [dd, "src/p/Sub.java:Sub.add"], "{m}");
    }
    // operators type their result: int arithmetic, double promotion, a char widened; String concatenation
    assert_eq!(callees("expr"), [ii, dd, "src/p/Sub.java:Sub.add"]);
    assert_eq!(callees("str"), ["src/p/Calc.java:Calc.put@10"]);
    // another receiver's method of the same name and parameters is not this one
    assert_eq!(callees("other"), ["src/p/Other.java:Other.add"]);
    // varargs only when no fixed-arity overload applies; boxing only when widening does not
    assert_eq!(callees("var3"), ["src/p/Calc.java:Calc.sum"]);
    assert_eq!(callees("var2"), ["src/p/Calc.java:Calc.sum@8"]);
    assert_eq!(callees("boxed"), ["src/p/Calc.java:Calc.box@12"]);
    // a project class is an Object and not a String
    assert_eq!(callees("obj"), ["src/p/Calc.java:Calc.put"]);
    // overloads of a class and its base: the subclass's (double, double), the base's (int, int)
    assert_eq!(callees("inherited"), [ii, "src/p/Sub.java:Sub.add"]);
    // the overload a nested call selects types the outer call
    assert_eq!(listed(&root, "callees", "src/p/Calc.java:Calc.add@6"), [ii]);
    let callers: Vec<String> = listed(&root, "callers", dd);
    assert_eq!(
        callers,
        [
            "src/p/Use.java:Use.dbl",
            "src/p/Use.java:Use.expr",
            "src/p/Use.java:Use.typedD"
        ]
    );
    // an argument of unknown type leaves the overload open: no edge to any of them, the call stays unresolved
    assert_eq!(callees("unknown"), Vec::<String>::new());
    let run = skim(&root, &["context", "src/p/Use.java:Use.unknown"]);
    assert!(
        run.stdout.contains("unresolved:add  at line 14"),
        "{}",
        run.stdout
    );
}

/// The facts of one absolute root do not depend on the directory skim is started from: the automatic type roots of a
/// project without a tsconfig are the root's (and its ancestors'), never the process's. Declarations under the
/// project's own node_modules/@types still type its calls.
#[test]
fn facts_of_a_root_do_not_depend_on_the_working_directory() {
    const TYPES: &str = "declare function ambientHelper(): string;\n";
    const SOURCE: &str = "export const label = ambientHelper();\n";
    let typed = |dir: &Path| {
        let d = dir.join("node_modules/@types/ambient");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("index.d.ts"), TYPES).unwrap();
        std::fs::write(
            d.join("package.json"),
            r#"{"name":"@types/ambient","types":"index.d.ts"}"#,
        )
        .unwrap();
    };
    let facts = |root: &Path, cwd: &Path| {
        let _ = std::fs::remove_dir_all(root.join(".skim"));
        let out = std::process::Command::new(support::BIN)
            .args(["index", "--root"])
            .arg(root)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let store = skim::store::open(root.to_str().unwrap()).unwrap();
        let dump = store.dump().unwrap();
        let o = dump.as_object().unwrap();
        ["symbols", "edges", "refs", "effects"]
            .iter()
            .map(|t| format!("{t}: {}", o.get(t).unwrap().to_json()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let with_types = TmpDir::canonical("cwd-with-types");
    typed(&with_types);
    let bare = TmpDir::canonical("cwd-bare");
    let root = TmpDir::canonical("cwd-root");
    std::fs::write(root.join("a.ts"), SOURCE).unwrap();
    let from_typed = facts(&root, &with_types);
    let from_bare = facts(&root, &bare);
    assert_eq!(from_typed, from_bare);
    assert!(
        from_typed.contains(r#""to_id":"unresolved:ambientHelper""#),
        "{from_typed}"
    );
    // the project's own type roots are used, from either directory
    typed(&root);
    let own = facts(&root, &bare);
    assert!(
        own.contains(r#""to_id":"ext:ambient#ambientHelper""#),
        "{own}"
    );
    assert_eq!(own, facts(&root, &with_types));
}
