//! Which symbol of the base is which in the head: the symbols of the changed files, matched once for every report on a
//! change. The rules are in docs/specs/e-change-radar.md, "Which symbol is which".

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::git::FileDiff;
use super::heads::Heads;
use crate::error::Result;
use crate::lang::language_of;
use crate::store::Store;
use skim_core::model::{MODULE_NAME, SymbolFact};

pub fn file_of(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(id.len())]
}

/// Whether two symbols have one text and signature.
pub fn equal(a: &SymbolFact, b: &SymbolFact) -> bool {
    !a.body_hash.is_empty() && a.body_hash == b.body_hash && a.same_signature(b)
}

/// What a symbol of one revision is in the other.
#[derive(Clone, Debug, PartialEq)]
pub enum Twin {
    Is(String),
    /// It is not there.
    Absent,
    /// Others share its name, and which of them it is cannot be told.
    Unknown,
}

/// The symbols of the changed files in base and head, matched once. An id is no identity: the second symbol of a name in
/// a file holds its line in it, the first is whichever stands above, and a callback is named for its line.
#[derive(Default)]
pub struct Pairs {
    /// By head id and by base id.
    pub base_of: HashMap<String, Twin>,
    pub head_of: HashMap<String, Twin>,
    /// The names of base and head symbols with what they are nested in, without lines.
    pub base_paths: HashMap<String, String>,
    pub head_paths: HashMap<String, String>,
    pub heads: Heads,
    /// Head symbols of one name that stand in another order than before: each is what it was, what holds them is not.
    reordered: Vec<String>,
    /// Matched symbols (base, head) that are held by another symbol than before, or by none: what they left and what they
    /// came to is not what it was. Their order needs no look of its own.
    rehoused: Vec<(String, String)>,
}

/// The kinds and details a callback is registered with ("GET /orders").
pub type Registered = BTreeSet<(String, String)>;

fn is_callback(s: &SymbolFact) -> bool {
    s.name.starts_with("callback@")
}

/// The symbols of one revision by what holds them.
#[derive(Default)]
struct Nest<'s> {
    /// By a symbol id, else by the file: what stands directly in it, in source order, with its name there.
    held: HashMap<&'s str, Vec<(String, &'s SymbolFact)>>,
    /// The symbol around each, when one holds it.
    holder: HashMap<&'s str, &'s str>,
    /// The name of each with what its id nests it in, without lines.
    paths: HashMap<String, String>,
}

impl<'s> Nest<'s> {
    /// A symbol is held by the innermost one that its id names and that stands around it. A method written outside its
    /// type (Go, Rust, C++) names the type too, but the type may stand anywhere: the file holds it as "Mem.Get".
    fn new(all: &'s [SymbolFact]) -> Nest<'s> {
        let by_id: HashMap<&str, &SymbolFact> = all.iter().map(|s| (s.id.as_str(), s)).collect();
        let mut sorted: Vec<&SymbolFact> = all.iter().filter(|s| s.name != MODULE_NAME).collect();
        sorted.sort_by_key(|s| (s.range.start_line, s.range.start_col, s.id.len(), &s.id));
        let mut out = Nest::default();
        for s in sorted {
            let from = file_of(&s.id).len() + 1;
            let mut path = String::new();
            let mut done = from;
            // the holder, and how much of the path is its
            let mut holder: Option<(&str, usize)> = None;
            let ends = s.id[from..].match_indices('.').map(|(i, _)| from + i);
            for end in ends.chain([s.id.len()]) {
                let Some(part) = by_id.get(&s.id[..end]) else {
                    continue;
                };
                if !path.is_empty() {
                    path.push('.');
                }
                let own = &s.id[done..end];
                path.push_str(if is_callback(part) {
                    "callback@"
                } else {
                    own.strip_suffix(&format!("@{}", part.range.start_line))
                        .unwrap_or(own)
                });
                done = end + 1;
                if end < s.id.len() && span(part).0 <= span(s).0 && span(part).1 >= span(s).1 {
                    holder = Some((&part.id, path.len() + 1));
                }
            }
            let (at, skip) = holder.unwrap_or((file_of(&s.id), 0));
            if holder.is_some() {
                out.holder.insert(&s.id, at);
            }
            out.held
                .entry(at)
                .or_default()
                .push((path[skip..].to_string(), s));
            out.paths.insert(s.id.clone(), path);
        }
        out
    }

    /// The place of a symbol and every place around that, by path.
    fn places<'n>(&'n self, holder: Option<&'s str>) -> BTreeMap<&'n str, &'s str> {
        let mut out = BTreeMap::new();
        let mut at = holder;
        while let Some(h) = at {
            out.insert(self.paths[h].as_str(), h);
            at = self.holder.get(h).copied();
        }
        out
    }

    fn place(&self, s: &SymbolFact) -> Option<&'s str> {
        self.holder.get(s.id.as_str()).copied()
    }

    /// What one symbol holds, at any depth.
    fn within(&self, id: &str) -> Vec<&'s str> {
        let mut out: Vec<&str> = Vec::new();
        let mut todo = vec![id];
        while let Some(at) = todo.pop() {
            for (_, s) in self.held.get(at).into_iter().flatten() {
                out.push(&s.id);
                todo.push(&s.id);
            }
        }
        out
    }
}

/// Where a symbol starts and ends.
fn span(s: &SymbolFact) -> ((i64, i64), (i64, i64)) {
    (
        (s.range.start_line, s.range.start_col),
        (s.range.end_line, s.range.end_col),
    )
}

/// A signature without the annotations and attributes before it, which mark a declaration and do not tell it from others.
/// None when it tells nothing: of a declaration without a body only the first line is kept.
pub fn bare<'t>(signature: &'t str, file: &str) -> Option<&'t str> {
    let (read, _) = Notes::default().read(signature, language_of(file));
    let bare = &signature[read..];
    let whole = bare.matches('(').count() == bare.matches(')').count();
    (whole && !bare.is_empty()).then_some(bare)
}

/// The same of what the index holds, cut or not.
pub fn indexed(s: &SymbolFact) -> &str {
    bare(&s.signature, &s.file).unwrap_or(&s.signature)
}

/// What tells the signature of a symbol from others, without annotations where no secret was concealed in it.
fn told(s: &SymbolFact) -> &str {
    if s.concealed.is_empty() {
        indexed(s)
    } else {
        &s.concealed
    }
}

/// Positions (in base, in head) of what one key holds on both sides.
type Sides<'s, K> = BTreeMap<K, (Vec<usize>, Vec<usize>)>;

fn sides<'s, K: Ord>(
    base: &[&'s SymbolFact],
    head: &[&'s SymbolFact],
    key: impl Fn(bool, &'s SymbolFact) -> Option<K>,
) -> Sides<'s, K> {
    let mut out: Sides<K> = BTreeMap::new();
    for (i, s) in base.iter().enumerate() {
        if let Some(k) = key(true, s) {
            out.entry(k).or_default().0.push(i);
        }
    }
    for (i, s) in head.iter().enumerate() {
        if let Some(k) = key(false, s) {
            out.entry(k).or_default().1.push(i);
        }
    }
    out
}

/// Which symbols of one name in one place are the same in base and head: positions in both.
fn same_name(heads: &Heads, base: &[&SymbolFact], head: &[&SymbolFact]) -> Vec<(usize, usize)> {
    if let ([_], [_]) = (base, head) {
        return vec![(0, 0)];
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut taken = (vec![false; base.len()], vec![false; head.len()]);
    let mut pair = |b: usize, h: usize| {
        if !taken.0[b] && !taken.1[h] {
            (taken.0[b], taken.1[h]) = (true, true);
            out.push((b, h));
        }
    };
    // the only one of its kind
    for (b, h) in sides(base, head, |_, s| Some(s.kind.as_str())).into_values() {
        if let ([b], [h]) = (&b[..], &h[..]) {
            pair(*b, *h);
        }
    }
    // equal text: in order, when none was added or removed
    for ((_, _, hash), (b, h)) in sides(base, head, |_, s| Some((&s.kind, told(s), &s.body_hash))) {
        if !hash.is_empty() && b.len() == h.len() {
            b.into_iter().zip(h).for_each(|(b, h)| pair(b, h));
        }
    }
    // edited: a signature no other of the name had or has
    for (b, h) in sides(base, head, |in_base, s| {
        Some((&s.kind, heads.bare(in_base, s)?))
    })
    .into_values()
    {
        if let ([b], [h]) = (&b[..], &h[..]) {
            pair(*b, *h);
        }
    }
    out
}

/// Which callbacks of one place are the same: those of equal text, and an edited one where it alone holds its
/// registration before and after. Where the two disagree nothing is known.
fn same_callback(
    base: &[&SymbolFact],
    head: &[&SymbolFact],
    registered: &dyn Fn(bool, &str) -> Result<Registered>,
) -> Result<Vec<(usize, usize)>> {
    let mut by: BTreeMap<Registered, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (i, s) in base.iter().enumerate() {
        by.entry(registered(true, &s.id)?).or_default().0.push(i);
    }
    for (i, s) in head.iter().enumerate() {
        by.entry(registered(false, &s.id)?).or_default().1.push(i);
    }
    // the partner each has by registration
    let mut alone = (vec![None; base.len()], vec![None; head.len()]);
    for (_, (b, h)) in by.into_iter().filter(|(r, _)| !r.is_empty()) {
        if let ([b], [h]) = (&b[..], &h[..]) {
            (alone.0[*b], alone.1[*h]) = (Some(*h), Some(*b));
        }
    }
    let text = |s: &SymbolFact| (s.kind.clone(), s.mark(), s.body_hash.clone());
    let mut out: Vec<(usize, usize)> = Vec::new();
    // matched, or refused as text and registration disagree
    let mut settled = (vec![false; base.len()], vec![false; head.len()]);
    for ((_, _, hash), (b, h)) in sides(base, head, |_, s| Some(text(s))) {
        if hash.is_empty() || b.len() != h.len() {
            continue;
        }
        let equal: HashSet<usize> = h.iter().copied().collect();
        let mut both: Vec<(usize, usize)> = b
            .iter()
            .filter_map(|b| Some((*b, alone.0[*b]?)))
            .filter(|(_, h)| equal.contains(h))
            .collect();
        for (b, h) in &both {
            (settled.0[*b], settled.1[*h]) = (true, true);
        }
        out.append(&mut both);
        let b: Vec<usize> = b.into_iter().filter(|b| !settled.0[*b]).collect();
        let h: Vec<usize> = h.into_iter().filter(|h| !settled.1[*h]).collect();
        for (b, h) in b.into_iter().zip(h) {
            (settled.0[b], settled.1[h]) = (true, true);
            if alone.0[b].is_none() && alone.1[h].is_none() {
                out.push((b, h));
            }
        }
    }
    for (b, h) in alone.0.iter().enumerate() {
        if let Some(h) = *h
            && !settled.0[b]
            && !settled.1[h]
        {
            out.push((b, h));
        }
    }
    Ok(out)
}

/// Makes symbols without a twin unknown, with everything they hold.
fn unknown(twins: &mut HashMap<String, Twin>, nest: &Nest, symbols: &[&SymbolFact]) {
    for s in symbols {
        if matches!(twins.get(&s.id), Some(Twin::Is(_))) {
            continue;
        }
        for id in nest.within(&s.id).into_iter().chain([s.id.as_str()]) {
            twins.entry(id.to_string()).or_insert(Twin::Unknown);
        }
    }
}

/// The symbols the changed files hold in the base or in the head.
pub fn changed_symbols(store: &Store, diffs: &[FileDiff], base: bool) -> Result<Vec<SymbolFact>> {
    let mut out = Vec::new();
    for d in diffs {
        if let Some(p) = if base { &d.old_path } else { &d.new_path } {
            out.extend(store.list_symbols(Some(p))?);
        }
    }
    Ok(out)
}

/// What is nested in a symbol: path, kind, signature and text of each.
fn nested<'s>(
    s: &SymbolFact,
    all: &'s [SymbolFact],
    paths: &'s HashMap<String, String>,
) -> Vec<(&'s str, &'s str, String, &'s str)> {
    let prefix = format!("{}.", paths[&s.id]);
    let mut out: Vec<_> = all
        .iter()
        .filter(|o| o.file == s.file && o.name != MODULE_NAME)
        .filter(|o| span(o).0 >= span(s).0 && span(o).1 <= span(s).1)
        .filter(|o| paths[&o.id].starts_with(&prefix))
        .map(|o| {
            (
                paths[&o.id].as_str(),
                o.kind.as_str(),
                o.mark(),
                o.body_hash.as_str(),
            )
        })
        .collect();
    out.sort_unstable();
    out
}

impl Pairs {
    /// Whether a symbol of the base and one of the head in another file may be the same one, moved: name, holder, kind,
    /// signature and text are equal, and so is what is nested in them. all: the symbols of their files.
    pub fn may_be_moved(
        &self,
        (b, all_base): (&SymbolFact, &[SymbolFact]),
        (h, all_head): (&SymbolFact, &[SymbolFact]),
    ) -> bool {
        b.file != h.file
            && self.base_paths[&b.id] == self.head_paths[&h.id]
            && b.kind == h.kind
            && equal(b, h)
            && nested(b, all_base, &self.base_paths) == nested(h, all_head, &self.head_paths)
    }
}

/// Where the symbols went that are not in their file any more, by base id: moved when one symbol of the head may be it
/// and it alone may be that one. What is only in a test now is gone from production.
pub fn moves(
    pairs: &Pairs,
    base: &[SymbolFact],
    head: &[SymbolFact],
    is_test: &dyn Fn(&str) -> bool,
) -> HashMap<String, Twin> {
    // git's guess that a file was renamed proves no pair
    let left = |s: &SymbolFact, twins: &HashMap<String, Twin>| match twins.get(&s.id) {
        None => false,
        Some(Twin::Is(o)) => file_of(o) != s.file,
        Some(_) => true,
    };
    type Named<'s> = (Vec<&'s SymbolFact>, Vec<&'s SymbolFact>);
    let mut named: BTreeMap<&str, Named> = BTreeMap::new();
    for s in base.iter().filter(|s| left(s, &pairs.head_of)) {
        named.entry(&pairs.base_paths[&s.id]).or_default().0.push(s);
    }
    for s in head.iter().filter(|s| left(s, &pairs.base_of)) {
        named.entry(&pairs.head_paths[&s.id]).or_default().1.push(s);
    }
    let mut out = HashMap::new();
    for (bs, hs) in named.into_values() {
        for b in &bs {
            let near: Vec<&SymbolFact> = hs
                .iter()
                .copied()
                .filter(|h| h.file != b.file && (is_test(&b.file) || !is_test(&h.file)))
                .collect();
            let twins: Vec<&SymbolFact> = near
                .iter()
                .copied()
                .filter(|h| pairs.may_be_moved((b, base), (h, head)))
                .collect();
            let alone = bs
                .iter()
                .filter(|o| o.kind == b.kind && equal(o, b))
                .count()
                == 1;
            let twin = match &twins[..] {
                _ if pairs.head_of[&b.id] == Twin::Unknown => Twin::Unknown,
                _ if near.is_empty() => Twin::Absent,
                [h] if alone && pairs.base_of[&h.id] != Twin::Unknown => Twin::Is(h.id.clone()),
                _ => Twin::Unknown,
            };
            out.insert(b.id.clone(), twin);
        }
    }
    out
}

impl Pairs {
    /// Matches the symbols of a change's files. stores: base and head; renames: (old, new) paths.
    pub fn of_change(
        stores: (&Store, &Store),
        base: &[SymbolFact],
        head: &[SymbolFact],
        renames: &[(String, String)],
        heads: Heads,
    ) -> Result<Pairs> {
        let renamed = renames
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        Pairs::new(
            base,
            head,
            &renamed,
            &|in_base, id| {
                let store = if in_base { stores.0 } else { stores.1 };
                let entries = store.entry_points_of(id)?;
                Ok(entries.into_iter().map(|e| (e.kind, e.detail)).collect())
            },
            heads,
        )
    }

    /// Matches the symbols of the changed files, from the outside in: what is nested in a symbol is compared only with
    /// what is nested in the same one. renamed: head path by base path. registered: of a symbol of the base (true) or
    /// the head.
    pub fn new<'s>(
        base: &'s [SymbolFact],
        head: &'s [SymbolFact],
        renamed: &HashMap<&str, &str>,
        registered: &dyn Fn(bool, &str) -> Result<Registered>,
        heads: Heads,
    ) -> Result<Pairs> {
        let (in_base, in_head) = (Nest::new(base), Nest::new(head));
        let mut out = Pairs::default();
        let same = |bs: &[&SymbolFact], hs: &[&SymbolFact]| {
            if bs.iter().chain(hs).any(|s| is_callback(s)) {
                same_callback(bs, hs, registered)
            } else {
                Ok(same_name(&heads, bs, hs))
            }
        };
        let old: HashMap<&str, &str> = renamed.iter().map(|(a, b)| (*b, *a)).collect();
        let mut todo: Vec<(&str, &str)> = Vec::new();
        let files: BTreeSet<&str> = head.iter().map(|s| s.file.as_str()).collect();
        for f in files {
            match old.get(f) {
                Some(o) => todo.push((o, f)),
                None if !renamed.contains_key(f) => todo.push((f, f)),
                None => {}
            }
        }
        while let Some((b, h)) = todo.pop() {
            let mut names: BTreeMap<&str, (Vec<&SymbolFact>, Vec<&SymbolFact>)> = BTreeMap::new();
            for (n, s) in in_base.held.get(b).into_iter().flatten() {
                names.entry(n).or_default().0.push(s);
            }
            for (n, s) in in_head.held.get(h).into_iter().flatten() {
                names.entry(n).or_default().1.push(s);
            }
            for (bs, hs) in names.into_values() {
                let mut pairs = same(&bs, &hs)?;
                pairs.sort_unstable();
                if pairs.windows(2).any(|w| w[0].1 > w[1].1) {
                    out.reordered
                        .extend(pairs.iter().map(|p| hs[p.1].id.clone()));
                }
                for (b, h) in &pairs {
                    out.pair(bs[*b], hs[*h]);
                    todo.push((&bs[*b].id, &hs[*h].id));
                }
                // what is left on both sides may be the same, edited, or not
                if pairs.len() < bs.len() && pairs.len() < hs.len() {
                    unknown(&mut out.head_of, &in_base, &bs);
                    unknown(&mut out.base_of, &in_head, &hs);
                }
            }
        }
        // a symbol without a partner in its place may have kept its name while what holds it came, went or was put
        // around it: a body written inside its class and then outside, an object that is now a class
        type Named<'s> = (Vec<&'s SymbolFact>, Vec<&'s SymbolFact>);
        let mut named: BTreeMap<(&str, usize, &str), Named> = BTreeMap::new();
        for s in base.iter().filter(|s| s.name != MODULE_NAME) {
            let file = renamed.get(s.file.as_str()).copied().unwrap_or(&s.file);
            let path = in_base.paths[&s.id].as_str();
            named.entry((file, path.len(), path)).or_default().0.push(s);
        }
        for s in head.iter().filter(|s| s.name != MODULE_NAME) {
            let path = in_head.paths[&s.id].as_str();
            named
                .entry((&s.file, path.len(), path))
                .or_default()
                .1
                .push(s);
        }
        for (bs, hs) in named.into_values() {
            let free = |twins: &HashMap<String, Twin>, s: &SymbolFact| !twins.contains_key(&s.id);
            if !bs.iter().any(|b| free(&out.head_of, b))
                && !hs.iter().any(|h| free(&out.base_of, h))
            {
                continue;
            }
            // two symbols that stand in different ones of the same name are two
            let apart = |out: &Pairs, b: Option<&str>, h: Option<&str>| {
                let now = in_head.places(h);
                in_base.places(b).iter().any(|(path, at)| {
                    now.get(path)
                        .is_some_and(|n| out.head_of.get(*at) != Some(&Twin::Is(n.to_string())))
                })
            };
            for (b, h) in same(&bs, &hs)? {
                let (b, h) = (bs[b], hs[h]);
                let (from, to) = (in_base.place(b), in_head.place(h));
                if free(&out.head_of, b) && free(&out.base_of, h) && !apart(&out, from, to) {
                    out.pair(b, h);
                    out.rehoused.push((b.id.clone(), h.id.clone()));
                }
            }
            // by place, as many of one name may stand in one
            let open = |twins: &HashMap<String, Twin>, nest: &Nest<'s>, all: &[&'s SymbolFact]| {
                let mut out: BTreeMap<Option<&'s str>, Vec<&'s SymbolFact>> = BTreeMap::new();
                for s in all {
                    if !matches!(twins.get(&s.id), Some(Twin::Is(_))) {
                        out.entry(nest.place(s)).or_default().push(s);
                    }
                }
                out
            };
            let (old, new) = (
                open(&out.head_of, &in_base, &bs),
                open(&out.base_of, &in_head, &hs),
            );
            let mut left: (BTreeSet<Option<&str>>, BTreeSet<Option<&str>>) = Default::default();
            for (b, h) in old.keys().flat_map(|b| new.keys().map(move |h| (*b, *h))) {
                if !apart(&out, b, h) {
                    left.0.insert(b);
                    left.1.insert(h);
                }
            }
            for b in left.0 {
                unknown(&mut out.head_of, &in_base, &old[&b]);
            }
            for h in left.1 {
                unknown(&mut out.base_of, &in_head, &new[&h]);
            }
        }
        for (all, twins) in [(base, &mut out.head_of), (head, &mut out.base_of)] {
            for s in all.iter().filter(|s| s.name != MODULE_NAME) {
                twins.entry(s.id.clone()).or_insert(Twin::Absent);
            }
        }
        (out.base_paths, out.head_paths) = (in_base.paths, in_head.paths);
        out.heads = heads;
        Ok(out)
    }

    fn pair(&mut self, b: &SymbolFact, h: &SymbolFact) {
        self.base_of.insert(h.id.clone(), Twin::Is(b.id.clone()));
        self.head_of.insert(b.id.clone(), Twin::Is(h.id.clone()));
    }

    /// The base id of a head symbol. A symbol of a file the change leaves alone is its own.
    pub fn before<'s>(&'s self, id: &'s str) -> Option<&'s str> {
        match self.base_of.get(id) {
            None => Some(id),
            Some(Twin::Is(b)) => Some(b),
            Some(_) => None,
        }
    }

    /// The head ids of the symbols that differ between base and head or are not known to be the same, and of every
    /// symbol around one of them.
    pub fn changed(&self, base: &[SymbolFact], head: &[SymbolFact]) -> HashSet<String> {
        fn by_file(all: &[SymbolFact]) -> HashMap<&str, Vec<&SymbolFact>> {
            let mut out: HashMap<&str, Vec<&SymbolFact>> = HashMap::new();
            for s in all.iter().filter(|s| s.name != MODULE_NAME) {
                out.entry(s.file.as_str()).or_default().push(s);
            }
            out
        }
        let around = |files: &HashMap<&str, Vec<&SymbolFact>>, s: &SymbolFact| -> Vec<String> {
            let (start, end) = span(s);
            files[s.file.as_str()]
                .iter()
                .filter(|o| o.id != s.id && span(o).0 <= start && span(o).1 >= end)
                .map(|o| o.id.clone())
                .collect()
        };
        let old: HashMap<&str, &SymbolFact> = base.iter().map(|s| (s.id.as_str(), s)).collect();
        let (base_files, head_files) = (by_file(base), by_file(head));
        let reordered: HashSet<&str> = self.reordered.iter().map(String::as_str).collect();
        let mut out = HashSet::new();
        for h in head.iter().filter(|h| h.name != MODULE_NAME) {
            let same = self
                .before(&h.id)
                .and_then(|b| old.get(b))
                .is_some_and(|b| {
                    b.body_hash == h.body_hash
                        && b.same_signature(h)
                        && b.decorators == h.decorators
                });
            if !same {
                out.insert(h.id.clone());
            }
            if !same || reordered.contains(h.id.as_str()) {
                out.extend(around(&head_files, h));
            }
        }
        let new: HashMap<&str, &SymbolFact> = head.iter().map(|s| (s.id.as_str(), s)).collect();
        for (_, h) in &self.rehoused {
            out.extend(around(&head_files, new[h.as_str()]));
        }
        let left: HashSet<&str> = self.rehoused.iter().map(|(b, _)| b.as_str()).collect();
        for b in base.iter().filter(|b| b.name != MODULE_NAME) {
            if left.contains(b.id.as_str()) || !matches!(self.head_of[&b.id], Twin::Is(_)) {
                for o in around(&base_files, b) {
                    if let Twin::Is(h) = &self.head_of[&o] {
                        out.insert(h.clone());
                    }
                }
            }
        }
        out
    }
}

/// Reads the lines of a file for the comments and attributes that stand before a declaration.
#[derive(Default)]
pub struct Notes {
    pub block: bool,
    /// Brackets of an attribute still open.
    pub depth: usize,
    /// The last line was a line comment: a blank line ends what it is attached to.
    pub line_comment: bool,
}

impl Notes {
    /// How much of a line, from its start, is comments and attributes, and where its comments begin.
    pub fn read(&mut self, line: &str, lang: Option<&str>) -> (usize, Vec<std::ops::Range<usize>>) {
        let hash = matches!(lang, Some("python" | "ruby" | "bash" | "php" | "elixir"));
        let square = matches!(lang, Some("csharp" | "cpp" | "c"));
        let mut comments = Vec::new();
        let mut i = 0;
        let after_comment = std::mem::take(&mut self.line_comment);
        if !self.block && self.depth == 0 && after_comment && line.trim().is_empty() {
            return (0, comments);
        }
        loop {
            if self.block {
                let end = line[i..].find("*/").map(|n| i + n + 2);
                self.block = end.is_none();
                comments.push(i..end.unwrap_or(line.len()));
                i = end.unwrap_or(line.len());
            }
            if self.depth > 0 {
                let mut quote = None;
                let mut skip = false;
                let mut end = line.len();
                for (n, c) in line[i..].char_indices() {
                    if std::mem::take(&mut skip) {
                        continue;
                    }
                    match (quote, c) {
                        (Some(_), '\\') => skip = true,
                        (Some(q), c) if q == c => quote = None,
                        (Some(_), _) => {}
                        (None, '"' | '\'') => quote = Some(c),
                        (None, '(' | '[' | '{') => self.depth += 1,
                        (None, ')' | ']' | '}') => {
                            self.depth -= 1;
                            if self.depth == 0 {
                                end = i + n + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                i = end;
            }
            i += line[i..].len() - line[i..].trim_start().len();
            let rest = &line[i..];
            if rest.is_empty() {
                return (line.len(), comments);
            } else if rest.starts_with("#[") || rest.starts_with("#![") {
                i += rest.find('[').expect("just matched") + 1;
                self.depth = 1;
            } else if rest.starts_with("//") || hash && rest.starts_with('#') {
                self.line_comment = true;
                comments.push(i..line.len());
                return (line.len(), comments);
            } else if rest.starts_with("/*") {
                self.block = true;
                comments.push(i..i + 2);
                i += 2;
            } else if square && rest.starts_with('[') {
                i += 1;
                self.depth = 1;
            } else if let Some(name) = rest.strip_prefix('@') {
                let n = name
                    .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '$')))
                    .unwrap_or(name.len());
                if n == 0 || &name[..n] == "interface" {
                    return (i, comments);
                }
                i += 1 + n;
                if line[i..].starts_with('(') {
                    i += 1;
                    self.depth = 1;
                }
            } else {
                return (i, comments);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbol(id: &str, start: i64, end: i64, hash: &str) -> SymbolFact {
        SymbolFact {
            id: id.into(),
            kind: "function".into(),
            name: id.rsplit(['#', '.']).next().unwrap().into(),
            file: file_of(id).into(),
            range: skim_core::model::Range {
                start_line: start,
                start_col: 1,
                end_line: end,
                end_col: 2,
            },
            exported: true,
            signature: String::new(),
            body_hash: hash.into(),
            decorators: vec![],
            concealed: String::new(),
        }
    }

    /// A renamed file changes nothing in it; a change in a nested function is one of each symbol around it, not of the
    /// symbols beside it.
    #[test]
    fn what_changed_follows_renames_and_nesting() {
        let to_new = |id: &str| id.replace("old.ts#", "new.ts#");
        let changed = |base: &[SymbolFact], head: &[SymbolFact]| -> HashSet<String> {
            let renamed = HashMap::from([("old.ts", "new.ts")]);
            Pairs::new(
                base,
                head,
                &renamed,
                &|_, _| Ok(Registered::new()),
                Heads::default(),
            )
            .unwrap()
            .changed(base, head)
        };
        let base = [
            symbol("old.ts#a", 1, 9, "a"),
            symbol("old.ts#a.b", 2, 4, "b"),
            symbol("old.ts#c", 10, 12, "c"),
        ];
        let moved: Vec<SymbolFact> = base
            .iter()
            .map(|s| {
                symbol(
                    &to_new(&s.id),
                    s.range.start_line,
                    s.range.end_line,
                    &s.body_hash,
                )
            })
            .collect();
        assert!(changed(&base, &moved).is_empty());
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        let mut nested = moved.clone();
        nested[1].body_hash = "other".into();
        assert_eq!(changed(&base, &nested), ids(&["new.ts#a", "new.ts#a.b"]));
        let gone = [moved[0].clone(), moved[2].clone()];
        assert_eq!(changed(&base, &gone), ids(&["new.ts#a"]));
    }

    /// Both maps say the same of every symbol, whatever is nested, moved or cannot be told.
    #[test]
    fn a_match_is_said_from_both_sides() {
        let method = |id: &str, start: i64, end: i64, hash: &str| SymbolFact {
            signature: hash[..1].to_string(),
            ..symbol(id, start, end, hash)
        };
        // two holders of one name, each with a nested one; a method outside its type; an object without a symbol
        let states: Vec<Vec<SymbolFact>> = vec![
            vec![
                symbol("a#t", 1, 20, "t"),
                method("a#t.h", 2, 8, "x1"),
                symbol("a#t.h.in", 3, 4, "i"),
                method("a#t.h@10", 10, 18, "x2"),
                symbol("a#t.h@10.in", 11, 12, "i"),
                symbol("a#M", 30, 32, "m"),
                symbol("a#M.get", 40, 42, "g"),
            ],
            vec![
                symbol("a#t", 1, 20, "t"),
                method("a#t.h", 2, 8, "x3"),
                symbol("a#t.h.in", 3, 4, "i"),
                method("a#t.h@10", 10, 18, "x4"),
                symbol("a#t.h@10.in", 11, 12, "i"),
                symbol("a#M.get", 40, 42, "g"),
            ],
            vec![
                symbol("a#t.h.in", 3, 4, "i"),
                method("a#t.h@10", 10, 18, "x2"),
                symbol("a#t.h@10.in", 11, 12, "i"),
                symbol("a#M", 30, 50, "m"),
                symbol("a#M.get", 40, 42, "g"),
                symbol("a#M.get@44", 44, 46, "g"),
            ],
            vec![
                symbol("a#t", 1, 20, "t"),
                symbol("a#t.h.in", 3, 4, "i"),
                symbol("a#t.h.in@6", 6, 7, "j"),
                symbol("a#M", 30, 32, "m"),
                symbol("a#M@34", 34, 50, "m"),
                symbol("a#M.get", 40, 42, "k"),
            ],
        ];
        let mut seen = BTreeSet::new();
        for (n, base) in states.iter().enumerate() {
            for (m, head) in states.iter().enumerate() {
                let p = Pairs::new(
                    base,
                    head,
                    &HashMap::new(),
                    &|_, _| Ok(Registered::new()),
                    Heads::default(),
                )
                .unwrap();
                assert_eq!((p.head_of.len(), p.base_of.len()), (base.len(), head.len()));
                for (here, there) in [(&p.head_of, &p.base_of), (&p.base_of, &p.head_of)] {
                    for (id, twin) in here {
                        match twin {
                            Twin::Is(o) => {
                                assert_eq!(there[o], Twin::Is(id.clone()), "{n} {m} {id}");
                                seen.insert("is");
                            }
                            Twin::Absent => {
                                seen.insert("absent");
                            }
                            Twin::Unknown => {
                                seen.insert("unknown");
                            }
                        }
                    }
                }
                if n == m {
                    assert!(p.changed(base, head).is_empty(), "{n}");
                }
            }
        }
        assert_eq!(seen.len(), 3, "{seen:?}");
        // beside two that cannot be told apart, what is new in a third that is known is new
        let three = |hashes: [&str; 3]| {
            vec![
                method("a#h", 1, 9, hashes[0]),
                method("a#h@10", 10, 19, hashes[1]),
                method("a#h@20", 20, 29, hashes[2]),
            ]
        };
        let base = three(["x1", "x2", "y1"]);
        let mut head = three(["x3", "x4", "y1"]);
        head.push(symbol("a#h@20.in", 21, 22, "i"));
        let p = Pairs::new(
            &base,
            &head,
            &HashMap::new(),
            &|_, _| Ok(Registered::new()),
            Heads::default(),
        )
        .unwrap();
        assert_eq!(p.base_of["a#h"], Twin::Unknown);
        assert_eq!(p.base_of["a#h@20"], Twin::Is("a#h@20".into()));
        assert_eq!(p.base_of["a#h@20.in"], Twin::Absent);
        // two of one text and then one, in the other holder one and then two: together as many, but in neither
        let two = |first: &[i64], second: &[i64]| {
            let mut all = vec![method("a#h", 1, 9, "x"), method("a#h@10", 10, 19, "y")];
            for (holder, lines) in [("a#h", first), ("a#h@10", second)] {
                for (n, l) in lines.iter().enumerate() {
                    let line = if n == 0 {
                        String::new()
                    } else {
                        format!("@{l}")
                    };
                    all.push(symbol(&format!("{holder}.in{line}"), *l, *l, "i"));
                }
            }
            all
        };
        let (base, head) = (two(&[2, 4], &[12]), two(&[2], &[12, 14]));
        let p = Pairs::new(
            &base,
            &head,
            &HashMap::new(),
            &|_, _| Ok(Registered::new()),
            Heads::default(),
        )
        .unwrap();
        assert_eq!(p.base_of["a#h"], Twin::Is("a#h".into()));
        for id in ["a#h.in", "a#h@10.in", "a#h@10.in@14"] {
            assert_eq!(p.base_of[id], Twin::Unknown, "{id}");
        }
        // in a renamed file a method keeps its name while its class is put around it
        let base = [symbol("a#M", 1, 3, "m"), symbol("a#M.get", 5, 6, "g")];
        let head = [symbol("b#M", 1, 9, "m"), symbol("b#M.get", 5, 6, "g")];
        let renamed = HashMap::from([("a", "b")]);
        let p = Pairs::new(
            &base,
            &head,
            &renamed,
            &|_, _| Ok(Registered::new()),
            Heads::default(),
        )
        .unwrap();
        assert_eq!(p.base_of["b#M.get"], Twin::Is("a#M.get".into()));
        // a method that leaves its class or comes to it changes the class, whatever its text says
        let out = [symbol("a#M", 1, 3, "m"), symbol("a#M.get", 5, 6, "g")];
        let inside = [symbol("a#M", 1, 9, "m"), symbol("a#M.get", 5, 6, "g")];
        for (base, head) in [(&out, &inside), (&inside, &out)] {
            let p = Pairs::new(
                base,
                head,
                &HashMap::new(),
                &|_, _| Ok(Registered::new()),
                Heads::default(),
            )
            .unwrap();
            assert_eq!(p.base_of["a#M.get"], Twin::Is("a#M.get".into()));
            assert_eq!(p.changed(base, head), HashSet::from(["a#M".to_string()]));
        }
    }
}
