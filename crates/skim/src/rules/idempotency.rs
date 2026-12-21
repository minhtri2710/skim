//! Retryable entry points that perform a non-idempotent write without a guard (src/rules/idempotency.ts).

use std::collections::{BTreeSet, HashMap};

use crate::config::RulesConfig;
use crate::lang::sql::{TableKey, table_keys};
use crate::slice::deps::Delivery;
use crate::slice::graph::{CallGraph, Direction, Reached};
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::source::SourceView;
use crate::slice::stmt::{CallValue, CallValues, Condition, IntraSlice};
use crate::slice::target::display_target;
use skim_core::js::{self, Object, Value};
use skim_core::jsre::JsRegex;
use skim_core::model::{EffectFact, EntryPointFact, FindingFact, Location, SymbolFact, finding_id};

const WRITE_KINDS: &[&str] = &["db-write", "queue-publish", "http-out"];
/// Rejected guards a message names; the evidence lists all.
const MESSAGE_REASONS: usize = 2;

/// A non-idempotent write: a repeat changes state again.
fn is_unsafe_write(e: &EffectFact) -> bool {
    WRITE_KINDS.contains(&e.kind.as_str()) && !e.idempotent
}

struct Hop {
    symbol_id: String,
    /// Line in this symbol of the call leading to the next hop, or of the write for the last hop.
    line: usize,
    /// Values of that call's arguments; None without statement analysis.
    values: Option<CallValues>,
    /// What the delivery of the entry point reaches in this symbol, through the arguments of the calls before it.
    delivery: Delivery,
}

struct Guard;

/// Something on the path that looks like a guard and is not one, with why.
struct Rejected {
    at: String,
    reason: String,
    /// A dedupe claim that is not atomic with the write: a failure between them loses the write on redelivery.
    window: bool,
}

struct PathFacts {
    /// Each condition with where it is and the index of the hop whose symbol holds it.
    conditions: Vec<(Condition, String, usize)>,
    slices: Vec<(IntraSlice, String)>,
}

/// a.b is the same value as a.b.c and as a (a part of it, or the whole it is part of); a["k"] like a.k.
fn same_value(a: &str, b: &str) -> bool {
    let within = |x: &str, whole: &str| {
        x.starts_with(&format!("{whole}.")) || x.starts_with(&format!("{whole}["))
    };
    a == b || within(a, b) || within(b, a)
}

/// Calls whose value differs on every attempt: ids, random numbers and clocks.
const UNSTABLE: &str = r"(uuid|guid|nanoid|ulid|random|new_v[47]|cuid)\w*\(|uuid\.new|\bnow\(|Date\.now|currentTimeMillis|nanoTime|time\.time|hrtime|performance\.now";

/// True when a table symbol id (path#name) names the table an effect writes: the whole qualified name, or its last
/// part for an unqualified target.
fn names_table(id: &str, target: &str) -> bool {
    let name = js::to_lower(&id[id.find('#').map_or(0, |i| i + 1)..]);
    let target = js::to_lower(target);
    name == target
        || name
            .rsplit_once('.')
            .is_some_and(|(_, last)| last == target)
}

/// The values that derive from the delivery.
fn inputs<'a>(vs: &'a [CallValue], delivery: &Delivery) -> Vec<&'a CallValue> {
    vs.iter().filter(|v| delivery.carries(&v.origin)).collect()
}

fn se(e: crate::error::Error) -> String {
    e.to_string()
}

fn sorted_unique(items: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = items.collect::<BTreeSet<_>>().into_iter().collect();
    js::sort_strings(&mut v);
    v
}

enum Check {
    Read(Vec<String>),
    Claim(Vec<String>),
}

impl Check {
    fn name(&self) -> &'static str {
        match self {
            Check::Read(_) => "read",
            Check::Claim(_) => "claim",
        }
    }
}

struct Checker<'a, 'w> {
    graph: &'a CallGraph<'a>,
    source: &'a SourceView<'w>,
    severity: String,
    extra_guards: Vec<String>,
}

impl Checker<'_, '_> {
    fn symbol(&self, id: &str) -> Result<SymbolFact, String> {
        self.graph
            .symbol(id)
            .map_err(se)?
            .ok_or_else(|| format!("symbol {id} is not in the index"))
    }

    fn hops(
        &self,
        reached: &HashMap<String, Reached>,
        r: &Reached,
        write: &EffectFact,
    ) -> Result<Vec<Hop>, String> {
        let mut out = Vec::new();
        let mut delivery = Delivery::Entry;
        for (i, id) in r.path.iter().enumerate() {
            let next = r.path.get(i + 1);
            let symbol = self.symbol(id)?;
            let line = match next {
                None => write.call_site.start_line as usize,
                Some(n) => reached
                    .get(n)
                    .and_then(|x| x.via.as_ref())
                    .map(|v| v.edge.provenance.start_line as usize)
                    .ok_or("path step without an edge")?,
            };
            let col = next.is_none().then_some(write.call_site.start_col as usize);
            out.push(Hop {
                symbol_id: id.clone(),
                line,
                values: self.source.call_values(&symbol, line, col)?,
                delivery: delivery.clone(),
            });
            if let Some(n) = next {
                delivery = self
                    .source
                    .deliver(&delivery, &symbol, line, &self.symbol(n)?)?;
            }
        }
        Ok(out)
    }

    fn path_facts(&self, hops: &[Hop]) -> Result<PathFacts, String> {
        let mut facts = PathFacts {
            conditions: Vec::new(),
            slices: Vec::new(),
        };
        for (i, hop) in hops.iter().enumerate() {
            let symbol = self.symbol(&hop.symbol_id)?;
            let at = format!("{}:{}", symbol.file, hop.line);
            for c in self.source.conditions(&symbol, hop.line)? {
                let cat = format!("{}:{}", symbol.file, c.start_line);
                facts.conditions.push((c, cat, i));
            }
            for s in self.source.line_slices(&symbol, hop.line)? {
                facts.slices.push((s, at.clone()));
            }
        }
        Ok(facts)
    }

    /// A check on the line: "read" when the symbol reads the db there (directly or through a callee), "claim" for an
    /// upsert whose result it can test; with the tables it reads or claims.
    fn check_at(&self, symbol_id: &str, line: usize) -> Result<Option<Check>, String> {
        let own: Vec<EffectFact> = self
            .graph
            .effects_of(symbol_id)
            .map_err(se)?
            .into_iter()
            .filter(|e| {
                e.call_site.start_line as usize <= line && line <= e.call_site.end_line as usize
            })
            .collect();
        let reads: Vec<&EffectFact> = own.iter().filter(|e| e.kind == "db-read").collect();
        if !reads.is_empty() {
            return Ok(Some(Check::Read(sorted_unique(
                reads.iter().map(|e| e.target.clone()),
            ))));
        }
        let claims: Vec<&EffectFact> = own
            .iter()
            .filter(|e| e.kind == "db-write" && e.operation == "upsert")
            .collect();
        if !claims.is_empty() {
            return Ok(Some(Check::Claim(sorted_unique(
                claims.iter().map(|e| e.target.clone()),
            ))));
        }
        let mut via_callee = Vec::new();
        for n in self
            .graph
            .neighbors(symbol_id, Direction::Callees, false)
            .map_err(se)?
            .into_iter()
            .filter(|n| n.edge.provenance.start_line as usize == line)
        {
            for t in self
                .graph
                .transitive_effects(&n.id, DEFAULT_DEPTH)
                .map_err(se)?
            {
                if t.effect.kind == "db-read" {
                    via_callee.push(t.effect.target);
                }
            }
        }
        Ok((!via_callee.is_empty()).then(|| Check::Read(sorted_unique(via_callee.into_iter()))))
    }

    /// Whether a keyed read check stops a redelivery: the write itself records what the check reads (same table), or a
    /// marker write of that table in the same symbol commits in one transaction with it. A marker committed apart leaves a
    /// window: written after the write, a failure between them repeats the write; written before, it drops it.
    fn read_marks(
        &self,
        symbol_id: &str,
        file: &str,
        check_line: usize,
        tables: &[String],
        write: &EffectFact,
        write_line: usize,
    ) -> Result<Result<(), String>, String> {
        // a table not known statically is outside the evidence: no claim either way
        if tables.iter().any(|t| t == "?")
            || (write.kind == "db-write" && tables.contains(&write.target))
        {
            return Ok(Ok(()));
        }
        let mut markers: Vec<EffectFact> = self
            .graph
            .effects_of(symbol_id)
            .map_err(se)?
            .into_iter()
            .filter(|e| {
                e.kind == "db-write"
                    && tables.contains(&e.target)
                    && e.call_site.start_line as usize > check_line
                    && e.call_site.start_line as usize != write_line
            })
            .collect();
        markers.sort_by_key(|e| e.call_site.start_line);
        // no marker in this symbol: the delivery is recorded elsewhere (a callee, another handler, the sender) or not at all,
        // which the evidence cannot tell apart; the keyed check deciding the write stands
        let Some(marker) = markers.first() else {
            return Ok(Ok(()));
        };
        let marker_line = marker.call_site.start_line as usize;
        if write.kind == "db-write" && self.same_transaction(symbol_id, marker_line, write_line)? {
            return Ok(Ok(()));
        }
        let after = marker_line > write_line;
        Ok(Err(format!(
            "the check at {file}:{check_line} is marked by the {} of {} at {file}:{marker_line}, which commits apart from the {} {}: a failure between them {}",
            marker.operation,
            marker.target,
            write.kind,
            write.operation,
            if after {
                format!("repeats the {} on redelivery", write.operation)
            } else {
                format!("drops the {} on redelivery", write.operation)
            }
        )))
    }

    /// True when a transaction of the symbol (BEGIN .. COMMIT) holds both lines.
    fn same_transaction(&self, symbol_id: &str, a: usize, b: usize) -> Result<bool, String> {
        let fx = self.graph.effects_of(symbol_id).map_err(se)?;
        let ends: Vec<usize> = fx
            .iter()
            .filter(|e| e.operation == "commit")
            .map(|e| e.call_site.start_line as usize)
            .collect();
        Ok(fx.iter().filter(|e| e.operation == "begin").any(|begin| {
            let from = begin.call_site.start_line as usize;
            let commit = ends.iter().copied().filter(|l| *l > from).min();
            commit.is_some_and(|c| from < a.min(b) && a.max(b) < c)
        }))
    }

    /// Guards are evidence that a redelivery does not repeat the write: a check of a db read or claim that decides
    /// whether the write runs (an enclosing condition or an earlier exit, never a check after it) and is keyed by a value
    /// of the delivery the write also uses; a key from the delivery passed to the write; a project guard from extraGuards.
    /// A claim also has to commit with the write. Everything else that looks like a guard is listed as rejected.
    fn guards(
        &self,
        hops: &[Hop],
        facts: &PathFacts,
        write: &EffectFact,
    ) -> Result<(Vec<Guard>, Vec<Rejected>), String> {
        let mut guards: Vec<Guard> = Vec::new();
        let mut rejected: Vec<Rejected> = Vec::new();
        let last = hops.last().ok_or("empty path")?;
        for (c, _, i) in &facts.conditions {
            let hop = &hops[*i];
            for d in &c.deps {
                let Some(found) = self.check_at(&hop.symbol_id, d.start_line)? else {
                    continue;
                };
                let check = found.name();
                let tables = match &found {
                    Check::Read(t) | Check::Claim(t) => t,
                };
                let symbol = self.symbol(&hop.symbol_id)?;
                let at = format!("{}:{}", symbol.file, d.start_line);
                let key_values = self.source.call_values(&symbol, d.start_line, None)?;
                let keys = inputs(
                    key_values.as_ref().map_or(&[][..], |v| &v.values),
                    &hop.delivery,
                );
                let used = inputs(
                    hop.values.as_ref().map_or(&[][..], |v| &v.values),
                    &hop.delivery,
                );
                let shared: Vec<&&CallValue> = keys
                    .iter()
                    .filter(|k| used.iter().any(|u| same_value(&k.access, &u.access)))
                    .collect();
                let marks = if check == "read" && !shared.is_empty() && std::ptr::eq(hop, last) {
                    self.read_marks(
                        &hop.symbol_id,
                        &symbol.file,
                        d.start_line,
                        tables,
                        write,
                        hop.line,
                    )?
                } else {
                    Ok(())
                };
                if keys.is_empty() {
                    rejected.push(Rejected {
                        at,
                        reason: format!(
                            "{} tests a {check} keyed by no value of the delivery",
                            c.text
                        ),
                        window: false,
                    });
                } else if shared.is_empty() {
                    let names: Vec<&str> = keys.iter().map(|k| k.access.as_str()).collect();
                    rejected.push(Rejected {
                        at,
                        reason: format!(
                            "{} tests a {check} keyed by {}, which the write does not use",
                            c.text,
                            names.join(", ")
                        ),
                        window: false,
                    });
                } else if let Err(reason) = marks {
                    rejected.push(Rejected {
                        at,
                        reason,
                        window: true,
                    });
                } else if check == "claim"
                    && !(write.kind == "db-write"
                        && self.same_transaction(&hop.symbol_id, d.start_line, hop.line)?)
                {
                    let reason = if write.kind == "db-write" {
                        format!(
                            "the claim at {at} commits apart from the {} {}: a failure between them leaves the claim and drops the {} on redelivery",
                            write.kind, write.operation, write.operation
                        )
                    } else if self.same_transaction(&hop.symbol_id, d.start_line, hop.line)? {
                        format!(
                            "the {} {} runs inside the transaction of the claim at {at} and cannot roll back with it: a failed commit undoes the claim and the retry repeats the {}",
                            write.kind, write.operation, write.operation
                        )
                    } else {
                        format!(
                            "the claim at {at} commits apart from the {} {}: a failure between them leaves the claim and drops the {} on redelivery",
                            write.kind, write.operation, write.operation
                        )
                    };
                    rejected.push(Rejected {
                        at,
                        reason,
                        window: true,
                    });
                } else {
                    guards.push(Guard);
                }
            }
        }
        // a key from the delivery guards the write it reaches: named in the write's own values, or passed down the
        // path in the parameter slots of each callee (keyed) until the write uses one of them
        let key_re = skim_core::re!(
            r"idempotency[-_ ]?key|x-request-id|dedupe?(lication)?[-_ ]?(id|key)",
            "i"
        );
        let mut keyed: BTreeSet<usize> = BTreeSet::new();
        let mut passed: Option<(String, String)> = None;
        for (i, hop) in hops.iter().enumerate() {
            let symbol = self.symbol(&hop.symbol_id)?;
            let at = format!("{}:{}", symbol.file, hop.line);
            let named = |v: &CallValues| -> Vec<(String, bool)> {
                let mut out: Vec<(String, bool)> = v
                    .values
                    .iter()
                    .filter(|x| key_re.test(&x.access))
                    .map(|x| (x.access.clone(), hop.delivery.carries(&x.origin)))
                    .collect();
                out.extend(
                    v.definitions
                        .iter()
                        .filter(|d| key_re.test(&d.text))
                        .map(|d| (d.text.clone(), hop.delivery.carries(&d.origin))),
                );
                out
            };
            let carries = |v: &CallValues| {
                named(v).iter().any(|n| n.1)
                    || v.values.iter().any(|x| x.origin.from_slots(&keyed))
                    || v.definitions.iter().any(|d| d.origin.from_slots(&keyed))
            };
            let here = hop.values.as_ref().map(named).unwrap_or_default();
            if let Some((name, _)) = here.iter().find(|n| n.1) {
                passed.get_or_insert((name.clone(), at.clone()));
            } else if let Some(first) = here.first() {
                rejected.push(Rejected {
                    at: at.clone(),
                    reason: format!(
                        "{} is made per delivery, so a retry uses a new key",
                        first.0
                    ),
                    window: false,
                });
            }
            match hops.get(i + 1) {
                Some(next) => {
                    keyed = self
                        .source
                        .arg_slots(&symbol, hop.line, &self.symbol(&next.symbol_id)?, &carries)
                        .map_err(se)?
                        .unwrap_or_default();
                }
                None => {
                    if hop.values.as_ref().is_some_and(carries) {
                        guards.push(Guard);
                    } else if let Some((name, from)) = &passed {
                        rejected.push(Rejected {
                            at: from.clone(),
                            reason: format!(
                                "{name} from the delivery does not reach the {} {} at {at}: the call passes it nowhere the write uses",
                                write.kind, write.operation
                            ),
                            window: false,
                        });
                    }
                }
            }
        }
        let mut lines: Vec<String> = facts
            .slices
            .iter()
            .flat_map(|(s, _)| s.lines.iter().map(|l| l.text.clone()))
            .collect();
        lines.extend(facts.conditions.iter().map(|(c, _, _)| c.text.clone()));
        for pattern in &self.extra_guards {
            let re = JsRegex::new(pattern, "")?;
            if lines.iter().any(|l| re.test(l)) || hops.iter().any(|h| re.test(&h.symbol_id)) {
                guards.push(Guard);
            }
        }
        match self.unique_key(last, write)? {
            Some((true, _, _)) => guards.push(Guard),
            Some((false, at, detail)) => rejected.push(Rejected {
                at,
                reason: detail,
                window: false,
            }),
            None => {}
        }
        let last_file = self.symbol(&last.symbol_id)?.file;
        for fx in self.graph.effects_of(&last.symbol_id).map_err(se)? {
            let at = format!("{last_file}:{}", fx.call_site.start_line);
            if fx.kind == "db-write"
                && fx.idempotent
                && fx.operation == "upsert"
                && fx.call_site.start_line < write.call_site.start_line
                && !rejected.iter().any(|r| r.at == at)
            {
                rejected.push(Rejected {
                    at,
                    reason: format!(
                        "the upsert of {} before it decides nothing about this write",
                        fx.target
                    ),
                    window: false,
                });
            }
        }
        Ok((guards, rejected))
    }

    /// An INSERT whose bound columns cover a primary key or unique constraint that .sql files declare on its table (in
    /// every file declaring it, as per-dialect schemas do): a redelivery with the same values fails on the key instead
    /// of writing again, when the write takes a value of the delivery. Not a guard when no value of the delivery reaches
    /// the write, or the name matches tables of different schemas.
    fn unique_key(
        &self,
        last: &Hop,
        write: &EffectFact,
    ) -> Result<Option<(bool, String, String)>, String> {
        if write.kind != "db-write" || write.operation != "insert" || write.columns.is_empty() {
            return Ok(None);
        }
        let tables: Vec<SymbolFact> = self
            .graph
            .tables_used_by(&last.symbol_id)
            .map_err(se)?
            .into_iter()
            .filter(|u| {
                u.edge.provenance.start_line == write.call_site.start_line
                    && u.table.kind == "table"
                    && names_table(&u.table.id, &write.target)
            })
            .map(|u| u.table)
            .collect();
        let covers = |k: &TableKey| k.columns.iter().all(|c| write.columns.contains(c));
        let same = |a: &TableKey, b: &TableKey| a.columns.join(",") == b.columns.join(",");
        let Some(first) = tables.first() else {
            return Ok(None);
        };
        let key = table_keys(first).into_iter().find(|k| {
            covers(k)
                && tables
                    .iter()
                    .all(|t| table_keys(t).iter().any(|o| same(o, k)))
        });
        let Some(k) = key else { return Ok(None) };
        let declared: Vec<String> = tables
            .iter()
            .map(|t| format!("{}:{}", t.file, t.range.start_line))
            .collect();
        let key_text = format!(
            "{} ({}) of {} declared at {}",
            if k.primary {
                "primary key"
            } else {
                "unique key"
            },
            k.columns.join(", "),
            write.target,
            declared.join(", ")
        );
        let at = format!(
            "{}:{}",
            self.symbol(&last.symbol_id)?.file,
            write.call_site.start_line
        );
        let mut names: Vec<String> = tables
            .iter()
            .map(|t| js::to_lower(&t.id[t.id.find('#').map_or(0, |i| i + 1)..]))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        js::sort_strings(&mut names);
        if names.len() > 1 {
            return Ok(Some((
                false,
                at,
                format!(
                    "the {key_text} may not be this table's: {} are both named {}",
                    names.join(" and "),
                    write.target
                ),
            )));
        }
        let symbol = self.symbol(&last.symbol_id)?;
        let binds = self.source.bind_values(
            &symbol,
            write.call_site.start_line as usize,
            write.call_site.start_col as usize,
        )?;
        let Some(binds) = binds.filter(|b| b.len() == write.columns.len()) else {
            return Ok(Some((
                false,
                at,
                format!(
                    "the insert sets the {key_text}, but its bound values are not listed in the call, so they cannot be tied to the delivery"
                ),
            )));
        };
        let mut stable = Vec::new();
        for column in &k.columns {
            let Some(i) = write.columns.iter().position(|c| c == column) else {
                return Ok(None);
            };
            let (text, values) = &binds[i];
            let unstable = |t: &str| skim_core::re!(UNSTABLE, "i").test(t);
            let why = if unstable(text) || values.definitions.iter().any(|d| unstable(&d.text)) {
                Some("is made per attempt")
            } else if inputs(&values.values, &last.delivery).is_empty() {
                Some("takes no value of the delivery")
            } else {
                None
            };
            if let Some(why) = why {
                return Ok(Some((
                    false,
                    at,
                    format!(
                        "the insert sets the {key_text}, but its column {column} takes {text}, which {why}, so a retry writes a new row"
                    ),
                )));
            }
            stable.push(format!("{column} from {text}"));
        }
        Ok(Some((
            true,
            at,
            format!(
                "the insert binds the {key_text} from values of the delivery ({}): a redelivery fails on the key instead of writing again",
                stable.join(", ")
            ),
        )))
    }

    /// What the evidence cannot show: guards in code without statement analysis, a statement whose text is not static.
    fn uncertainty(&self, hops: &[Hop], write: &EffectFact) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for h in hops {
            if h.values.is_none() {
                out.push(format!(
                    "no statement analysis of {}: guards there are not visible",
                    display_target(&h.symbol_id)
                ));
            } else if h.delivery == Delivery::Unknown {
                out.push(format!(
                    "the call into {} does not match its arguments to the parameters: which of its values come from the delivery is not shown",
                    display_target(&h.symbol_id)
                ));
            }
        }
        if write.provenance.confidence < 1.0 {
            let why = match (write.operation.as_str(), write.provenance.source.as_str()) {
                ("dynamic", _) => "its statement text is built at run time".to_string(),
                ("unparsed", _) => "no supported SQL dialect parses its statement".to_string(),
                (_, "ast") => {
                    "its package is inferred from the import, without installed declarations"
                        .to_string()
                }
                (_, source) => format!("from {source} evidence"),
            };
            out.push(format!(
                "the {} is classified with confidence {}: {why}",
                write.kind,
                js::number_to_string(write.provenance.confidence)
            ));
        }
        let mut seen = std::collections::HashSet::new();
        out.retain(|x| seen.insert(x.clone()));
        out
    }

    fn check(&self, entry: &EntryPointFact) -> Result<Vec<FindingFact>, String> {
        let traversal = self
            .graph
            .traverse(
                &entry.symbol_id,
                Direction::Callees,
                DEFAULT_DEPTH,
                None,
                false,
            )
            .map_err(se)?;
        let reached: HashMap<String, Reached> = traversal
            .iter()
            .map(|r| (r.id.clone(), r.clone()))
            .collect();
        let mut out = Vec::new();
        for r in &traversal {
            for write in self
                .graph
                .effects_of(&r.id)
                .map_err(se)?
                .into_iter()
                .filter(is_unsafe_write)
            {
                let hops = self.hops(&reached, r, &write)?;
                let facts = self.path_facts(&hops)?;
                let (guards, rejected) = self.guards(&hops, &facts, &write)?;
                if !guards.is_empty() {
                    continue;
                }
                let uncertainty = self.uncertainty(&hops, &write);
                let writer = self.symbol(&r.id)?;
                let location = Location {
                    file: writer.file.clone(),
                    start_line: write.call_site.start_line,
                    end_line: write.call_site.end_line,
                };
                let window = rejected.iter().find(|x| x.window);
                let what = format!(
                    "retryable {} entry point {} reaches {} {} {}",
                    entry.kind, entry.detail, write.kind, write.operation, write.target
                );
                let message = match window {
                    Some(w) => format!(
                        "{what} behind a dedupe check or claim that is not atomic with it: {}",
                        w.reason
                    ),
                    None => {
                        let named: Vec<&str> = rejected
                            .iter()
                            .take(MESSAGE_REASONS)
                            .map(|x| x.reason.as_str())
                            .collect();
                        let tail = if rejected.is_empty() {
                            String::new()
                        } else {
                            format!("; not guards: {}", named.join("; "))
                        };
                        format!(
                            "{what} without an idempotency guard (no keyed dedupe check or claim before it, no idempotency key from the delivery){tail}"
                        )
                    }
                };
                let message = if uncertainty.is_empty() {
                    message
                } else {
                    format!("{message} (uncertain: {})", uncertainty.join("; "))
                };
                let mut path = Vec::new();
                for h in &hops {
                    let s = self.symbol(&h.symbol_id)?;
                    path.push(obj(vec![
                        ("target", Value::str(display_target(&h.symbol_id))),
                        ("at", Value::str(format!("{}:{}", s.file, h.line))),
                        ("signature", Value::str(s.signature.clone())),
                        (
                            "callLine",
                            Value::str(js::trim(&self.source.line(&s.file, h.line)?)),
                        ),
                    ]));
                }
                let mut ids = vec![entry.symbol_id.clone()];
                ids.extend(r.path.iter().cloned());
                out.push(FindingFact {
                    id: finding_id("idempotency", &location, &ids),
                    rule_id: "idempotency".into(),
                    severity: self.severity.clone(),
                    message,
                    location,
                    evidence: obj(vec![
                        (
                            "entryPoint",
                            obj(vec![
                                ("target", Value::str(display_target(&entry.symbol_id))),
                                ("kind", Value::str(entry.kind.clone())),
                                ("detail", Value::str(entry.detail.clone())),
                                ("retryable", Value::Bool(entry.retryable)),
                            ]),
                        ),
                        (
                            "effect",
                            obj(vec![
                                ("kind", Value::str(write.kind.clone())),
                                ("operation", Value::str(write.operation.clone())),
                                ("target", Value::str(write.target.clone())),
                                (
                                    "at",
                                    Value::str(format!(
                                        "{}:{}",
                                        writer.file, write.call_site.start_line
                                    )),
                                ),
                                (
                                    "provenance",
                                    obj(vec![
                                        ("source", Value::str(write.provenance.source.clone())),
                                        ("confidence", Value::Number(write.provenance.confidence)),
                                        ("detail", Value::str(write.provenance.detail.clone())),
                                    ]),
                                ),
                            ]),
                        ),
                        ("path", Value::Array(path)),
                        (
                            "conditions",
                            Value::Array(
                                facts
                                    .conditions
                                    .iter()
                                    .map(|(c, at, _)| {
                                        obj(vec![
                                            ("kind", Value::str(c.kind.as_str())),
                                            ("at", Value::str(at.clone())),
                                            ("text", Value::str(c.text.clone())),
                                        ])
                                    })
                                    .collect(),
                            ),
                        ),
                        (
                            "slices",
                            Value::Array(
                                facts
                                    .slices
                                    .iter()
                                    .map(|(s, at)| {
                                        let j = s.to_js();
                                        obj(vec![
                                            ("at", Value::str(at.clone())),
                                            (
                                                "lines",
                                                j.as_object()
                                                    .and_then(|o| o.get("lines"))
                                                    .cloned()
                                                    .unwrap_or(Value::Null),
                                            ),
                                            (
                                                "inputs",
                                                j.as_object()
                                                    .and_then(|o| o.get("inputs"))
                                                    .cloned()
                                                    .unwrap_or(Value::Null),
                                            ),
                                        ])
                                    })
                                    .collect(),
                            ),
                        ),
                        (
                            "rejected",
                            Value::Array(
                                rejected
                                    .iter()
                                    .map(|x| {
                                        obj(vec![
                                            ("at", Value::str(x.at.clone())),
                                            ("reason", Value::str(x.reason.clone())),
                                        ])
                                    })
                                    .collect(),
                            ),
                        ),
                        (
                            "uncertainty",
                            Value::Array(uncertainty.iter().cloned().map(Value::String).collect()),
                        ),
                    ]),
                });
            }
        }
        Ok(out)
    }
}

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

pub fn idempotency_findings(
    graph: &CallGraph,
    source: &SourceView,
    config: &RulesConfig,
) -> Result<Vec<FindingFact>, String> {
    let cfg = config.get("idempotency");
    let get = |k: &str| cfg.as_object().and_then(|o| o.get(k));
    if !matches!(get("enabled"), Some(Value::Bool(true))) {
        return Ok(Vec::new());
    }
    let checker = Checker {
        graph,
        source,
        severity: get("severity")
            .and_then(Value::as_str)
            .unwrap_or("error")
            .to_string(),
        extra_guards: get("extraGuards")
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    };
    let mut out: Vec<FindingFact> = Vec::new();
    for entry in graph
        .all_entry_points()
        .map_err(se)?
        .iter()
        .filter(|e| e.retryable)
    {
        for f in checker.check(entry)? {
            if !out.iter().any(|x| x.id == f.id) {
                out.push(f);
            }
        }
    }
    Ok(out)
}
