//! Statement-level analysis inside one symbol, independent of the parser (src/slice/stmt.ts): the backward slice of
//! a call site, the conditions that decide whether it runs, the values its arguments are built from, and the flow
//! map. Adapters (stmt_ts for TypeScript, stmt_syntax for tree-sitter languages) reduce a symbol's code to a Unit;
//! everything here reads only the Unit. Offsets are UTF-16 code units into Unit.text.

use std::collections::{HashMap, HashSet};

use crate::js::{self, Object, Value};

/// The binding a read resolves to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// No symbol: unknown.
    Unknown,
    /// Bound outside the unit: an input.
    Outside,
    /// The binding inside the unit.
    Local(String),
}

/// A variable read.
#[derive(Clone, Debug, PartialEq)]
pub struct Ref {
    pub key: Key,
    pub name: String,
    /// Access text for flow maps: "req.body.items".
    pub access: String,
    /// The access with string-keyed subscripts too (evt["id"]), when it is longer than access.
    pub keyed: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteKind {
    Param,
    Decl,
    Assign,
    Loop,
}

impl WriteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WriteKind::Param => "param",
            WriteKind::Decl => "decl",
            WriteKind::Assign => "assign",
            WriteKind::Loop => "loop",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Write {
    pub start: usize,
    pub end: usize,
    pub key: String,
    pub name: String,
    pub kind: WriteKind,
    /// Offset of the write itself, for "before the sink".
    pub at: usize,
    /// Values flowing into the variable.
    pub reads: Vec<Ref>,
    /// Conditional expressions around the write inside its statement, outermost first.
    pub controls: Option<Vec<Header>>,
}

/// A condition inside an expression or a case label: the span shown and the values it reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    pub start: usize,
    pub end: usize,
    pub reads: Vec<Ref>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub start: usize,
    pub end: usize,
    /// 1-based column of the start, as facts record call sites.
    pub col: usize,
    pub text: String,
    /// Callee text for flow maps: "pool.query", "new URL".
    pub callee: String,
    /// Every value the call reads, its callee root and nested closures included.
    pub reads: Vec<Ref>,
    /// Conditional expressions around the call inside its statement, outermost first.
    pub controls: Vec<Header>,
    /// The values bound to the statement the call passes, in order: the items of a list literal argument or the
    /// arguments after the statement text. None when the arguments do not show them as a list.
    pub binds: Option<Vec<Bind>>,
}

/// One value bound to a statement placeholder.
#[derive(Clone, Debug, PartialEq)]
pub struct Bind {
    pub text: String,
    pub reads: Vec<Ref>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Runs only when the statement's header allows it (if/else, loop body, case, try block).
    Controlled,
    /// Runs regardless (catch, finally, a with body).
    Free,
    /// A nested function's body, run later.
    Closure,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub role: Role,
    pub stmts: Vec<Stmt>,
    /// A case label deciding this branch.
    pub label: Option<Header>,
    /// Bindings the branch introduces: closure parameters, the caught exception.
    pub params: Vec<Write>,
    /// Closures: conditional expressions around the function expression, outermost first.
    pub controls: Option<Vec<Header>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StmtKind {
    Action,
    Decision,
    Loop,
    Try,
    Return,
    Throw,
    Jump,
    /// Declarations without control flow (nested functions, classes, imports); flow maps skip them.
    Hidden,
}

impl StmtKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StmtKind::Action => "action",
            StmtKind::Decision => "decision",
            StmtKind::Loop => "loop",
            StmtKind::Try => "try",
            StmtKind::Return => "return",
            StmtKind::Throw => "throw",
            StmtKind::Jump => "jump",
            StmtKind::Hidden => "hidden",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub start: usize,
    pub end: usize,
    /// An if statement (else-if chains nest in the else branch): an early exit in a branch guards later statements.
    pub is_if: bool,
    /// End of the header (condition, loop head) for compound statements; end otherwise.
    pub header_end: usize,
    /// End of the span shown when the statement is a condition of a slice, when it differs from header_end.
    pub control_end: Option<usize>,
    /// Values read by the header of a compound statement, by the whole statement otherwise (closures included).
    pub reads: Vec<Ref>,
    /// Writes in the header or simple statement, not in branches.
    pub writes: Vec<Write>,
    /// Calls in the header or simple statement, not in branches.
    pub calls: Vec<Call>,
    pub branches: Vec<Branch>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub text: String,
    /// Function header (signature) when the unit is a function.
    pub entry: Option<Span>,
    pub params: Vec<Write>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Sink,
    Data,
    Param,
    Control,
    Guard,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Sink => "sink",
            Reason::Data => "data",
            Reason::Param => "param",
            Reason::Control => "control",
            Reason::Guard => "guard",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SliceLine {
    pub start_line: usize,
    pub end_line: usize,
    pub reason: Reason,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SinkLines {
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IntraSlice {
    /// Call site the slice is computed for.
    pub sink: SinkLines,
    /// Sorted by line; one entry per contributing statement or header.
    pub lines: Vec<SliceLine>,
    /// Names the slice reads from outside the symbol (closures, module scope, imports), sorted.
    pub inputs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    /// "control": an enclosing condition; "guard": an earlier if that returns or throws.
    pub kind: Reason,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
    /// Statements the condition depends on, including the condition itself.
    pub deps: Vec<SliceLine>,
}

/// A value a call's arguments are built from.
#[derive(Clone, Debug, PartialEq)]
pub struct CallValue {
    /// The binding inside the unit, or None for one bound outside it (module scope, imports).
    pub binding: Option<String>,
    /// The access path read ("evt.id"), or the binding's name when it is read whole.
    pub access: String,
    /// True when it derives from a parameter of the unit: what the function received.
    pub from_input: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub start_line: usize,
    pub text: String,
    pub from_input: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct CallValues {
    /// Sorted by access, then binding.
    pub values: Vec<CallValue>,
    /// Local definitions the arguments pass through, by line.
    pub definitions: Vec<Definition>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowNode {
    pub kind: &'static str,
    pub start_line: usize,
    pub end_line: usize,
    /// Nesting depth below the entry node.
    pub depth: usize,
    pub label: String,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub calls: Vec<String>,
}

const MAX_TEXT: usize = 160;
const MAX_LABEL: usize = 80;

/// text.replace(/\s+/g, " ").trim(), cut to max UTF-16 units with "...".
pub fn flat(text: &str, max: usize) -> String {
    let t = js::collapse_ws(text);
    if js::utf16_len(&t) > max {
        format!("{}...", js::slice_utf16(&t, 0, max - 3))
    } else {
        t
    }
}

fn unique_sorted(xs: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = xs.into_iter().collect::<HashSet<_>>().into_iter().collect();
    js::sort_strings(&mut v);
    v
}

/// Identity of a node of the unit (statements, writes, calls and headers are distinct objects in the reference).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Id {
    Stmt(*const Stmt),
    Write(*const Write),
    Call(*const Call),
    Header(*const Header),
}

/// A condition on the way from the unit to a statement: a compound statement's header, a case label or a
/// conditional expression.
#[derive(Clone)]
struct Control<'u> {
    key: Id,
    start: usize,
    end: usize,
    reads: &'u [Ref],
    is_loop: bool,
    /// End of the controlled statement, for loops.
    stmt_end: usize,
}

struct Seed<'u> {
    key: Id,
    start: usize,
    end: usize,
    reason: Reason,
    reads: &'u [Ref],
    controls: Vec<Control<'u>>,
}

struct Place<'u> {
    /// Enclosing (statement, branch) pairs, outermost first.
    path: Vec<(&'u Stmt, &'u Branch)>,
    /// The statement list holding the statement.
    siblings: &'u [Stmt],
}

/// One unit with its indexes: statement places, every write and every call.
pub struct Statements<'u> {
    pub unit: &'u Unit,
    units: Vec<u16>,
    line_starts: Vec<usize>,
    places: HashMap<*const Stmt, Place<'u>>,
    owners: HashMap<*const Write, Option<&'u Stmt>>,
    writes: Vec<&'u Write>,
    calls: Vec<(&'u Call, &'u Stmt)>,
}

impl<'u> Statements<'u> {
    pub fn new(unit: &'u Unit) -> Self {
        let units: Vec<u16> = unit.text.encode_utf16().collect();
        let mut line_starts = vec![0];
        for (i, &c) in units.iter().enumerate() {
            if c == 10 {
                line_starts.push(i + 1);
            }
        }
        let mut st = Statements {
            unit,
            units,
            line_starts,
            places: HashMap::new(),
            owners: HashMap::new(),
            writes: Vec::new(),
            calls: Vec::new(),
        };
        for p in &unit.params {
            st.add_write(p, None);
        }
        st.index(&unit.body, Vec::new());
        st.calls
            .sort_by(|a, b| a.0.start.cmp(&b.0.start).then(b.0.end.cmp(&a.0.end)));
        st
    }

    fn add_write(&mut self, w: &'u Write, owner: Option<&'u Stmt>) {
        self.writes.push(w);
        self.owners.insert(w as *const Write, owner);
    }

    fn index(&mut self, stmts: &'u [Stmt], path: Vec<(&'u Stmt, &'u Branch)>) {
        for s in stmts {
            self.places.insert(
                s as *const Stmt,
                Place {
                    path: path.clone(),
                    siblings: stmts,
                },
            );
            for w in &s.writes {
                self.add_write(w, Some(s));
            }
            for c in &s.calls {
                self.calls.push((c, s));
            }
            for b in &s.branches {
                for w in &b.params {
                    self.add_write(w, Some(s));
                }
                let mut p = path.clone();
                p.push((s, b));
                self.index(&b.stmts, p);
            }
        }
    }

    pub fn line(&self, offset: usize) -> usize {
        let (mut lo, mut hi) = (0usize, self.line_starts.len() - 1);
        while lo < hi {
            let mid = (lo + hi + 1) >> 1;
            if self.line_starts[mid] <= offset {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo + 1
    }

    fn slice(&self, start: usize, end: usize) -> String {
        let end = end.min(self.units.len());
        String::from_utf16_lossy(&self.units[start.min(end)..end])
    }

    /// Whole lines from the line of start to the line of end.
    fn line_text(&self, start: usize, end: usize) -> String {
        let from = self.line_starts[self.line(start) - 1];
        match self.line_starts.get(self.line(end)) {
            // slice(from, next - 1) with next - 1 < from yields ""
            Some(&next) => {
                if next - 1 < from {
                    String::new()
                } else {
                    self.slice(from, next - 1)
                }
            }
            None => self.slice(from, self.units.len()),
        }
    }

    /// Every call of the unit by start, outermost first (equal spans in statement order).
    pub fn calls(&self) -> Vec<&'u Call> {
        self.calls.iter().map(|c| c.0).collect()
    }

    /// Calls starting on a line, outermost first; with a column, the call starting there.
    pub fn calls_at(&self, line: usize, col: Option<usize>) -> Vec<&'u Call> {
        self.calls
            .iter()
            .map(|c| c.0)
            .filter(|c| self.line(c.start) == line && col.is_none_or(|x| c.col == x))
            .collect()
    }

    fn stmt_of(&self, call: &Call) -> &'u Stmt {
        self.calls
            .iter()
            .find(|c| std::ptr::eq(c.0, call))
            .expect("call of the unit")
            .1
    }

    fn stmt_control(s: &'u Stmt) -> Control<'u> {
        Control {
            key: Id::Stmt(s),
            start: s.start,
            end: s.control_end.unwrap_or(s.header_end),
            reads: &s.reads,
            is_loop: s.kind == StmtKind::Loop,
            stmt_end: s.end,
        }
    }

    /// Conditions deciding whether a statement runs, innermost first.
    fn controls_of(&self, s: &'u Stmt) -> Vec<Control<'u>> {
        let mut out = Vec::new();
        let path = &self.places[&(s as *const Stmt)].path;
        for &(stmt, branch) in path.iter().rev() {
            if branch.role == Role::Closure {
                out.extend(Self::headers(branch.controls.as_deref()));
            }
            if branch.role != Role::Controlled {
                continue;
            }
            if let Some(l) = &branch.label {
                out.push(Control {
                    key: Id::Header(l),
                    start: l.start,
                    end: l.end,
                    reads: &l.reads,
                    is_loop: false,
                    stmt_end: l.end,
                });
            }
            out.push(Self::stmt_control(stmt));
        }
        out
    }

    fn headers(hs: Option<&'u [Header]>) -> Vec<Control<'u>> {
        hs.unwrap_or(&[])
            .iter()
            .rev()
            .map(|h| Control {
                key: Id::Header(h),
                start: h.start,
                end: h.end,
                reads: &h.reads,
                is_loop: false,
                stmt_end: h.end,
            })
            .collect()
    }

    fn call_controls(&self, call: &'u Call) -> Vec<Control<'u>> {
        let mut out = Self::headers(Some(&call.controls));
        out.extend(self.controls_of(self.stmt_of(call)));
        out
    }

    fn exits(b: &Branch) -> bool {
        b.stmts
            .last()
            .is_some_and(|l| matches!(l.kind, StmtKind::Return | StmtKind::Throw | StmtKind::Jump))
    }

    /// Earlier statements in the enclosing statement lists that may exit before the statement runs.
    fn guards_before(&self, s: &'u Stmt) -> Vec<&'u Stmt> {
        let mut out = Vec::new();
        let mut current = s;
        loop {
            let place = &self.places[&(current as *const Stmt)];
            for sib in place.siblings {
                if std::ptr::eq(sib, current) {
                    break;
                }
                if sib.is_if
                    && sib
                        .branches
                        .iter()
                        .any(|b| b.role == Role::Controlled && Self::exits(b))
                {
                    out.push(sib);
                }
            }
            match place.path.last() {
                None => return out,
                Some(&(parent, _)) => current = parent,
            }
        }
    }

    fn exit_statement(g: &'u Stmt) -> &'u Stmt {
        let b = g
            .branches
            .iter()
            .find(|x| x.role == Role::Controlled && Self::exits(x))
            .unwrap();
        b.stmts.last().unwrap()
    }

    /// Def-use closure of the seeds, for values as they are when the sink runs.
    fn backward(&self, sink: &'u Call, seeds: Vec<Seed<'u>>) -> (Vec<SliceLine>, Vec<String>) {
        struct Walk<'a, 'u> {
            st: &'a Statements<'u>,
            lines: Vec<((usize, usize), SliceLine)>,
            seen: HashSet<Id>,
            work: Vec<&'u Ref>,
        }
        impl<'u> Walk<'_, 'u> {
            fn add(&mut self, start: usize, end: usize, reason: Reason) {
                let (start_line, end_line) = (self.st.line(start), self.st.line(end));
                let line = SliceLine {
                    start_line,
                    end_line,
                    reason,
                    text: flat(&self.st.line_text(start, end), MAX_TEXT),
                };
                match self
                    .lines
                    .iter_mut()
                    .find(|(k, _)| *k == (start_line, end_line))
                {
                    // a line keeps its first reason other than data; a line that writes a value stays data under a condition on the same line
                    Some((_, existing)) => {
                        if existing.reason != Reason::Data || reason == Reason::Control {
                            return;
                        }
                        *existing = line;
                    }
                    None => self.lines.push(((start_line, end_line), line)),
                }
            }
            fn include(
                &mut self,
                key: Id,
                start: usize,
                end: usize,
                reason: Reason,
                reads: &'u [Ref],
                controls: &[Control<'u>],
            ) {
                if !self.seen.insert(key) {
                    return;
                }
                self.add(start, end, reason);
                self.work.extend(reads.iter());
                for (i, c) in controls.iter().enumerate() {
                    self.include(
                        c.key,
                        c.start,
                        c.end,
                        Reason::Control,
                        c.reads,
                        &controls[i + 1..],
                    );
                }
            }
        }
        let loops_around_sink: Vec<Control> = self
            .call_controls(sink)
            .into_iter()
            .filter(|c| c.is_loop)
            .collect();
        let mut inputs: Vec<String> = Vec::new();
        let mut seen_keys: HashSet<&str> = HashSet::new();
        let mut w = Walk {
            st: self,
            lines: Vec::new(),
            seen: HashSet::new(),
            work: Vec::new(),
        };
        for s in &seeds {
            w.include(s.key, s.start, s.end, s.reason, s.reads, &s.controls);
        }
        while let Some(r) = w.work.pop() {
            let key = match &r.key {
                Key::Unknown => continue,
                Key::Outside => {
                    if !inputs.contains(&r.name) {
                        inputs.push(r.name.clone());
                    }
                    continue;
                }
                Key::Local(k) => k.as_str(),
            };
            if !seen_keys.insert(key) {
                continue;
            }
            for &wr in &self.writes {
                if wr.key != key {
                    continue;
                }
                let owner = self.owners[&(wr as *const Write)];
                let mut controls = Self::headers(wr.controls.as_deref());
                if let Some(o) = owner {
                    controls.extend(self.controls_of(o));
                }
                if wr.kind == WriteKind::Assign {
                    let before = wr.at < sink.start;
                    let in_loop = loops_around_sink
                        .iter()
                        .any(|l| l.start <= wr.at && wr.at < l.stmt_end);
                    if !before && !in_loop {
                        continue;
                    }
                }
                let reason = match wr.kind {
                    WriteKind::Param => Reason::Param,
                    WriteKind::Loop => Reason::Control,
                    _ => Reason::Data,
                };
                w.include(
                    Id::Write(wr),
                    wr.start,
                    wr.end,
                    reason,
                    &wr.reads,
                    &controls,
                );
            }
        }
        let mut lines: Vec<SliceLine> = w.lines.into_iter().map(|(_, l)| l).collect();
        lines.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then(a.end_line.cmp(&b.end_line))
        });
        js::sort_strings(&mut inputs);
        (lines, inputs)
    }

    /// Backward slice of a call site: data dependences, parameters, enclosing conditions and early-exit guards.
    pub fn intra_slice(&self, sink: &'u Call) -> IntraSlice {
        let mut seeds = vec![Seed {
            key: Id::Call(sink),
            start: sink.start,
            end: sink.end,
            reason: Reason::Sink,
            reads: &sink.reads,
            controls: self.call_controls(sink),
        }];
        for g in self.guards_before(self.stmt_of(sink)) {
            let exit = Self::exit_statement(g);
            seeds.push(Seed {
                key: Id::Stmt(g),
                start: g.start,
                end: g.header_end,
                reason: Reason::Guard,
                reads: &g.reads,
                controls: self.controls_of(g),
            });
            seeds.push(Seed {
                key: Id::Stmt(exit),
                start: exit.start,
                end: exit.header_end,
                reason: Reason::Guard,
                reads: &[],
                controls: self.controls_of(exit),
            });
        }
        let (lines, inputs) = self.backward(sink, seeds);
        IntraSlice {
            sink: SinkLines {
                start_line: self.line(sink.start),
                end_line: self.line(sink.end),
                text: flat(&sink.text, MAX_TEXT),
            },
            lines,
            inputs,
        }
    }

    /// Conditions that decide whether the call runs, each with its own backward slice.
    pub fn conditions_of(&self, sink: &'u Call) -> Vec<Condition> {
        let all = self.call_controls(sink);
        let mut nodes: Vec<(Control<'u>, Reason, Vec<Control<'u>>)> = all
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), Reason::Control, all[i + 1..].to_vec()))
            .collect();
        for g in self.guards_before(self.stmt_of(sink)) {
            nodes.push((Self::stmt_control(g), Reason::Guard, self.controls_of(g)));
        }
        let mut out: Vec<Condition> = nodes
            .into_iter()
            .map(|(c, kind, controls)| Condition {
                kind,
                start_line: self.line(c.start),
                end_line: self.line(c.end),
                text: flat(&self.slice(c.start, c.end), MAX_TEXT),
                deps: self
                    .backward(
                        sink,
                        vec![Seed {
                            key: c.key,
                            start: c.start,
                            end: c.end,
                            reason: kind,
                            reads: c.reads,
                            controls,
                        }],
                    )
                    .0,
            })
            .collect();
        out.sort_by_key(|c| c.start_line);
        out
    }

    /// True when the binding is a parameter or a local definition of it reads, transitively, a parameter.
    fn from_input(&self, key: &str, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(key.to_string()) {
            return false;
        }
        self.writes.iter().any(|w| {
            w.key == key
                && (w.kind == WriteKind::Param
                    || w.reads
                        .iter()
                        .any(|r| matches!(&r.key, Key::Local(k) if self.from_input(k, seen))))
        })
    }

    fn reads_input(&self, reads: &[Ref]) -> bool {
        reads
            .iter()
            .any(|x| matches!(&x.key, Key::Local(k) if self.from_input(k, &mut HashSet::new())))
    }

    /// The values a call's arguments are built from: every access path read, and through the local definitions of
    /// bindings read whole, the values those were built from. The callee's own receiver is left out.
    pub fn call_values(&self, call: &'u Call) -> CallValues {
        let is_callee = |r: &Ref| {
            call.callee == r.access
                || call.callee.starts_with(&format!("{}.", r.access))
                || call.callee == format!("new {}", r.access)
        };
        self.values_of(
            call.reads.iter().filter(|r| !is_callee(r)).collect(),
            call.start,
        )
    }

    /// The values each bound argument of a call is built from, in bind order; None when the call shows no bind list.
    pub fn bind_values(&self, call: &'u Call) -> Option<Vec<(&'u Bind, CallValues)>> {
        let binds = call.binds.as_ref()?;
        Some(
            binds
                .iter()
                .map(|b| (b, self.values_of(b.reads.iter().collect(), call.start)))
                .collect(),
        )
    }

    fn values_of(&self, mut work: Vec<&'u Ref>, call_start: usize) -> CallValues {
        let mut values: Vec<(String, CallValue)> = Vec::new();
        let mut definitions: Vec<Definition> = Vec::new();
        let mut expanded: HashSet<&str> = HashSet::new();
        while let Some(r) = work.pop() {
            let binding = match &r.key {
                Key::Unknown => continue,
                Key::Outside => None,
                Key::Local(k) => Some(k.as_str()),
            };
            let from_input = binding.is_some_and(|b| self.from_input(b, &mut HashSet::new()));
            let access = r.keyed.clone().unwrap_or_else(|| r.access.clone());
            let id = format!("{access}\0{}", binding.unwrap_or("null"));
            let v = CallValue {
                binding: binding.map(str::to_string),
                access: access.clone(),
                from_input,
            };
            match values.iter_mut().find(|(k, _)| *k == id) {
                Some((_, e)) => *e = v,
                None => values.push((id, v)),
            }
            let Some(binding) = binding else { continue };
            if access != r.name || !expanded.insert(binding) {
                continue;
            }
            for &w in &self.writes {
                if w.key != binding
                    || w.kind == WriteKind::Param
                    || (w.kind == WriteKind::Assign && w.at >= call_start)
                {
                    continue;
                }
                let line = self.line(w.start);
                let d = Definition {
                    start_line: line,
                    text: flat(&self.line_text(w.start, w.end), MAX_TEXT),
                    from_input: self.reads_input(&w.reads),
                };
                match definitions.iter_mut().find(|x| x.start_line == line) {
                    Some(e) => *e = d,
                    None => definitions.push(d),
                }
                work.extend(w.reads.iter());
            }
        }
        let mut values: Vec<CallValue> = values.into_iter().map(|(_, v)| v).collect();
        sort_values(&mut values);
        definitions.sort_by_key(|d| d.start_line);
        CallValues {
            values,
            definitions,
        }
    }

    /// Per-statement flow nodes: entry, decisions, loops, actions and exits with their reads, writes and calls.
    pub fn flow_map(&self) -> Vec<FlowNode> {
        let mut nodes = Vec::new();
        let unit = self.unit;
        if let Some(e) = unit.entry {
            nodes.push(FlowNode {
                kind: "entry",
                start_line: self.line(e.start),
                end_line: self.line(e.end),
                depth: 0,
                label: flat(&self.slice(e.start, e.end), MAX_LABEL),
                reads: vec![],
                writes: unit.params.iter().map(|p| p.name.clone()).collect(),
                calls: vec![],
            });
        }
        self.walk(
            &unit.body,
            if unit.entry.is_some() { 1 } else { 0 },
            &mut nodes,
        );
        nodes
    }

    fn walk(&self, stmts: &'u [Stmt], depth: usize, nodes: &mut Vec<FlowNode>) {
        fn collect<'u>(
            bs: &[&'u Branch],
            local: &mut HashSet<&'u str>,
            assigns: &mut Vec<&'u Write>,
            calls: &mut Vec<&'u Call>,
        ) {
            for b in bs {
                for p in &b.params {
                    local.insert(&p.key);
                }
                for c in &b.stmts {
                    for w in &c.writes {
                        if w.kind == WriteKind::Assign {
                            assigns.push(w);
                        } else {
                            local.insert(&w.key);
                        }
                    }
                    calls.extend(c.calls.iter());
                    collect(
                        &c.branches.iter().collect::<Vec<_>>(),
                        local,
                        assigns,
                        calls,
                    );
                }
            }
        }
        for s in stmts {
            if s.kind == StmtKind::Hidden {
                continue;
            }
            let closures: Vec<&Branch> = s
                .branches
                .iter()
                .filter(|b| b.role == Role::Closure)
                .collect();
            // bindings of nested functions are theirs, not the statement's
            let mut local: HashSet<&str> = HashSet::new();
            let mut assigns: Vec<&Write> = Vec::new();
            let mut closure_calls: Vec<&Call> = Vec::new();
            collect(&closures, &mut local, &mut assigns, &mut closure_calls);
            let kind = if s.kind == StmtKind::Jump {
                "action"
            } else {
                s.kind.as_str()
            };
            let writes: Vec<&Write> = match kind {
                "action" => s
                    .writes
                    .iter()
                    .chain(
                        assigns
                            .into_iter()
                            .filter(|w| !local.contains(w.key.as_str())),
                    )
                    .collect(),
                "loop" => s
                    .writes
                    .iter()
                    .filter(|w| w.kind == WriteKind::Loop)
                    .collect(),
                _ => vec![],
            };
            let writes = if kind == "loop" {
                let mut v: Vec<String> = Vec::new();
                for w in writes {
                    if !v.contains(&w.name) {
                        v.push(w.name.clone());
                    }
                }
                v
            } else {
                unique_sorted(writes.iter().map(|w| w.name.clone()))
            };
            nodes.push(FlowNode {
                kind,
                start_line: self.line(s.start),
                end_line: self.line(s.header_end),
                depth,
                label: flat(&self.slice(s.start, s.header_end), MAX_LABEL),
                reads: unique_sorted(
                    s.reads
                        .iter()
                        .filter(|r| !matches!(&r.key, Key::Local(k) if local.contains(k.as_str())))
                        .map(|r| r.access.clone()),
                ),
                writes,
                calls: unique_sorted(
                    s.calls
                        .iter()
                        .chain(closure_calls)
                        .map(|c| c.callee.clone()),
                ),
            });
            for b in &s.branches {
                if b.role != Role::Closure {
                    self.walk(&b.stmts, depth + 1, nodes);
                }
            }
        }
    }
}

/// Sorts call values by access, then binding as String(binding) (the reference's comparator never returns 0).
pub fn sort_values(values: &mut [CallValue]) {
    values.sort_by(|a, b| {
        js::cmp_utf16(&a.access, &b.access).then_with(|| {
            let (x, y) = (
                a.binding.as_deref().unwrap_or("null"),
                b.binding.as_deref().unwrap_or("null"),
            );
            if js::cmp_utf16(x, y) == std::cmp::Ordering::Less {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        })
    });
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}
fn n(x: usize) -> Value {
    Value::Number(x as f64)
}
fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().map(|s| Value::str(s.clone())).collect())
}

impl SliceLine {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("startLine", n(self.start_line)),
            ("endLine", n(self.end_line)),
            ("reason", Value::str(self.reason.as_str())),
            ("text", Value::str(self.text.clone())),
        ])
    }
}

impl IntraSlice {
    pub fn to_js(&self) -> Value {
        obj(vec![
            (
                "sink",
                obj(vec![
                    ("startLine", n(self.sink.start_line)),
                    ("endLine", n(self.sink.end_line)),
                    ("text", Value::str(self.sink.text.clone())),
                ]),
            ),
            (
                "lines",
                Value::Array(self.lines.iter().map(SliceLine::to_js).collect()),
            ),
            ("inputs", strs(&self.inputs)),
        ])
    }
}

impl Condition {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("kind", Value::str(self.kind.as_str())),
            ("startLine", n(self.start_line)),
            ("endLine", n(self.end_line)),
            ("text", Value::str(self.text.clone())),
            (
                "deps",
                Value::Array(self.deps.iter().map(SliceLine::to_js).collect()),
            ),
        ])
    }
}

impl CallValues {
    pub fn to_js(&self) -> Value {
        obj(vec![
            (
                "values",
                Value::Array(
                    self.values
                        .iter()
                        .map(|v| {
                            obj(vec![
                                (
                                    "binding",
                                    v.binding.clone().map_or(Value::Null, Value::String),
                                ),
                                ("access", Value::str(v.access.clone())),
                                ("fromInput", Value::Bool(v.from_input)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "definitions",
                Value::Array(
                    self.definitions
                        .iter()
                        .map(|d| {
                            obj(vec![
                                ("startLine", n(d.start_line)),
                                ("text", Value::str(d.text.clone())),
                                ("fromInput", Value::Bool(d.from_input)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

impl FlowNode {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("kind", Value::str(self.kind)),
            ("startLine", n(self.start_line)),
            ("endLine", n(self.end_line)),
            ("depth", n(self.depth)),
            ("label", Value::str(self.label.clone())),
            ("reads", strs(&self.reads)),
            ("writes", strs(&self.writes)),
            ("calls", strs(&self.calls)),
        ])
    }
}

/// The unit as the JS object the reference built (field order of its object literals), for differential tests.
pub mod json {
    use super::*;

    pub fn ref_js(r: &Ref) -> Value {
        let mut o = Object::new();
        match &r.key {
            Key::Unknown => {}
            Key::Outside => o.insert("key".into(), Value::Null),
            Key::Local(k) => o.insert("key".into(), Value::str(k.clone())),
        }
        o.insert("name".into(), Value::str(r.name.clone()));
        o.insert("access".into(), Value::str(r.access.clone()));
        if let Some(k) = &r.keyed {
            o.insert("keyed".into(), Value::str(k.clone()));
        }
        Value::Object(o)
    }

    fn refs(rs: &[Ref]) -> Value {
        Value::Array(rs.iter().map(ref_js).collect())
    }

    pub fn header_js(h: &Header) -> Value {
        obj(vec![
            ("start", n(h.start)),
            ("end", n(h.end)),
            ("reads", refs(&h.reads)),
        ])
    }

    fn headers(hs: &[Header]) -> Value {
        Value::Array(hs.iter().map(header_js).collect())
    }

    pub fn write_js(w: &Write) -> Value {
        let mut v = vec![
            ("key", Value::str(w.key.clone())),
            ("name", Value::str(w.name.clone())),
            ("kind", Value::str(w.kind.as_str())),
            ("start", n(w.start)),
            ("end", n(w.end)),
            ("at", n(w.at)),
            ("reads", refs(&w.reads)),
        ];
        if let Some(c) = &w.controls {
            v.push(("controls", headers(c)));
        }
        obj(v)
    }

    pub fn call_js(c: &Call) -> Value {
        obj(vec![
            ("start", n(c.start)),
            ("end", n(c.end)),
            ("col", n(c.col)),
            ("text", Value::str(c.text.clone())),
            ("callee", Value::str(c.callee.clone())),
            ("reads", refs(&c.reads)),
            ("controls", headers(&c.controls)),
        ])
    }

    pub fn branch_js(b: &Branch) -> Value {
        let role = match b.role {
            Role::Controlled => "controlled",
            Role::Free => "free",
            Role::Closure => "closure",
        };
        let mut v = vec![
            ("role", Value::str(role)),
            ("stmts", Value::Array(b.stmts.iter().map(stmt_js).collect())),
            (
                "params",
                Value::Array(b.params.iter().map(write_js).collect()),
            ),
        ];
        if let Some(l) = &b.label {
            v.push(("label", header_js(l)));
        }
        if let Some(c) = &b.controls {
            v.push(("controls", headers(c)));
        }
        obj(v)
    }

    pub fn stmt_js(s: &Stmt) -> Value {
        let mut v = vec![
            ("kind", Value::str(s.kind.as_str())),
            ("start", n(s.start)),
            ("end", n(s.end)),
            ("headerEnd", n(s.header_end)),
        ];
        if let Some(c) = s.control_end {
            v.push(("controlEnd", n(c)));
        }
        if s.is_if {
            v.push(("isIf", Value::Bool(true)));
        }
        v.extend([
            ("reads", refs(&s.reads)),
            (
                "writes",
                Value::Array(s.writes.iter().map(write_js).collect()),
            ),
            ("calls", Value::Array(s.calls.iter().map(call_js).collect())),
            (
                "branches",
                Value::Array(s.branches.iter().map(branch_js).collect()),
            ),
        ]);
        obj(v)
    }

    /// Compares by keys, not key order: the reference's object literals spread fields in varying orders.
    pub fn unit_js(u: &Unit) -> Value {
        obj(vec![
            ("text", Value::str(u.text.clone())),
            (
                "entry",
                u.entry.map_or(Value::Null, |e| {
                    obj(vec![("start", n(e.start)), ("end", n(e.end))])
                }),
            ),
            (
                "params",
                Value::Array(u.params.iter().map(write_js).collect()),
            ),
            ("body", Value::Array(u.body.iter().map(stmt_js).collect())),
        ])
    }

    fn get<'v>(v: &'v Value, k: &str) -> Option<&'v Value> {
        v.as_object().and_then(|o| o.get(k))
    }
    fn num(v: &Value, k: &str) -> usize {
        get(v, k)
            .and_then(Value::as_f64)
            .unwrap_or_else(|| panic!("{k} in {}", v.to_json())) as usize
    }
    fn st(v: &Value, k: &str) -> String {
        get(v, k).and_then(Value::as_str).unwrap().to_string()
    }
    fn arr<'v>(v: &'v Value, k: &str) -> &'v [Value] {
        get(v, k).and_then(Value::as_array).unwrap_or(&[])
    }

    pub fn ref_of(v: &Value) -> Ref {
        let key = match get(v, "key") {
            None => Key::Unknown,
            Some(Value::Null) => Key::Outside,
            Some(k) => Key::Local(k.as_str().unwrap().to_string()),
        };
        Ref {
            key,
            name: st(v, "name"),
            access: st(v, "access"),
            keyed: get(v, "keyed").map(|k| k.as_str().unwrap().to_string()),
        }
    }
    fn refs_of(v: &Value, k: &str) -> Vec<Ref> {
        arr(v, k).iter().map(ref_of).collect()
    }
    pub fn header_of(v: &Value) -> Header {
        Header {
            start: num(v, "start"),
            end: num(v, "end"),
            reads: refs_of(v, "reads"),
        }
    }
    fn headers_of(v: &Value, k: &str) -> Option<Vec<Header>> {
        get(v, k).map(|_| arr(v, k).iter().map(header_of).collect())
    }
    pub fn write_of(v: &Value) -> Write {
        let kind = match st(v, "kind").as_str() {
            "param" => WriteKind::Param,
            "decl" => WriteKind::Decl,
            "assign" => WriteKind::Assign,
            _ => WriteKind::Loop,
        };
        Write {
            start: num(v, "start"),
            end: num(v, "end"),
            key: st(v, "key"),
            name: st(v, "name"),
            kind,
            at: num(v, "at"),
            reads: refs_of(v, "reads"),
            controls: headers_of(v, "controls"),
        }
    }
    pub fn call_of(v: &Value) -> Call {
        Call {
            start: num(v, "start"),
            end: num(v, "end"),
            col: num(v, "col"),
            text: st(v, "text"),
            callee: st(v, "callee"),
            reads: refs_of(v, "reads"),
            controls: headers_of(v, "controls").unwrap_or_default(),
            binds: None,
        }
    }
    pub fn branch_of(v: &Value) -> Branch {
        let role = match st(v, "role").as_str() {
            "controlled" => Role::Controlled,
            "free" => Role::Free,
            _ => Role::Closure,
        };
        Branch {
            role,
            stmts: arr(v, "stmts").iter().map(stmt_of).collect(),
            label: get(v, "label").map(header_of),
            params: arr(v, "params").iter().map(write_of).collect(),
            controls: headers_of(v, "controls"),
        }
    }
    pub fn stmt_of(v: &Value) -> Stmt {
        let kind = match st(v, "kind").as_str() {
            "action" => StmtKind::Action,
            "decision" => StmtKind::Decision,
            "loop" => StmtKind::Loop,
            "try" => StmtKind::Try,
            "return" => StmtKind::Return,
            "throw" => StmtKind::Throw,
            "jump" => StmtKind::Jump,
            _ => StmtKind::Hidden,
        };
        Stmt {
            kind,
            start: num(v, "start"),
            end: num(v, "end"),
            is_if: get(v, "isIf").is_some(),
            header_end: num(v, "headerEnd"),
            control_end: get(v, "controlEnd").map(|_| num(v, "controlEnd")),
            reads: refs_of(v, "reads"),
            writes: arr(v, "writes").iter().map(write_of).collect(),
            calls: arr(v, "calls").iter().map(call_of).collect(),
            branches: arr(v, "branches").iter().map(branch_of).collect(),
        }
    }
    pub fn unit_of(v: &Value) -> Unit {
        Unit {
            text: st(v, "text"),
            entry: get(v, "entry")
                .filter(|e| **e != Value::Null)
                .map(|e| Span {
                    start: num(e, "start"),
                    end: num(e, "end"),
                }),
            params: arr(v, "params").iter().map(write_of).collect(),
            body: arr(v, "body").iter().map(stmt_of).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Units and query results the reference's own test suite produced ($S/yp/capture-stmt.ts preloaded into
    /// bun test): every captured query re-run on the same unit gives the same result.
    #[test]
    fn statements_match_reference() {
        let text = include_str!("../../tests/fixtures/stmt-queries.jsonl");
        let mut units: HashMap<String, Unit> = HashMap::new();
        let mut checked = 0;
        let mut failures = Vec::new();
        for line in text.lines() {
            let v = js::parse_json(line).unwrap();
            let o = v.as_object().unwrap();
            let id = o.get("unit").unwrap().as_str().unwrap().to_string();
            if let Some(def) = o.get("def") {
                let unit = json::unit_of(def);
                assert_eq!(
                    json::unit_js(&unit).to_json().len(),
                    def.to_json().len(),
                    "unit {id} round trip"
                );
                units.insert(id, unit);
                continue;
            }
            let unit = &units[&id];
            let st = Statements::new(unit);
            let op = o.get("op").unwrap().as_str().unwrap();
            let want = o.get("result").unwrap();
            let call = || {
                let c = o.get("call").unwrap().as_array().unwrap();
                let (s, e) = (
                    c[0].as_f64().unwrap() as usize,
                    c[1].as_f64().unwrap() as usize,
                );
                st.calls
                    .iter()
                    .map(|x| x.0)
                    .find(|x| x.start == s && x.end == e)
                    .expect("captured call")
            };
            let got = match op {
                "intraSlice" => st.intra_slice(call()).to_js(),
                "conditionsOf" => Value::Array(
                    st.conditions_of(call())
                        .iter()
                        .map(Condition::to_js)
                        .collect(),
                ),
                "callValues" => st.call_values(call()).to_js(),
                "flowMap" => Value::Array(st.flow_map().iter().map(FlowNode::to_js).collect()),
                _ => {
                    let line = o.get("line").unwrap().as_f64().unwrap() as usize;
                    let col = o.get("col").unwrap().as_f64().map(|c| c as usize);
                    Value::Array(
                        st.calls_at(line, col)
                            .iter()
                            .map(|c| Value::Array(vec![n(c.start), n(c.end), n(c.col)]))
                            .collect(),
                    )
                }
            };
            checked += 1;
            if got.to_json() != want.to_json() {
                failures.push(format!(
                    "{id} {op}\n  want {}\n  got  {}",
                    want.to_json(),
                    got.to_json()
                ));
            }
        }
        assert_eq!(
            checked,
            text.lines().filter(|l| !l.contains("\"def\":")).count(),
            "every captured query ran"
        );
        assert!(
            failures.is_empty(),
            "{} of {checked} differ:\n{}",
            failures.len(),
            failures
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
