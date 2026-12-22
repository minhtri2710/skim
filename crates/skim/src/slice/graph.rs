//! Call graph over the stored facts, with interface dispatch through "overrides" edges (src/slice/graph.ts). Facts
//! are read from the store on first use, per symbol, through its indexes, so a query reads only the neighborhood it
//! visits; the store must not change while the graph is in use.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::error::Result;
use crate::store::Store;
use skim_core::js;
use skim_core::model::{EdgeFact, EffectFact, EntryPointFact, SymbolFact, route_key};

/// Edge kinds that register a handler with a framework (a route, a queue consumer): the framework calls it later, so
/// the registering symbol reads the handler rather than calling it.
pub const REGISTRATION_KINDS: &[&str] = &["handles-route", "consumes-queue"];

/// Edge kinds along which control flows from one symbol into another.
const CALL_KINDS: &[&str] = &[
    "calls",
    "instantiates",
    "references",
    "handles-route",
    "consumes-queue",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Callees,
    Callers,
    /// Callers plus readers of variables: everything whose behavior depends on a symbol.
    Dependents,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Neighbor {
    pub id: String,
    pub edge: EdgeFact,
    /// True when the step goes through interface/abstract dispatch ("overrides" edges).
    pub dispatch: bool,
    /// True when the step crosses a service link: an HTTP call into a route's handler, or a publish into a consumer.
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reached {
    pub id: String,
    pub depth: usize,
    /// Symbol ids from the start to this node, in traversal order.
    pub path: Vec<String>,
    /// The edge used to reach this node; None for the start.
    pub via: Option<Neighbor>,
    /// Lowest confidence of the edges on the path; 1 for the start.
    pub confidence: f64,
}

pub struct EffectPath {
    pub effect: EffectFact,
    /// Call path from the start symbol to the symbol performing the effect.
    pub path: Vec<String>,
}

pub struct TableUse {
    pub edge: EdgeFact,
    pub table: SymbolFact,
}

type Memo<V> = RefCell<HashMap<String, V>>;

fn memo<V: Clone>(map: &Memo<V>, key: &str, load: impl FnOnce() -> Result<V>) -> Result<V> {
    if let Some(v) = map.borrow().get(key) {
        return Ok(v.clone());
    }
    let v = load()?;
    map.borrow_mut().insert(key.to_string(), v.clone());
    Ok(v)
}

#[derive(Default)]
struct Routes {
    handlers: HashMap<String, Vec<String>>,
    keys: HashMap<String, Vec<String>>,
}

pub struct CallGraph<'s> {
    store: &'s Store,
    symbols: Memo<Option<SymbolFact>>,
    out: Memo<Vec<EdgeFact>>,
    into: Memo<Vec<EdgeFact>>,
    readers: Memo<Vec<EdgeFact>>,
    table_users: Memo<Vec<EdgeFact>>,
    table_uses: Memo<Vec<EdgeFact>>,
    overridden_by: Memo<Vec<String>>,
    overrides_of: Memo<Vec<String>>,
    effects: Memo<Vec<EffectFact>>,
    entries: Memo<Vec<EntryPointFact>>,
    all_entries: RefCell<Option<Vec<EntryPointFact>>>,
    routes: RefCell<Option<std::rc::Rc<Routes>>>,
}

impl<'s> CallGraph<'s> {
    pub fn new(store: &'s Store) -> Self {
        CallGraph {
            store,
            symbols: Memo::default(),
            out: Memo::default(),
            into: Memo::default(),
            readers: Memo::default(),
            table_users: Memo::default(),
            table_uses: Memo::default(),
            overridden_by: Memo::default(),
            overrides_of: Memo::default(),
            effects: Memo::default(),
            entries: Memo::default(),
            all_entries: RefCell::default(),
            routes: RefCell::default(),
        }
    }

    pub fn store(&self) -> &'s Store {
        self.store
    }

    pub fn symbol(&self, id: &str) -> Result<Option<SymbolFact>> {
        memo(&self.symbols, id, || Ok(self.store.get_symbol(id)?))
    }

    /// Loads the symbols among ids that are not loaded yet, in one query.
    fn load_symbols<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let mut seen = HashSet::new();
        let missing: Vec<String> = ids
            .into_iter()
            .filter(|id| seen.insert(*id) && !self.symbols.borrow().contains_key(*id))
            .map(str::to_string)
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let mut symbols = self.symbols.borrow_mut();
        for id in &missing {
            symbols.insert(id.clone(), None);
        }
        for s in self.store.symbols_with_ids(&missing)? {
            symbols.insert(s.id.clone(), Some(s));
        }
        Ok(())
    }

    fn loaded(&self, id: &str) -> bool {
        matches!(self.symbols.borrow().get(id), Some(Some(_)))
    }

    pub fn effects_of(&self, id: &str) -> Result<Vec<EffectFact>> {
        memo(&self.effects, id, || Ok(self.store.effects_of(id)?))
    }

    /// Every entry point, sorted by symbol id, kind and detail.
    pub fn all_entry_points(&self) -> Result<Vec<EntryPointFact>> {
        if self.all_entries.borrow().is_none() {
            let mut all = self.store.list_entry_points()?;
            let key =
                |e: &EntryPointFact| format!("{}\u{0}{}\u{0}{}", e.symbol_id, e.kind, e.detail);
            all.sort_by(|a, b| js::cmp_utf16(&key(a), &key(b)));
            *self.all_entries.borrow_mut() = Some(all);
        }
        Ok(self.all_entries.borrow().clone().unwrap())
    }

    pub fn entry_points_of(&self, id: &str) -> Result<Vec<EntryPointFact>> {
        memo(&self.entries, id, || Ok(self.store.entry_points_of(id)?))
    }

    fn calls_from(&self, id: &str) -> Result<Vec<EdgeFact>> {
        memo(&self.out, id, || {
            Ok(self.store.edges_from(id, Some(CALL_KINDS))?)
        })
    }

    /// Calls and instantiations a symbol makes that the index could not resolve to a declaration.
    pub fn unresolved_calls(&self, id: &str) -> Result<Vec<EdgeFact>> {
        Ok(self
            .calls_from(id)?
            .into_iter()
            .filter(|e| e.to_id.starts_with("unresolved:"))
            .collect())
    }

    fn calls_to(&self, id: &str) -> Result<Vec<EdgeFact>> {
        memo(&self.into, id, || {
            Ok(self.store.edges_to(id, Some(CALL_KINDS))?)
        })
    }

    fn reads_of(&self, id: &str) -> Result<Vec<EdgeFact>> {
        memo(&self.readers, id, || {
            Ok(self.store.edges_to(id, Some(&["reads"]))?)
        })
    }

    /// uses-table edges to a table or view: the symbols whose database effects touch it.
    fn users_of(&self, id: &str) -> Result<Vec<EdgeFact>> {
        memo(&self.table_users, id, || {
            Ok(self.store.edges_to(id, Some(&["uses-table"]))?)
        })
    }

    /// Tables and views (declared in .sql files) a symbol's database effects touch, with the linking edges.
    pub fn tables_used_by(&self, id: &str) -> Result<Vec<TableUse>> {
        let edges = memo(&self.table_uses, id, || {
            Ok(self.store.edges_from(id, Some(&["uses-table"]))?)
        })?;
        self.load_symbols(edges.iter().map(|e| e.to_id.as_str()))?;
        let symbols = self.symbols.borrow();
        Ok(edges
            .into_iter()
            .filter_map(|edge| {
                symbols
                    .get(&edge.to_id)
                    .cloned()
                    .flatten()
                    .map(|table| TableUse { edge, table })
            })
            .collect())
    }

    fn implementations(&self, id: &str) -> Result<Vec<String>> {
        memo(&self.overridden_by, id, || {
            Ok(self
                .store
                .edges_to(id, Some(&["overrides"]))?
                .into_iter()
                .map(|e| e.from_id)
                .collect())
        })
    }

    fn overridden(&self, id: &str) -> Result<Vec<String>> {
        memo(&self.overrides_of, id, || {
            Ok(self
                .store
                .edges_from(id, Some(&["overrides"]))?
                .into_iter()
                .map(|e| e.to_id)
                .collect())
        })
    }

    /// Handlers serving each route key, and the route keys each handler serves (loaded once).
    fn routes(&self) -> Result<std::rc::Rc<Routes>> {
        if let Some(r) = self.routes.borrow().as_ref() {
            return Ok(r.clone());
        }
        let mut r = Routes::default();
        for route in self.store.list_routes()? {
            if route.handler_id.is_empty() {
                continue;
            }
            let key = route_key(&route.service, &route.method, &route.path);
            r.handlers
                .entry(key.clone())
                .or_default()
                .push(route.handler_id.clone());
            r.keys.entry(route.handler_id).or_default().push(key);
        }
        let r = std::rc::Rc::new(r);
        *self.routes.borrow_mut() = Some(r.clone());
        Ok(r)
    }

    /// Steps across service links: forward from a caller or publisher, backward from a handler or consumer.
    fn links(&self, id: &str, direction: Direction) -> Result<Vec<Neighbor>> {
        let mut out = Vec::new();
        let link = |id: String, edge: EdgeFact| Neighbor {
            id,
            edge,
            dispatch: false,
            link: true,
        };
        if direction == Direction::Callees {
            for edge in self.store.edges_from(id, Some(&["calls-route"]))? {
                for h in self
                    .routes()?
                    .handlers
                    .get(&edge.to_id)
                    .cloned()
                    .unwrap_or_default()
                {
                    out.push(link(h, edge.clone()));
                }
            }
            for edge in self.store.edges_from(id, Some(&["publishes-to"]))? {
                out.push(link(edge.to_id.clone(), edge));
            }
        } else {
            for key in self.routes()?.keys.get(id).cloned().unwrap_or_default() {
                for edge in self.store.edges_to(&key, Some(&["calls-route"]))? {
                    out.push(link(edge.from_id.clone(), edge));
                }
            }
            for edge in self.store.edges_to(id, Some(&["publishes-to"]))? {
                out.push(link(edge.from_id.clone(), edge));
            }
        }
        Ok(out)
    }

    /// Other route keys the call behind a calls-route edge also matched (a tie split its confidence), sorted; empty
    /// for a unique match and for other edges.
    pub fn route_ties(&self, edge: &EdgeFact) -> Result<Vec<String>> {
        if edge.kind != "calls-route" {
            return Ok(vec![]);
        }
        Ok(self
            .store
            .edges_from(&edge.from_id, Some(&["calls-route"]))?
            .into_iter()
            .filter(|e| {
                e.provenance.start_line == edge.provenance.start_line && e.to_id != edge.to_id
            })
            .map(|e| e.to_id)
            .collect())
    }

    fn closure(
        &self,
        start: &str,
        step: impl Fn(&str) -> Result<Vec<String>>,
    ) -> Result<Vec<String>> {
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        let mut queue = step(start)?;
        let mut i = 0;
        while i < queue.len() {
            let id = queue[i].clone();
            i += 1;
            if !seen.insert(id.clone()) {
                continue;
            }
            queue.extend(step(&id)?);
            order.push(id);
        }
        js::sort_strings(&mut order);
        Ok(order)
    }

    /// Members a symbol implements or overrides, transitively, sorted.
    pub fn bases_of(&self, id: &str) -> Result<Vec<String>> {
        self.closure(id, |x| self.overridden(x))
    }

    /// Project symbols one step away, sorted by id (in-process steps before link steps to the same symbol); dispatch
    /// targets follow overrides edges transitively. With links, steps across service links are added; without, the
    /// graph stays inside each service, as the rules and plain caller/callee queries need.
    pub fn neighbors(&self, id: &str, direction: Direction, links: bool) -> Result<Vec<Neighbor>> {
        let mut candidates = Vec::new();
        let plain = |id: &str, edge: &EdgeFact, dispatch: bool| Neighbor {
            id: id.to_string(),
            edge: edge.clone(),
            dispatch,
            link: false,
        };
        if direction == Direction::Callees {
            for edge in self.calls_from(id)? {
                candidates.push(plain(&edge.to_id, &edge, false));
                for imp in self.closure(&edge.to_id, |x| self.implementations(x))? {
                    candidates.push(plain(&imp, &edge, true));
                }
            }
        } else {
            for edge in self.calls_to(id)? {
                candidates.push(plain(&edge.from_id, &edge, false));
            }
            // a table or view is used by the symbols that read or write it
            for edge in self.users_of(id)? {
                candidates.push(plain(&edge.from_id, &edge, false));
            }
            if direction == Direction::Dependents {
                for edge in self.reads_of(id)? {
                    candidates.push(plain(&edge.from_id, &edge, false));
                }
            }
            for base in self.bases_of(id)? {
                for edge in self.calls_to(&base)? {
                    candidates.push(plain(&edge.from_id, &edge, true));
                }
            }
        }
        if links {
            candidates.extend(self.links(id, direction)?);
        }
        self.load_symbols(candidates.iter().map(|n| n.id.as_str()))?;
        let mut seen = HashSet::new();
        let mut found: Vec<Neighbor> = candidates
            .into_iter()
            .filter(|n| n.id != id && self.loaded(&n.id) && seen.insert(n.id.clone()))
            .collect();
        found.sort_by(|a, b| js::cmp_utf16(&a.id, &b.id));
        Ok(found)
    }

    /// Breadth-first traversal. Nodes for which stop_at returns true are reported but not expanded, except across
    /// service links when links is set: an entry point stops the walk inside its service, not into the services that
    /// call its route or publish to it.
    pub fn traverse(
        &self,
        start: &str,
        direction: Direction,
        depth: usize,
        stop_at: Option<&dyn Fn(&str) -> Result<bool>>,
        links: bool,
    ) -> Result<Vec<Reached>> {
        let mut reached = vec![Reached {
            id: start.to_string(),
            depth: 0,
            path: vec![start.to_string()],
            via: None,
            confidence: 1.0,
        }];
        let mut index: HashMap<String, usize> = HashMap::from([(start.to_string(), 0)]);
        let mut frontier = vec![start.to_string()];
        let mut d = 1;
        while d <= depth && !frontier.is_empty() {
            let mut next = Vec::new();
            for id in &frontier {
                let stopped = id != start
                    && match stop_at {
                        Some(f) => f(id)?,
                        None => false,
                    };
                if stopped && !links {
                    continue;
                }
                let (from_path, from_conf) = {
                    let r = &reached[index[id]];
                    (r.path.clone(), r.confidence)
                };
                for n in self.neighbors(id, direction, links)? {
                    if (stopped && !n.link) || index.contains_key(&n.id) {
                        continue;
                    }
                    let mut path = from_path.clone();
                    path.push(n.id.clone());
                    let confidence = from_conf.min(n.edge.provenance.confidence);
                    index.insert(n.id.clone(), reached.len());
                    next.push(n.id.clone());
                    reached.push(Reached {
                        id: n.id.clone(),
                        depth: d,
                        path,
                        via: Some(n),
                        confidence,
                    });
                }
            }
            frontier = next;
            d += 1;
        }
        Ok(reached)
    }

    /// Effects of the symbol and of everything it calls, each with the shortest call path.
    pub fn transitive_effects(&self, start: &str, depth: usize) -> Result<Vec<EffectPath>> {
        let mut out = Vec::new();
        for r in self.traverse(start, Direction::Callees, depth, None, false)? {
            for effect in self.effects_of(&r.id)? {
                out.push(EffectPath {
                    effect,
                    path: r.path.clone(),
                });
            }
        }
        Ok(out)
    }
}
