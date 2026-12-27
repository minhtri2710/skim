//! What a change lost: exported symbols, re-exports, entry points and effects of the base that the head does not have,
//! apart from what moved and from what cannot be told. The rules are in docs/specs/n-loss-report.md.

use skim_core::js::{self, Value};
use skim_core::output::packet::obj;

/// Entries of one group shown as text; the data holds all.
const SHOWN: usize = 20;

/// What the report does not look at; said with every report, also when nothing was found.
pub const NOT_CHECKED: &[&str] = &[
    "use outside this repository",
    "names a module gets or loses at run time",
    "a call dropped from a kept function, and an effect reached only through it",
    "other behaviour inside a kept function",
];

/// An exported symbol that is gone, or is there and no longer exported.
pub struct LostSymbol {
    pub target: String,
    pub kind: String,
    pub at: String,
    pub what: String,
    /// Symbols in other files that used it at base; None when that is not known.
    pub users: Option<usize>,
}

pub struct MovedSymbol {
    pub name: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    /// Whether the old place still gives it to its users; None when that is not known.
    pub kept: Option<bool>,
    pub how: String,
}

/// A name a file passed on from another one.
pub struct LostReexport {
    pub name: String,
    pub at: String,
    pub of: String,
    /// The other changed file that passes it on now.
    pub to: Option<String>,
}

/// A name a file still passes on, for another symbol than before.
pub struct ChangedReexport {
    pub name: String,
    pub at: String,
    pub before: String,
    pub after: String,
}

pub struct LostEntry {
    pub kind: String,
    pub detail: String,
    pub target: String,
    pub at: String,
    /// Where it is registered in the head.
    pub to: Option<String>,
}

pub struct LostEffect {
    pub effect: String,
    pub target: String,
    pub at: String,
    /// The function that has the same effect in the head: it came there, or was there before.
    pub now: Option<String>,
}

pub struct Unclear {
    pub target: String,
    pub at: String,
    pub why: String,
}

#[derive(Default)]
pub struct Lines {
    pub added: usize,
    pub removed: usize,
}

#[derive(Default)]
pub struct Lost {
    pub symbols: Vec<LostSymbol>,
    pub reexports: Vec<LostReexport>,
    pub changed_reexports: Vec<ChangedReexport>,
    pub entries: Vec<LostEntry>,
    pub effects: Vec<LostEffect>,
    /// Entry points that left one place and are still registered at another one that had them.
    pub still: Vec<LostEntry>,
    pub moved_symbols: Vec<MovedSymbol>,
    pub moved_reexports: Vec<LostReexport>,
    pub moved_entries: Vec<LostEntry>,
    pub moved_effects: Vec<LostEffect>,
    pub unknown: Vec<Unclear>,
    /// Changed files that neither index has.
    pub outside: Vec<String>,
    /// Files that may have lost names and were not read, or not on both sides.
    pub unread: usize,
    /// Removed symbols that are not listed.
    pub not_exported: usize,
    pub in_tests: usize,
    pub production: Lines,
    pub tests: Lines,
    pub other: Lines,
    /// Files git takes for renamed count as removed and added.
    pub renamed: usize,
}

fn s(v: &str) -> Value {
    Value::str(v.to_string())
}

pub fn or_null(v: &Option<String>) -> Value {
    v.clone().map_or(Value::Null, Value::String)
}

pub fn list<T>(v: &[T], f: impl Fn(&T) -> Vec<(&'static str, Value)>) -> Value {
    Value::Array(v.iter().map(|x| obj(f(x))).collect())
}

fn group<T>(out: &mut Vec<String>, title: &str, v: &[T], f: impl Fn(&T) -> String) {
    if v.is_empty() {
        return;
    }
    out.push(format!("{title}: {}", v.len()));
    out.extend(v.iter().take(SHOWN).map(|x| format!("  {}", f(x))));
    if v.len() > SHOWN {
        out.push(format!("  and {} more (--json lists all)", v.len() - SHOWN));
    }
}

impl Lost {
    pub fn nothing_lost(&self) -> bool {
        self.symbols.is_empty()
            && self.reexports.is_empty()
            && self.changed_reexports.is_empty()
            && self.entries.is_empty()
            && self.effects.is_empty()
    }

    pub fn sort(&mut self) {
        self.symbols
            .sort_by(|a, b| js::cmp_utf16(&a.target, &b.target));
        self.moved_symbols
            .sort_by(|a, b| js::cmp_utf16(&a.name, &b.name));
        for v in [&mut self.reexports, &mut self.moved_reexports] {
            v.sort_by(|a, b| js::cmp_utf16(&a.at, &b.at).then(js::cmp_utf16(&a.name, &b.name)));
        }
        self.changed_reexports
            .sort_by(|a, b| js::cmp_utf16(&a.at, &b.at).then(js::cmp_utf16(&a.name, &b.name)));
        for v in [&mut self.entries, &mut self.still, &mut self.moved_entries] {
            v.sort_by(|a, b| js::cmp_utf16(&a.detail, &b.detail).then(js::cmp_utf16(&a.at, &b.at)));
        }
        for v in [&mut self.effects, &mut self.moved_effects] {
            v.sort_by(|a, b| js::cmp_utf16(&a.at, &b.at).then(js::cmp_utf16(&a.effect, &b.effect)));
        }
        self.unknown.sort_by(|a, b| {
            js::cmp_utf16(&a.target, &b.target).then(js::cmp_utf16(&a.why, &b.why))
        });
    }

    /// The section of the text report.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.nothing_lost() && self.unread == 0 {
            out.push("none found".to_string());
        } else if self.nothing_lost() {
            out.push(format!(
                "nothing found in what was read; whether {} changed file(s) that were not read lost names is not known",
                self.unread
            ));
        }
        group(&mut out, "exported symbols lost", &self.symbols, |x| {
            let who = if x.kind == "name" {
                "file(s)"
            } else {
                "symbol(s) in other files"
            };
            let used = match x.users {
                Some(n) if n > 0 => format!(", used by {n} {who} at base"),
                _ => String::new(),
            };
            format!("{} {} [{}] {}{used}", x.at, x.target, x.kind, x.what)
        });
        group(&mut out, "re-exports lost", &self.reexports, |x| {
            format!(
                "{} {} of {}; users through it are not known",
                x.at, x.name, x.of
            )
        });
        group(
            &mut out,
            "re-exports changed",
            &self.changed_reexports,
            |x| {
                format!(
                    "{} {} was {}, is now {}; users through it are not known",
                    x.at, x.name, x.before, x.after
                )
            },
        );
        group(&mut out, "entry points lost", &self.entries, |x| {
            format!("{} {} {}, handler {}", x.at, x.kind, x.detail, x.target)
        });
        group(&mut out, "effects lost", &self.effects, |x| {
            let still = x.now.as_ref().map_or(String::new(), |n| {
                format!("; the same effect is still in {n}")
            });
            format!("{} {}, was in {}{still}", x.at, x.effect, x.target)
        });
        group(&mut out, "still registered elsewhere", &self.still, |x| {
            format!(
                "{} {} {}, still at {}",
                x.at,
                x.kind,
                x.detail,
                x.to.as_deref().unwrap_or("?")
            )
        });
        let moved = self.moved_symbols.len()
            + self.moved_reexports.len()
            + self.moved_entries.len()
            + self.moved_effects.len();
        if moved > 0 {
            out.push(format!("moved: {moved}"));
            let mut all: Vec<String> = Vec::new();
            all.extend(self.moved_symbols.iter().map(|x| {
                format!(
                    "  {} [{}] {} -> {}; {}",
                    x.name, x.kind, x.from, x.to, x.how
                )
            }));
            let to = |t: &Option<String>| t.clone().unwrap_or_else(|| "?".into());
            all.extend(
                self.moved_reexports
                    .iter()
                    .map(|x| format!("  re-export {} {} -> {}", x.name, x.at, to(&x.to))),
            );
            all.extend(
                self.moved_entries
                    .iter()
                    .map(|x| format!("  {} {} {} -> {}", x.kind, x.detail, x.at, to(&x.to))),
            );
            all.extend(
                self.moved_effects
                    .iter()
                    .map(|x| format!("  {}: was in {}, now in {}", x.effect, x.target, to(&x.now))),
            );
            let n = all.len();
            out.extend(all.into_iter().take(SHOWN));
            if n > SHOWN {
                out.push(format!("  and {} more (--json lists all)", n - SHOWN));
            }
        }
        group(&mut out, "not known", &self.unknown, |x| {
            format!("{} {}: {}", x.at, x.target, x.why)
        });
        if !self.outside.is_empty() {
            out.push(format!(
                "outside the index: {} changed file(s), not read",
                self.outside.len()
            ));
        }
        if self.not_exported + self.in_tests > 0 {
            out.push(format!(
                "also removed, not listed: {} not exported, {} in tests",
                self.not_exported, self.in_tests
            ));
        }
        out.push(format!(
            "size: production +{} -{}, tests +{} -{}, other files +{} -{}{}",
            self.production.added,
            self.production.removed,
            self.tests.added,
            self.tests.removed,
            self.other.added,
            self.other.removed,
            if self.renamed > 0 {
                format!(
                    " ({} renamed file(s) count as removed and added)",
                    self.renamed
                )
            } else {
                String::new()
            }
        ));
        out.push(format!("not checked: {}", NOT_CHECKED.join("; ")));
        out
    }

    pub fn to_js(&self) -> Value {
        let entry = |x: &LostEntry| {
            vec![
                ("kind", s(&x.kind)),
                ("detail", s(&x.detail)),
                ("target", s(&x.target)),
                ("at", s(&x.at)),
                ("to", or_null(&x.to)),
            ]
        };
        let effect = |x: &LostEffect| {
            vec![
                ("effect", s(&x.effect)),
                ("target", s(&x.target)),
                ("at", s(&x.at)),
                ("now", or_null(&x.now)),
            ]
        };
        let reexport = |x: &LostReexport| {
            vec![
                ("name", s(&x.name)),
                ("at", s(&x.at)),
                ("of", s(&x.of)),
                ("to", or_null(&x.to)),
            ]
        };
        let size = |l: &Lines| {
            obj(vec![
                ("added", Value::Number(l.added as f64)),
                ("removed", Value::Number(l.removed as f64)),
            ])
        };
        obj(vec![
            (
                "exportedSymbols",
                list(&self.symbols, |x| {
                    vec![
                        ("target", s(&x.target)),
                        ("kind", s(&x.kind)),
                        ("at", s(&x.at)),
                        ("what", s(&x.what)),
                        (
                            "users",
                            x.users.map_or(Value::Null, |n| Value::Number(n as f64)),
                        ),
                    ]
                }),
            ),
            ("reexports", list(&self.reexports, reexport)),
            (
                "changedReexports",
                list(&self.changed_reexports, |x| {
                    vec![
                        ("name", s(&x.name)),
                        ("at", s(&x.at)),
                        ("before", s(&x.before)),
                        ("after", s(&x.after)),
                    ]
                }),
            ),
            ("entryPoints", list(&self.entries, entry)),
            ("effects", list(&self.effects, effect)),
            ("still", list(&self.still, entry)),
            (
                "moved",
                obj(vec![
                    (
                        "symbols",
                        list(&self.moved_symbols, |x| {
                            vec![
                                ("name", s(&x.name)),
                                ("kind", s(&x.kind)),
                                ("from", s(&x.from)),
                                ("to", s(&x.to)),
                                ("oldPathKeepsIt", x.kept.map_or(Value::Null, Value::Bool)),
                                ("how", s(&x.how)),
                            ]
                        }),
                    ),
                    ("reexports", list(&self.moved_reexports, reexport)),
                    ("entryPoints", list(&self.moved_entries, entry)),
                    ("effects", list(&self.moved_effects, effect)),
                ]),
            ),
            (
                "unknown",
                list(&self.unknown, |x| {
                    vec![
                        ("target", s(&x.target)),
                        ("at", s(&x.at)),
                        ("why", s(&x.why)),
                    ]
                }),
            ),
            (
                "counts",
                obj(vec![
                    ("notExported", Value::Number(self.not_exported as f64)),
                    ("inTests", Value::Number(self.in_tests as f64)),
                    ("unread", Value::Number(self.unread as f64)),
                ]),
            ),
            (
                "outsideIndex",
                obj(vec![
                    ("count", Value::Number(self.outside.len() as f64)),
                    (
                        "files",
                        Value::Array(self.outside.iter().map(|f| s(f)).collect()),
                    ),
                ]),
            ),
            (
                "size",
                obj(vec![
                    ("production", size(&self.production)),
                    ("tests", size(&self.tests)),
                    ("other", size(&self.other)),
                    ("renamedFiles", Value::Number(self.renamed as f64)),
                ]),
            ),
            (
                "notChecked",
                Value::Array(NOT_CHECKED.iter().map(|x| s(x)).collect()),
            ),
        ])
    }
}

/// How the Go toolchain builds a file: its directory and package, and the conditions of the build; None when the text
/// names no package.
pub fn go_build(file: &str, lines: &[String]) -> Option<((String, String), String)> {
    const SYSTEMS: &[&str] = &[
        "aix",
        "android",
        "darwin",
        "dragonfly",
        "freebsd",
        "hurd",
        "illumos",
        "ios",
        "js",
        "linux",
        "nacl",
        "netbsd",
        "openbsd",
        "plan9",
        "solaris",
        "wasip1",
        "windows",
        "zos",
        "386",
        "amd64",
        "arm",
        "arm64",
        "loong64",
        "mips",
        "mips64",
        "mips64le",
        "mipsle",
        "ppc64",
        "ppc64le",
        "riscv64",
        "s390x",
        "wasm",
    ];
    let (dir, base) = file.rsplit_once('/').unwrap_or(("", file));
    let mut when: Vec<String> = Vec::new();
    let stem = base.trim_end_matches(".go").trim_end_matches("_test");
    when.extend(
        stem.split('_')
            .skip(1)
            .filter(|p| SYSTEMS.contains(p))
            .map(str::to_string),
    );
    let mut package = None;
    for l in lines {
        let t = l.trim();
        if package.is_none() && (t.starts_with("//go:build") || t.starts_with("// +build")) {
            when.push(t.to_string());
        } else if package.is_none() && t.starts_with("package ") {
            package = t.split_whitespace().nth(1).map(str::to_string);
        } else if t == "import \"C\"" {
            when.push("cgo".into());
        }
    }
    Some(((dir.to_string(), package?), when.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_go_file_is_built_under_its_conditions() {
        let of = |file: &str, text: &str| {
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            go_build(file, &lines).unwrap()
        };
        let plain = of("g/a.go", "package g\n");
        assert_eq!(plain, of("g/linux.go", "// a file\npackage g // x\n"));
        assert_ne!(plain.1, of("g/a_linux.go", "package g\n").1);
        assert_ne!(plain.1, of("g/a.go", "//go:build linux\n\npackage g\n").1);
        assert_ne!(plain.1, of("g/a.go", "package g\n\nimport \"C\"\n").1);
        assert_ne!(plain.0, of("h/a.go", "package g\n").0);
        assert_ne!(plain.0, of("g/a.go", "package h\n").0);
    }
}
