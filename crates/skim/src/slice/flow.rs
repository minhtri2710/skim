//! The control-flow graph of one Unit and the two dataflow questions the statement analyses ask of it: which
//! definitions of a variable reach a read, and which decisions a statement depends on. It is the Unit's statement
//! tree seen as a graph, not a second representation: nodes point at the tree's statements and writes, the graph is
//! built once per Statements on first use, and a variable's reaching definitions are solved when it is first asked.
//!
//! One node per statement (its header: the writes and calls the statement itself makes), one per region entry
//! (parameters) and exit, and a few synthetic joins. A nested function is a region of its own that nothing flows
//! into: it runs when it is called, so what it writes to variables of other regions is not placed on any path
//! (see Cfg::defs). Exceptions are modelled conservatively: a statement inside a try body may throw before its own
//! writes happen, to every free branch (catch, else, finally) of the try, and a free branch may be followed by the
//! later ones, by the code after the try, or by the exit. A jump the IR cannot resolve (goto, redo, retry) may go
//! anywhere in its region.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use super::stmt::{Branch, Cases, Role, Stmt, StmtKind, Unit, Write, WriteKind};
use skim_core::js;

pub type NodeId = usize;

struct Node<'u> {
    stmt: Option<&'u Stmt>,
    next: Vec<NodeId>,
    /// Taken before the node's own writes happen.
    throws: Vec<NodeId>,
    region: usize,
}

enum Frame {
    Loop {
        brk: NodeId,
        cont: NodeId,
    },
    /// A switch: a break ends the case. The arms of other decisions (an if, a Rust match) have no frame, so a
    /// break in them leaves the enclosing loop.
    Switch {
        brk: NodeId,
        entries: Vec<Option<NodeId>>,
        at: usize,
    },
    Try {
        frees: Vec<NodeId>,
    },
}

enum Jump {
    Break(bool),
    Continue(bool),
    Fallthrough,
    Exit,
    Unknown,
}

/// What a jump statement does, from its text; the boolean is whether it names a label or a depth.
fn jump_of(text: &str) -> Jump {
    let t = text.trim_start();
    let end = t
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(t.len());
    let (word, rest) = t.split_at(end);
    let labeled = !rest.trim().trim_end_matches(';').trim().is_empty();
    match word {
        "break" => Jump::Break(labeled),
        "continue" | "next" => Jump::Continue(labeled),
        "fallthrough" => Jump::Fallthrough,
        "yield" if rest.trim_start().starts_with("break") => Jump::Exit,
        _ => Jump::Unknown,
    }
}

struct Builder<'u> {
    unit: &'u Unit,
    nodes: Vec<Node<'u>>,
    of_stmt: HashMap<*const Stmt, NodeId>,
    of_write: HashMap<*const Write, NodeId>,
    /// The exit node of each region.
    exits: Vec<NodeId>,
    /// The entry node of each region.
    entries: Vec<NodeId>,
    region: usize,
    frames: Vec<Frame>,
    unknown: Vec<NodeId>,
}

impl<'u> Builder<'u> {
    fn node(&mut self, stmt: Option<&'u Stmt>, writes: Vec<&'u Write>) -> NodeId {
        let id = self.nodes.len();
        for w in &writes {
            self.of_write.insert(*w as *const Write, id);
        }
        self.nodes.push(Node {
            stmt,
            next: Vec::new(),
            throws: Vec::new(),
            region: self.region,
        });
        id
    }

    fn join(&mut self, next: Vec<NodeId>) -> NodeId {
        let n = self.node(None, Vec::new());
        self.nodes[n].next = next;
        n
    }

    /// A region: parameters at its entry, the body, and an exit. Nothing flows into it from the enclosing region.
    fn region(&mut self, params: Vec<&'u Write>, body: &'u [Stmt]) -> NodeId {
        let outer = (self.region, std::mem::take(&mut self.frames));
        self.region = self.exits.len();
        self.exits.push(0);
        let exit = self.node(None, Vec::new());
        self.exits[self.region] = exit;
        let entry = self.node(None, params);
        self.entries.push(entry);
        let first = self.list(body, exit);
        self.nodes[entry].next.push(first);
        self.region = outer.0;
        self.frames = outer.1;
        entry
    }

    /// Statements in order, built from the last: the entry of the list, given where it continues.
    fn list(&mut self, stmts: &'u [Stmt], next: NodeId) -> NodeId {
        let mut cont = next;
        for s in stmts.iter().rev() {
            cont = self.stmt(s, cont);
        }
        cont
    }

    /// A branch: its parameters (a caught exception, a pattern binding) and statements.
    fn arm(&mut self, b: &'u Branch, next: NodeId) -> NodeId {
        let body = self.list(&b.stmts, next);
        if b.params.is_empty() {
            return body;
        }
        let p = self.node(None, b.params.iter().collect());
        self.nodes[p].next = vec![body];
        p
    }

    /// The free branches of the innermost try whose body is being built.
    fn handlers(&self) -> Vec<NodeId> {
        self.frames
            .iter()
            .rev()
            .find_map(|f| match f {
                Frame::Try { frees } => Some(frees.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn add_frees(&mut self, n: NodeId, from: usize) {
        let frees: Vec<NodeId> = self.frames[from..]
            .iter()
            .flat_map(|f| match f {
                Frame::Try { frees } => frees.clone(),
                _ => Vec::new(),
            })
            .collect();
        self.nodes[n].next.extend(frees);
    }

    /// Leaves the region: to its exit, through the free branches of every try around the node.
    fn leave(&mut self, n: NodeId) {
        self.nodes[n].next = vec![self.exits[self.region]];
        self.add_frees(n, 0);
    }

    fn stmt(&mut self, s: &'u Stmt, next: NodeId) -> NodeId {
        let n = self.node(Some(s), s.writes.iter().collect());
        self.of_stmt.insert(s as *const Stmt, n);
        if s.kind != StmtKind::Hidden {
            self.nodes[n].throws = self.handlers();
        }
        for b in s.branches.iter().filter(|b| b.role == Role::Closure) {
            self.region(b.params.iter().collect(), &b.stmts);
        }
        let bodies: Vec<&'u Branch> = s
            .branches
            .iter()
            .filter(|b| b.role != Role::Closure)
            .collect();
        match s.kind {
            StmtKind::Return | StmtKind::Throw => self.leave(n),
            StmtKind::Jump => self.jump(s, n, next),
            StmtKind::Decision => self.decision(s, n, next, &bodies),
            StmtKind::Loop => return self.looped(s, n, next, &bodies),
            StmtKind::Try => self.attempt(n, next, &bodies),
            StmtKind::Action | StmtKind::Hidden => self.sequence(n, next, &bodies),
        }
        n
    }

    fn jump(&mut self, s: &'u Stmt, n: NodeId, next: NodeId) {
        let text = js::slice_utf16(&self.unit.text, s.start, s.end);
        let mut to: Vec<NodeId> = Vec::new();
        // the frames a jump crosses: the free branches of their tries run on the way
        let mut crossed = self.frames.len();
        match jump_of(&text) {
            Jump::Break(false) => {
                let mut found = false;
                for (i, f) in self.frames.iter().enumerate().rev() {
                    match f {
                        Frame::Loop { brk, .. } => {
                            to.push(*brk);
                            crossed = i;
                            found = true;
                            break;
                        }
                        Frame::Switch { brk, .. } => {
                            to.push(*brk);
                            crossed = i;
                            found = true;
                            break;
                        }
                        Frame::Try { .. } => {}
                    }
                }
                if !found {
                    to.push(self.exits[self.region]);
                    crossed = 0;
                }
            }
            Jump::Continue(false) => match self
                .frames
                .iter()
                .enumerate()
                .rev()
                .find(|(_, f)| matches!(f, Frame::Loop { .. }))
            {
                Some((i, Frame::Loop { cont, .. })) => {
                    to.push(*cont);
                    crossed = i;
                }
                _ => {
                    to.push(self.exits[self.region]);
                    crossed = 0;
                }
            },
            Jump::Break(true) | Jump::Continue(true) => {
                let is_continue = matches!(jump_of(&text), Jump::Continue(_));
                for f in &self.frames {
                    match f {
                        Frame::Loop { brk, cont } => {
                            to.push(if is_continue { *cont } else { *brk })
                        }
                        Frame::Switch { brk, .. } if !is_continue => to.push(*brk),
                        _ => {}
                    }
                }
                to.push(self.exits[self.region]);
                crossed = 0;
            }
            Jump::Fallthrough => {
                let target = self.frames.iter().rev().find_map(|f| match f {
                    Frame::Switch { entries, at, .. } => {
                        Some(entries.get(at + 1).copied().flatten())
                    }
                    _ => None,
                });
                to.push(target.flatten().unwrap_or(next));
            }
            Jump::Exit => {
                to.push(self.exits[self.region]);
                crossed = 0;
            }
            Jump::Unknown => {
                to.push(next);
                to.push(self.exits[self.region]);
                self.unknown.push(n);
            }
        }
        self.nodes[n].next = to;
        self.add_frees(n, crossed.min(self.frames.len()));
    }

    fn decision(&mut self, s: &'u Stmt, n: NodeId, next: NodeId, bodies: &[&'u Branch]) {
        if bodies.is_empty() {
            self.nodes[n].next = vec![next];
            return;
        }
        // an if with an else, or a switch with a default, always takes one of its branches
        let exhaustive = bodies.len() >= 2 && (s.is_if || bodies.iter().any(|b| b.label.is_none()));
        let switch = s.cases != Cases::Arms;
        if switch {
            self.frames.push(Frame::Switch {
                brk: next,
                entries: vec![None; bodies.len()],
                at: 0,
            });
        }
        let mut entries: Vec<NodeId> = Vec::new();
        for i in (0..bodies.len()).rev() {
            let cont = match entries.last() {
                Some(&following) if s.cases == Cases::Fallthrough => {
                    self.join(vec![next, following])
                }
                _ => next,
            };
            if let Some(Frame::Switch { at, .. }) = self.frames.last_mut() {
                *at = i;
            }
            let entry = self.arm(bodies[i], cont);
            if let Some(Frame::Switch { entries: e, .. }) = self.frames.last_mut() {
                e[i] = Some(entry);
            }
            entries.push(entry);
        }
        if switch {
            self.frames.pop();
        }
        entries.reverse();
        if !exhaustive {
            entries.push(next);
        }
        self.nodes[n].next = entries;
    }

    fn looped(&mut self, s: &'u Stmt, n: NodeId, next: NodeId, bodies: &[&'u Branch]) -> NodeId {
        // a loop's else branch runs when the condition ends it, not when a break does
        let mut exit = next;
        for b in bodies.iter().skip(1).rev() {
            exit = self.arm(b, exit);
        }
        let Some(body) = bodies.first() else {
            self.nodes[n].next = vec![exit];
            return n;
        };
        self.frames.push(Frame::Loop { brk: next, cont: n });
        let entry = self.arm(body, n);
        self.frames.pop();
        self.nodes[n].next = vec![entry, exit];
        if s.post_test { entry } else { n }
    }

    fn attempt(&mut self, n: NodeId, next: NodeId, bodies: &[&'u Branch]) {
        let (body, rest) = match bodies.split_first() {
            Some((b, rest)) if b.role == Role::Controlled => (Some(*b), rest),
            _ => (None, bodies),
        };
        // the branches that are not the body cannot be told apart (catch, else, finally): each may follow the
        // body, throw, and be followed by the ones after it
        let outer = self.handlers();
        let exit = self.exits[self.region];
        let mut frees: Vec<NodeId> = Vec::new();
        for b in rest.iter().rev() {
            let mut to = vec![next, exit];
            to.extend(&outer);
            to.extend(&frees);
            let after = self.join(to);
            frees.insert(0, self.arm(b, after));
        }
        let entry = match body {
            Some(b) => {
                self.frames.push(Frame::Try {
                    frees: frees.clone(),
                });
                let mut to = vec![next];
                to.extend(&frees);
                let end = self.join(to);
                let entry = self.arm(b, end);
                self.frames.pop();
                entry
            }
            None => next,
        };
        self.nodes[n].next = vec![entry];
        self.nodes[n].throws = frees;
    }

    /// Statements with bodies that are neither conditions nor loops (with, synchronized, closures run in place).
    fn sequence(&mut self, n: NodeId, next: NodeId, bodies: &[&'u Branch]) {
        if bodies.iter().all(|b| b.role == Role::Free) {
            let mut cont = next;
            for b in bodies.iter().rev() {
                cont = self.arm(b, cont);
            }
            self.nodes[n].next = vec![cont];
            return;
        }
        let mut to = vec![next];
        for b in bodies {
            to.push(self.arm(b, next));
        }
        self.nodes[n].next = to;
    }
}

/// The definitions of one variable that reach each node, as bit sets over the variable's writes.
struct Reach<'u> {
    defs: Vec<&'u Write>,
    node: Vec<NodeId>,
    stride: usize,
    ins: Vec<u64>,
}

pub struct Cfg<'u> {
    nodes: Vec<Node<'u>>,
    /// Nodes some path from a region's entry reaches: code after a return or throw is not one.
    live: Vec<bool>,
    of_stmt: HashMap<*const Stmt, NodeId>,
    of_write: HashMap<*const Write, NodeId>,
    by_key: HashMap<&'u str, Vec<&'u Write>>,
    reach: RefCell<HashMap<String, Rc<Reach<'u>>>>,
    controllers: OnceCell<Vec<Vec<NodeId>>>,
}

impl<'u> Cfg<'u> {
    /// writes: every write of the unit in the order results should list them.
    pub fn build(unit: &'u Unit, writes: &[&'u Write]) -> Self {
        let mut b = Builder {
            unit,
            nodes: Vec::new(),
            of_stmt: HashMap::new(),
            of_write: HashMap::new(),
            exits: Vec::new(),
            entries: Vec::new(),
            region: 0,
            frames: Vec::new(),
            unknown: Vec::new(),
        };
        b.region(unit.params.iter().collect(), &unit.body);
        for n in std::mem::take(&mut b.unknown) {
            let region = b.nodes[n].region;
            let anywhere: Vec<NodeId> = (0..b.nodes.len())
                .filter(|&i| b.nodes[i].region == region && b.nodes[i].stmt.is_some())
                .collect();
            b.nodes[n].next.extend(anywhere);
        }
        for n in &mut b.nodes {
            n.next.sort_unstable();
            n.next.dedup();
            n.throws.sort_unstable();
            n.throws.dedup();
        }
        let mut by_key: HashMap<&'u str, Vec<&'u Write>> = HashMap::new();
        for w in writes {
            if b.of_write.contains_key(&(*w as *const Write)) {
                by_key.entry(w.key.as_str()).or_default().push(w);
            }
        }
        let mut live = vec![false; b.nodes.len()];
        let mut work: Vec<NodeId> = b.entries.clone();
        for &e in &work {
            live[e] = true;
        }
        while let Some(n) = work.pop() {
            for &s in b.nodes[n].next.iter().chain(&b.nodes[n].throws) {
                if !live[s] {
                    live[s] = true;
                    work.push(s);
                }
            }
        }
        Cfg {
            nodes: b.nodes,
            live,
            of_stmt: b.of_stmt,
            of_write: b.of_write,
            by_key,
            reach: RefCell::new(HashMap::new()),
            controllers: OnceCell::new(),
        }
    }

    pub fn node_of(&self, s: &Stmt) -> NodeId {
        self.of_stmt[&(s as *const Stmt)]
    }

    pub fn write_node(&self, w: &Write) -> NodeId {
        self.of_write[&(w as *const Write)]
    }

    fn solve(&self, key: &str) -> Reach<'u> {
        let defs: Vec<&'u Write> = self.by_key.get(key).cloned().unwrap_or_default();
        let stride = defs.len().div_ceil(64).max(1);
        let node: Vec<NodeId> = defs.iter().map(|w| self.write_node(w)).collect();

        let mut gens: HashMap<NodeId, Vec<usize>> = HashMap::new();
        for (i, &n) in node.iter().enumerate() {
            gens.entry(n).or_default().push(i);
        }
        let mut ins = vec![0u64; self.nodes.len() * stride];
        let out_of = |ins: &[u64], n: NodeId| -> Vec<u64> {
            let mut out: Vec<u64> = ins[n * stride..(n + 1) * stride].to_vec();
            if let Some(g) = gens.get(&n) {
                // a write of the whole variable replaces every earlier definition, a write into it adds one
                if g.iter().any(|&i| !defs[i].weak) {
                    out.iter_mut().for_each(|w| *w = 0);
                }
                for &i in g {
                    out[i / 64] |= 1 << (i % 64);
                }
            }
            out
        };
        let mut work: VecDeque<NodeId> = gens.keys().copied().filter(|&n| self.live[n]).collect();
        let mut queued: HashSet<NodeId> = work.iter().copied().collect();
        while let Some(n) = work.pop_front() {
            queued.remove(&n);
            let out = out_of(&ins, n);
            let before: Vec<u64> = ins[n * stride..(n + 1) * stride].to_vec();
            let mut push = |s: NodeId, bits: &[u64], ins: &mut Vec<u64>| {
                let mut changed = false;
                for (k, &b) in bits.iter().enumerate() {
                    let slot = &mut ins[s * stride + k];
                    if *slot | b != *slot {
                        *slot |= b;
                        changed = true;
                    }
                }
                if changed && queued.insert(s) {
                    work.push_back(s);
                }
            };
            for &s in &self.nodes[n].next {
                push(s, &out, &mut ins);
            }
            if !self.nodes[n].throws.is_empty() {
                let mixed: Vec<u64> = out.iter().zip(&before).map(|(a, b)| a | b).collect();
                for &s in &self.nodes[n].throws {
                    push(s, &mixed, &mut ins);
                }
            }
        }
        Reach {
            defs,
            node,
            stride,
            ins,
        }
    }

    /// The writes of a variable whose value a read at a point of a node may see. Within the read's region: those
    /// that reach the node along some path, those the node itself makes before the point (at it too, with
    /// own_writes: the out-parameters of the call read) and declarations of functions and classes (hoisted).
    /// From other regions: the declarations and parameters of nested functions (the reads of a closure count as its
    /// call's), and their assignments from before the point: a nested function written after the read has not run.
    pub fn defs(&self, key: &str, node: NodeId, point: usize, own_writes: bool) -> Vec<&'u Write> {
        let reach = {
            let mut cache = self.reach.borrow_mut();
            match cache.get(key) {
                Some(r) => r.clone(),
                None => {
                    let r = Rc::new(self.solve(key));
                    cache.insert(key.to_string(), r.clone());
                    r
                }
            }
        };
        let region = self.nodes[node].region;
        let ins = &reach.ins[node * reach.stride..(node + 1) * reach.stride];
        reach
            .defs
            .iter()
            .enumerate()
            .filter(|&(i, w)| {
                let at = reach.node[i];
                (self.nodes[at].region != region && (w.kind != WriteKind::Assign || w.at < point))
                    || ins[i / 64] >> (i % 64) & 1 == 1
                    || (at == node && (w.at < point || (own_writes && w.at == point)))
                    || self.nodes[at]
                        .stmt
                        .is_some_and(|s| s.kind == StmtKind::Hidden)
            })
            .map(|(_, w)| *w)
            .collect()
    }

    /// Per node, the decisions and loops it is control dependent on (Ferrante, Ottenstein and Warren): those with a
    /// path that reaches it and a path that skips it. Calls that throw are left out: they would make everything
    /// in a try body depend on everything else in it.
    fn controllers(&self) -> &Vec<Vec<NodeId>> {
        self.controllers.get_or_init(|| {
            let n = self.nodes.len();
            let root = n;
            let mut next: Vec<Vec<NodeId>> = self.nodes.iter().map(|x| x.next.clone()).collect();
            next.push(Vec::new());
            for e in 0..n {
                if self.nodes[e].stmt.is_none() && self.nodes[e].next.is_empty() {
                    next[e].push(root);
                }
            }
            // nodes that cannot reach an exit (an endless loop) get an edge to the root, as if they could leave
            let mut back: Vec<Vec<NodeId>> = vec![Vec::new(); n + 1];
            for (i, outs) in next.iter().enumerate() {
                for &o in outs {
                    back[o].push(i);
                }
            }
            let mut seen = vec![false; n + 1];
            let mut stack = vec![root];
            seen[root] = true;
            while let Some(x) = stack.pop() {
                for &p in &back[x] {
                    if !seen[p] {
                        seen[p] = true;
                        stack.push(p);
                    }
                }
            }
            for i in 0..n {
                if !seen[i] {
                    next[i].push(root);
                    back[root].push(i);
                }
            }
            // post-dominators: dominators of the reverse graph, from the root (Cooper, Harvey and Kennedy)
            let mut order: Vec<NodeId> = Vec::new();
            let mut visited = vec![false; n + 1];
            let mut stack: Vec<(NodeId, usize)> = vec![(root, 0)];
            visited[root] = true;
            while let Some(&mut (x, ref mut k)) = stack.last_mut() {
                if *k < back[x].len() {
                    let p = back[x][*k];
                    *k += 1;
                    if !visited[p] {
                        visited[p] = true;
                        stack.push((p, 0));
                    }
                } else {
                    order.push(x);
                    stack.pop();
                }
            }
            let mut rank = vec![usize::MAX; n + 1];
            for (i, &x) in order.iter().enumerate() {
                rank[x] = i;
            }
            let mut idom = vec![usize::MAX; n + 1];
            idom[root] = root;
            let mut changed = true;
            while changed {
                changed = false;
                for &x in order.iter().rev() {
                    if x == root {
                        continue;
                    }
                    let mut new = usize::MAX;
                    for &s in &next[x] {
                        if idom[s] == usize::MAX {
                            continue;
                        }
                        new = if new == usize::MAX {
                            s
                        } else {
                            let (mut a, mut b) = (s, new);
                            while a != b {
                                while rank[a] < rank[b] {
                                    a = idom[a];
                                }
                                while rank[b] < rank[a] {
                                    b = idom[b];
                                }
                            }
                            a
                        };
                    }
                    if new != idom[x] {
                        idom[x] = new;
                        changed = true;
                    }
                }
            }
            let mut out: Vec<Vec<NodeId>> = vec![Vec::new(); n];
            for a in 0..n {
                let decides = self.nodes[a]
                    .stmt
                    .is_some_and(|s| matches!(s.kind, StmtKind::Decision | StmtKind::Loop));
                if !decides || idom[a] == usize::MAX {
                    continue;
                }
                for &b in &next[a] {
                    let mut runner = b;
                    while runner != idom[a] && runner != root && idom[runner] != usize::MAX {
                        if !out[runner].contains(&a) {
                            out[runner].push(a);
                        }
                        runner = idom[runner];
                    }
                }
            }
            out
        })
    }

    /// The decisions and loops a statement depends on, directly or through the conditions of those, other than
    /// itself, by start.
    pub fn controllers_of(&self, s: &Stmt) -> Vec<&'u Stmt> {
        let me = self.node_of(s);
        let direct = self.controllers();
        let mut seen: HashSet<NodeId> = HashSet::new();
        let mut work = vec![me];
        while let Some(x) = work.pop() {
            for &c in &direct[x] {
                if c != me && seen.insert(c) {
                    work.push(c);
                }
            }
        }
        let mut v: Vec<&'u Stmt> = seen
            .into_iter()
            .filter_map(|c| self.nodes[c].stmt)
            .collect();
        v.sort_by_key(|c| (c.start, c.end));
        v
    }
}
