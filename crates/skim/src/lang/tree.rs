//! tree-sitter trees with the web-tree-sitter view the reference had: text is parsed as UTF-16, so indexes and
//! columns are UTF-16 code units, and node text is the code-unit slice of the source.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use streaming_iterator::StreamingIterator;
use tree_sitter as ts;

pub struct Tree {
    tree: ts::Tree,
    units: Vec<u16>,
    parents: Parents,
}

/// Hasher of node ids and kind ids: they are pointers and small integers, so one multiply spreads them.
#[derive(Default, Clone, Copy)]
pub struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3);
        }
    }
    fn write_usize(&mut self, n: usize) {
        self.0 = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// A map keyed by node ids.
pub type IdMap<V> = HashMap<usize, V, std::hash::BuildHasherDefault<IdHasher>>;
/// A set of node ids.
pub type IdSet = std::collections::HashSet<usize, std::hash::BuildHasherDefault<IdHasher>>;

/// What the nodes of one tree share: ts_node_parent descends from the root on every call, so after a few calls a tree
/// builds a parent map once instead; kind names are read from the grammar once per kind (ts_node_type re-validates the
/// name as UTF-8 on every call).
#[derive(Default)]
struct Parents {
    calls: std::cell::Cell<u32>,
    map: std::cell::OnceCell<IdMap<ts::Node<'static>>>,
    kinds: std::cell::RefCell<Vec<Option<&'static str>>>,
}

const PARENT_MAP_AFTER: u32 = 8;

impl Parents {
    fn of<'t>(&self, n: ts::Node<'t>) -> Option<ts::Node<'t>> {
        if let Some(map) = self.map.get() {
            return map.get(&n.id()).copied().map(Self::narrow);
        }
        let calls = self.calls.get() + 1;
        self.calls.set(calls);
        if calls <= PARENT_MAP_AFTER {
            return n.parent();
        }
        let map = self.map.get_or_init(|| Self::build(n));
        map.get(&n.id()).copied().map(Self::narrow)
    }

    fn narrow<'t>(n: ts::Node<'static>) -> ts::Node<'t> {
        n
    }

    /// Every node's visible parent, in one cursor walk from the root of the tree.
    fn build(from: ts::Node<'_>) -> IdMap<ts::Node<'static>> {
        let mut root = from;
        while let Some(p) = root.parent() {
            root = p;
        }
        let mut map = IdMap::default();
        let mut cursor = root.walk();
        let mut ancestors: Vec<ts::Node<'_>> = Vec::new();
        loop {
            let node = cursor.node();
            if let Some(p) = ancestors.last() {
                // SAFETY: the nodes point into the tree's C allocation, which the Tree that owns this map keeps alive
                // and which does not move when the Tree does; the map is only read back narrowed to the Tree's borrow.
                map.insert(node.id(), unsafe {
                    std::mem::transmute::<ts::Node<'_>, ts::Node<'static>>(*p)
                });
            }
            if cursor.goto_first_child() {
                ancestors.push(node);
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return map;
                }
                ancestors.pop();
            }
        }
    }
}

/// A position: 0-based row and UTF-16 column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Point {
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Copy)]
pub struct Node<'t> {
    n: ts::Node<'t>,
    units: &'t [u16],
    parents: &'t Parents,
}

impl PartialEq for Node<'_> {
    /// Node.equals: the same node of the same tree.
    fn eq(&self, other: &Self) -> bool {
        self.n == other.n
    }
}

impl std::fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}..{}", self.kind(), self.start(), self.end())
    }
}

fn point(p: ts::Point) -> Point {
    Point {
        row: p.row,
        column: p.column / 2,
    }
}

thread_local! {
    static PARSERS: std::cell::RefCell<HashMap<&'static str, ts::Parser>> = std::cell::RefCell::new(HashMap::new());
}

/// The grammar file of a syntax language (C uses the C++ grammar).
fn grammar_key(lang: &str) -> &'static str {
    match lang {
        "c" | "cpp" => "cpp",
        other => skim_grammars::NAMES
            .iter()
            .copied()
            .find(|n| *n == other)
            .unwrap_or_else(|| panic!("grammar for {other} was not loaded")),
    }
}

fn language(lang: &str) -> ts::Language {
    skim_grammars::language(grammar_key(lang)).unwrap()
}

/// Parses text with a language's grammar (one parser per grammar and thread).
pub fn parse(lang: &str, text: &str) -> Result<Tree, String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let key = grammar_key(lang);
    let tree = PARSERS.with(|ps| {
        let mut ps = ps.borrow_mut();
        let p = ps.entry(key).or_insert_with(|| {
            let mut p = ts::Parser::new();
            p.set_language(&language(lang)).unwrap();
            p
        });
        p.parse_utf16_le(&units, None)
    });
    let tree = tree.ok_or_else(|| format!("tree-sitter could not parse a {lang} file"))?;
    Ok(Tree {
        tree,
        units,
        parents: Parents::default(),
    })
}

impl Tree {
    pub fn root(&self) -> Node<'_> {
        Node {
            n: self.tree.root_node(),
            units: &self.units,
            parents: &self.parents,
        }
    }
}

impl<'t> Node<'t> {
    fn wrap(&self, n: ts::Node<'t>) -> Node<'t> {
        Node {
            n,
            units: self.units,
            parents: self.parents,
        }
    }

    pub fn kind(&self) -> &'static str {
        let id = self.n.kind_id() as usize;
        let mut kinds = self.parents.kinds.borrow_mut();
        if id >= kinds.len() {
            kinds.resize(id + 1, None);
        }
        kinds[id].get_or_insert_with(|| self.n.kind())
    }
    /// The grammar's numeric id of the node's kind.
    pub fn kind_id(&self) -> u16 {
        self.n.kind_id()
    }
    /// Node.id: equal for the same node of the same tree.
    pub fn id(&self) -> usize {
        self.n.id()
    }
    /// The source text between two UTF-16 indexes.
    pub fn source_slice(&self, start: usize, end: usize) -> String {
        let end = end.min(self.units.len());
        String::from_utf16_lossy(&self.units[start.min(end)..end])
    }
    /// The whole source as UTF-16 code units.
    pub fn source_units(&self) -> &'t [u16] {
        self.units
    }
    pub fn is_named(&self) -> bool {
        self.n.is_named()
    }
    /// Start index in UTF-16 code units.
    pub fn start(&self) -> usize {
        self.n.start_byte() / 2
    }
    pub fn end(&self) -> usize {
        self.n.end_byte() / 2
    }
    pub fn start_pos(&self) -> Point {
        point(self.n.start_position())
    }
    pub fn end_pos(&self) -> Point {
        point(self.n.end_position())
    }
    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.units[self.start()..self.end()])
    }
    pub fn child_count(&self) -> usize {
        self.n.child_count()
    }
    pub fn child(&self, i: usize) -> Option<Node<'t>> {
        self.n.child(i).map(|n| self.wrap(n))
    }
    /// Node.fieldNameForChild: the field of the i-th child (anonymous children included).
    pub fn field_name_for_child(&self, i: usize) -> Option<&'static str> {
        self.n.field_name_for_child(i as u32)
    }
    pub fn has_error(&self) -> bool {
        self.n.has_error()
    }
    /// A token the parser inserted because the text lacks it.
    pub fn is_missing(&self) -> bool {
        self.n.is_missing()
    }
    pub fn children(&self) -> Vec<Node<'t>> {
        let mut c = self.n.walk();
        self.n.children(&mut c).map(|n| self.wrap(n)).collect()
    }
    pub fn named_children(&self) -> Vec<Node<'t>> {
        let mut c = self.n.walk();
        self.n
            .named_children(&mut c)
            .map(|n| self.wrap(n))
            .collect()
    }
    /// The named child (not a comment) whose span holds the point: children do not overlap, so the cursor seeks the
    /// first one that ends after the point and that one is the only candidate (a zero-width token at the point ends at
    /// it and is passed over).
    pub fn named_child_containing(&self, p: Point) -> Option<Node<'t>> {
        let mut c = self.n.walk();
        c.goto_first_child_for_point(ts::Point {
            row: p.row,
            column: p.column * 2,
        })?;
        let n = self.wrap(c.node());
        let s = n.start_pos();
        (n.is_named() && (s.row, s.column) <= (p.row, p.column) && !n.kind().contains("comment"))
            .then_some(n)
    }
    pub fn field(&self, name: &str) -> Option<Node<'t>> {
        self.n.child_by_field_name(name).map(|n| self.wrap(n))
    }
    pub fn fields(&self, name: &str) -> Vec<Node<'t>> {
        let mut c = self.n.walk();
        self.n
            .children_by_field_name(name, &mut c)
            .map(|n| self.wrap(n))
            .collect()
    }
    pub fn parent(&self) -> Option<Node<'t>> {
        self.parents.of(self.n).map(|n| self.wrap(n))
    }
    pub fn next_sibling(&self) -> Option<Node<'t>> {
        self.n.next_sibling().map(|n| self.wrap(n))
    }
    pub fn next_named_sibling(&self) -> Option<Node<'t>> {
        self.n.next_named_sibling().map(|n| self.wrap(n))
    }
    pub fn prev_named_sibling(&self) -> Option<Node<'t>> {
        self.n.prev_named_sibling().map(|n| self.wrap(n))
    }
    /// The smallest named node spanning [start, end) (UTF-16 indexes).
    pub fn named_descendant_for_index(&self, start: usize, end: usize) -> Option<Node<'t>> {
        self.n
            .named_descendant_for_byte_range(start * 2, end * 2)
            .map(|n| self.wrap(n))
    }

    /// Node.descendantsOfType: this node and its descendants of the given types in document order; nodes ending at
    /// the start of the file are skipped with their subtree.
    pub fn descendants_of_type(&self, types: &[&str]) -> Vec<Node<'t>> {
        let mut out = Vec::new();
        let mut c = self.n.walk();
        let zero = ts::Point { row: 0, column: 0 };
        let mut visited = false;
        loop {
            let d = c.node();
            if !visited {
                if d.end_position() <= zero {
                    if c.goto_next_sibling() {
                        visited = false;
                    } else {
                        if !c.goto_parent() {
                            break;
                        }
                        visited = true;
                    }
                    continue;
                }
                if types.contains(&d.kind()) {
                    out.push(self.wrap(d));
                }
                if c.goto_first_child() || c.goto_next_sibling() {
                    visited = false;
                } else {
                    if !c.goto_parent() {
                        break;
                    }
                    visited = true;
                }
            } else if c.goto_next_sibling() {
                visited = false;
            } else if !c.goto_parent() {
                break;
            }
        }
        out
    }
}

/// A compiled query of a grammar.
pub struct Query {
    q: ts::Query,
    names: Vec<String>,
}

pub struct Capture<'t> {
    pub name: &'static str,
    pub node: Node<'t>,
}

static QUERIES: LazyLock<Mutex<HashMap<(String, String), &'static Query>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The query for a language and source, compiled once per process.
pub fn query(lang: &str, source: &str) -> &'static Query {
    let key = (grammar_key(lang).to_string(), source.to_string());
    let mut qs = QUERIES.lock().unwrap();
    qs.entry(key).or_insert_with(|| {
        let q = ts::Query::new(&language(lang), source)
            .unwrap_or_else(|e| panic!("query for {lang}: {e}"));
        let names = q.capture_names().iter().map(|s| s.to_string()).collect();
        Box::leak(Box::new(Query { q, names }))
    })
}

struct Utf8Text<'t>(&'t [u16]);

impl<'a> ts::TextProvider<std::vec::IntoIter<u8>> for Utf8Text<'a> {
    type I = std::iter::Once<std::vec::IntoIter<u8>>;
    fn text(&mut self, node: ts::Node) -> Self::I {
        let s = String::from_utf16_lossy(&self.0[node.start_byte() / 2..node.end_byte() / 2]);
        std::iter::once(s.into_bytes().into_iter())
    }
}

impl Query {
    pub fn capture_names(&self) -> &[String] {
        &self.names
    }

    fn name(&self, i: u32) -> &'static str {
        // SAFETY of 'static: queries are leaked for the process lifetime
        let s: &str = &self.names[i as usize];
        unsafe { std::mem::transmute::<&str, &'static str>(s) }
    }

    /// Query.matches: every match in order, each with its captures.
    pub fn matches<'t>(&self, root: Node<'t>) -> Vec<Vec<Capture<'t>>> {
        let mut cursor = ts::QueryCursor::new();
        let mut it = cursor.matches(&self.q, root.n, Utf8Text(root.units));
        let mut out = Vec::new();
        while let Some(m) = it.next() {
            out.push(
                m.captures
                    .iter()
                    .map(|c| Capture {
                        name: self.name(c.index),
                        node: root.wrap(c.node),
                    })
                    .collect(),
            );
        }
        out
    }

    /// Query.captures: every capture in document order.
    pub fn captures<'t>(&self, root: Node<'t>) -> Vec<Capture<'t>> {
        let mut cursor = ts::QueryCursor::new();
        let mut it = cursor.captures(&self.q, root.n, Utf8Text(root.units));
        let mut out = Vec::new();
        while let Some((m, i)) = it.next() {
            let c = m.captures[*i];
            out.push(Capture {
                name: self.name(c.index),
                node: root.wrap(c.node),
            });
        }
        out
    }
}
