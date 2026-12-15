//! The yaml 2.9.1 document model: Scalar, YAMLMap (YAMLSet), YAMLSeq (YAMLOMap, pairs), Alias, Pair, Document.

use super::errors::YamlError;

pub type Range = [usize; 3];

/// A scalar's JS value.
#[derive(Clone, Debug, PartialEq)]
pub enum SVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    /// A Node Buffer from `!!binary`.
    Bytes(Vec<u8>),
    /// A Date's time value from `!!timestamp` (NaN when invalid).
    Date(f64),
    /// Symbol(<<) of a merge key.
    Merge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarType {
    Plain,
    QuoteSingle,
    QuoteDouble,
    BlockLiteral,
    BlockFolded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Oct,
    Hex,
    Bin,
    Exp,
    Time,
}

#[derive(Clone, Debug)]
pub struct Scalar {
    pub value: SVal,
    pub ty: Option<ScalarType>,
    pub source: String,
    pub format: Option<Format>,
    pub min_fraction_digits: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapClass {
    Map,
    Set,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqClass {
    Seq,
    OMap,
}

#[derive(Clone, Debug)]
pub struct Pair {
    pub key: Option<Node>,
    pub value: Option<Node>,
}

/// A sequence item: a node, or a pair after `!!pairs`/`!!omap` resolution.
#[derive(Clone, Debug)]
pub enum Item {
    Node(Node),
    Pair(Pair),
}

#[derive(Clone, Debug)]
pub enum Kind {
    Scalar(Scalar),
    Map {
        items: Vec<Pair>,
        flow: bool,
        class: MapClass,
    },
    Seq {
        items: Vec<Item>,
        flow: bool,
        class: SeqClass,
    },
    Alias(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    /// Pre-order position in its document, for alias resolution.
    pub id: usize,
    pub kind: Kind,
    pub range: Range,
    pub anchor: Option<String>,
    pub tag: Option<String>,
    pub comment: Option<String>,
    pub comment_before: Option<String>,
    pub space_before: bool,
}

impl Node {
    pub fn new(kind: Kind, range: Range) -> Node {
        Node {
            id: 0,
            kind,
            range,
            anchor: None,
            tag: None,
            comment: None,
            comment_before: None,
            space_before: false,
        }
    }

    pub fn is_map(&self) -> bool {
        matches!(self.kind, Kind::Map { .. })
    }

    pub fn is_seq(&self) -> bool {
        matches!(self.kind, Kind::Seq { .. })
    }

    pub fn is_collection(&self) -> bool {
        self.is_map() || self.is_seq()
    }

    pub fn is_alias(&self) -> bool {
        matches!(self.kind, Kind::Alias(_))
    }

    pub fn scalar(&self) -> Option<&Scalar> {
        match &self.kind {
            Kind::Scalar(s) => Some(s),
            _ => None,
        }
    }

    /// The scalar's string value (`isScalar(n) && typeof n.value === "string"`).
    pub fn as_str(&self) -> Option<&str> {
        match &self.kind {
            Kind::Scalar(Scalar {
                value: SVal::Str(s),
                ..
            }) => Some(s),
            _ => None,
        }
    }

    /// hasAnchor: scalars and collections with a non-empty anchor.
    pub fn has_anchor(&self) -> bool {
        !self.is_alias() && self.anchor.as_deref().is_some_and(|a| !a.is_empty())
    }

    pub fn map_items(&self) -> Option<&[Pair]> {
        match &self.kind {
            Kind::Map { items, .. } => Some(items),
            _ => None,
        }
    }

    pub fn seq_items(&self) -> Option<&[Item]> {
        match &self.kind {
            Kind::Seq { items, .. } => Some(items),
            _ => None,
        }
    }

    /// YAMLMap.get(key, true): the value node of the first pair whose key is `key` or a scalar with that value.
    pub fn get(&self, key: &str) -> Option<&Node> {
        let Kind::Map { items, .. } = &self.kind else {
            return None;
        };
        items
            .iter()
            .find(|p| p.key.as_ref().and_then(Node::as_str) == Some(key))
            .and_then(|p| p.value.as_ref())
    }

    /// Visits this node and its descendants in yaml's visit order (pre-order; pair keys before values).
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        f(self);
        match &self.kind {
            Kind::Map { items, .. } => {
                for p in items {
                    p.walk(f);
                }
            }
            Kind::Seq { items, .. } => {
                for it in items {
                    match it {
                        Item::Node(n) => n.walk(f),
                        Item::Pair(p) => p.walk(f),
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn walk_mut(&mut self, f: &mut impl FnMut(&mut Node)) {
        f(self);
        match &mut self.kind {
            Kind::Map { items, .. } => {
                for p in items {
                    p.walk_mut(f);
                }
            }
            Kind::Seq { items, .. } => {
                for it in items {
                    match it {
                        Item::Node(n) => n.walk_mut(f),
                        Item::Pair(p) => p.walk_mut(f),
                    }
                }
            }
            _ => {}
        }
    }
}

impl Pair {
    fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        if let Some(k) = &self.key {
            k.walk(f);
        }
        if let Some(v) = &self.value {
            v.walk(f);
        }
    }

    fn walk_mut(&mut self, f: &mut impl FnMut(&mut Node)) {
        if let Some(k) = &mut self.key {
            k.walk_mut(f);
        }
        if let Some(v) = &mut self.value {
            v.walk_mut(f);
        }
    }
}

/// Which schema a document resolves plain scalars with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaName {
    Core,
    Yaml11,
}

#[derive(Clone, Debug)]
pub struct Document {
    pub contents: Option<Node>,
    pub range: Range,
    pub errors: Vec<YamlError>,
    pub warnings: Vec<YamlError>,
    pub schema: SchemaName,
    /// Known tags added to the schema while composing (`schema.tags.push`).
    pub pushed_tags: Vec<String>,
    pub tag_handles: Vec<(String, String)>,
    pub comment: Option<String>,
    pub comment_before: Option<String>,
    pub doc_start: bool,
    pub doc_end: bool,
    pub unique_keys: bool,
}

impl Document {
    /// Document.get(key, true) on the contents.
    pub fn get(&self, key: &str) -> Option<&Node> {
        self.contents.as_ref().and_then(|c| c.get(key))
    }

    /// Assigns pre-order ids for alias resolution.
    pub(crate) fn number_nodes(&mut self) {
        let mut next = 0;
        if let Some(c) = &mut self.contents {
            c.walk_mut(&mut |n| {
                n.id = next;
                next += 1;
            });
        }
    }

    /// Nodes in visit order.
    pub fn nodes(&self) -> Vec<&Node> {
        let mut out = Vec::new();
        if let Some(c) = &self.contents {
            c.walk(&mut |n| out.push(n));
        }
        out
    }
}
