//! Test support: the reference's synthetic workspaces and fact fixtures (yp/factgen.ts of plan-mxm3cbse).
use std::path::Path;
use std::process::Command;

use skim_core::js::Value;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == ".skim" {
            continue;
        }
        let t = e.file_type().unwrap();
        if t.is_dir() {
            copy_dir(&e.path(), &to.join(&name));
        } else if t.is_file() {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

/// A scenario's workspace in a fresh git repository: the copied repository directory ("copy"), then its files.
pub struct Scenario {
    pub dir: String,
    tmp: std::path::PathBuf,
}

impl Scenario {
    pub fn create(sc: &Value, tag: &str) -> Scenario {
        let o = sc.as_object().unwrap();
        let name = o.get("name").unwrap().as_str().unwrap();
        let tmp = std::env::temp_dir().join(format!("skim-{tag}-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        if let Some(c) = o.get("copy").and_then(Value::as_str) {
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            copy_dir(&repo.join(c), &tmp);
        }
        let dir = std::fs::canonicalize(&tmp)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if let Some(files) = o.get("files").and_then(Value::as_object) {
            for (p, c) in files.iter() {
                let path = Path::new(&dir).join(&p);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, c.as_str().unwrap()).unwrap();
            }
        }
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        Scenario { dir, tmp }
    }
}

impl Drop for Scenario {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

/// Field-level differences of two lists of fact objects, keyed by position.
pub fn diff_lists(label: &str, got: &[Value], want: &[Value], out: &mut Vec<String>) {
    if got.len() != want.len() {
        out.push(format!("{label}: {} items, want {}", got.len(), want.len()));
    }
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        if g != w {
            let (go, wo) = (g.as_object().unwrap(), w.as_object().unwrap());
            let mut fields = Vec::new();
            for k in wo.keys() {
                if go.get(&k) != wo.get(&k) {
                    fields.push(format!(
                        "{k}: got {} want {}",
                        go.get(&k).map_or("-".into(), Value::to_json),
                        wo.get(&k).unwrap().to_json()
                    ));
                }
            }
            for k in go.keys() {
                if !wo.contains_key(&k) {
                    fields.push(format!("{k}: extra"));
                }
            }
            out.push(format!(
                "{label}[{i}] {}\n    {}",
                w.as_object()
                    .unwrap()
                    .get("id")
                    .or_else(|| wo.get("toId"))
                    .or_else(|| wo.get("symbolId"))
                    .map_or(String::new(), Value::to_json),
                fields.join("\n    ")
            ));
        }
    }
    if got.len() > want.len() {
        for g in &got[want.len()..] {
            out.push(format!("{label} extra {}", g.to_json()));
        }
    } else {
        for w in &want[got.len()..] {
            out.push(format!("{label} missing {}", w.to_json()));
        }
    }
}

/// The approved TypeScript 7 printer deltas a printed type may differ by from TypeScript 5's (plan-mxm3cbse delta
/// terms): "package-path" when only import("...") specifiers differ and each names the same package (TS5 prints the
/// node_modules path, TS7 the package), "union-order" when the members of some union are printed in another order
/// (with package paths equated as above). None for any other difference.
pub fn printer_delta(got: &str, want: &str) -> Option<&'static str> {
    let (gs, gt) = specifiers(got);
    let (ws, wt) = specifiers(want);
    let same_packages = gs.len() == ws.len()
        && gs
            .iter()
            .zip(&ws)
            .all(|(g, w)| g == w || same_package(g, w));
    if !same_packages {
        return None;
    }
    if gt == wt {
        return Some("package-path");
    }
    (canon(&gt) == canon(&wt)).then_some("union-order")
}

/// The import("...") specifiers of a printed type, and the text with each replaced by import(M).
fn specifiers(text: &str) -> (Vec<String>, String) {
    let mut specs = Vec::new();
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("import(\"") {
        out.push_str(&rest[..i]);
        rest = &rest[i + 8..];
        let j = rest.find('"').unwrap_or(rest.len());
        specs.push(rest[..j].to_string());
        out.push_str("import(M");
        rest = &rest[(j + 1).min(rest.len())..];
    }
    out.push_str(rest);
    (specs, out)
}

/// TS5's "node_modules/<pkg>/<file>" and TS7's "<pkg>[/<subpath>]" name the same package.
fn same_package(got: &str, want: &str) -> bool {
    let Some(i) = want.rfind("node_modules/") else {
        return false;
    };
    let rest = &want[i + 13..];
    let segs: Vec<&str> = rest.split('/').collect();
    let pkg = if segs[0] == "@types" {
        let n = segs.get(1).copied().unwrap_or("");
        if n.contains("__") {
            format!("@{}", n.replacen("__", "/", 1))
        } else {
            n.to_string()
        }
    } else if segs[0].starts_with('@') {
        format!("{}/{}", segs[0], segs.get(1).copied().unwrap_or(""))
    } else {
        segs[0].to_string()
    };
    got == pkg || got.strip_prefix(&pkg).is_some_and(|r| r.starts_with('/'))
}

/// A printed type with the members of every union sorted (strings skipped as single tokens).
fn canon(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0;
    canon_level(&chars, &mut pos, None)
}

fn canon_level(c: &[char], pos: &mut usize, close: Option<char>) -> String {
    let mut segs: Vec<Vec<String>> = vec![vec![String::new()]];
    while *pos < c.len() {
        let ch = c[*pos];
        if Some(ch) == close {
            break;
        }
        *pos += 1;
        let cur = segs.last_mut().unwrap();
        match ch {
            '(' | '{' | '[' | '<' => {
                let end = match ch {
                    '(' => ')',
                    '{' => '}',
                    '[' => ']',
                    _ => '>',
                };
                let inner = canon_level(c, pos, Some(end));
                *pos += 1;
                cur.last_mut()
                    .unwrap()
                    .push_str(&format!("{ch}{inner}{end}"));
            }
            '"' | '\'' => {
                let mut s = String::from(ch);
                while *pos < c.len() {
                    let x = c[*pos];
                    *pos += 1;
                    s.push(x);
                    if x == '\\' && *pos < c.len() {
                        s.push(c[*pos]);
                        *pos += 1;
                    } else if x == ch {
                        break;
                    }
                }
                cur.last_mut().unwrap().push_str(&s);
            }
            '|' => cur.push(String::new()),
            ';' | ',' => {
                segs.push(vec![String::new()]);
                segs.last_mut().unwrap()[0].push(ch);
            }
            _ => cur.last_mut().unwrap().push(ch),
        }
    }
    segs.into_iter()
        .map(|mut members| {
            let lead = if members[0].starts_with([';', ',']) {
                members[0].remove(0).to_string()
            } else {
                String::new()
            };
            let mut m: Vec<String> = members.into_iter().map(|s| s.trim().to_string()).collect();
            m.sort();
            format!("{lead}{}", m.join("|"))
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Like diff_lists, for symbol facts: a signature that differs only by an approved printer delta is counted under
/// its class instead of reported.
pub fn diff_symbols(
    label: &str,
    got: &[Value],
    want: &[Value],
    deltas: &mut std::collections::BTreeMap<&'static str, usize>,
    out: &mut Vec<String>,
) {
    let mut got = got.to_vec();
    for (g, w) in got.iter_mut().zip(want) {
        let (Some(go), Some(wo)) = (g.as_object(), w.as_object()) else {
            continue;
        };
        let (Some(gs), Some(ws)) = (
            go.get("signature").and_then(Value::as_str),
            wo.get("signature").and_then(Value::as_str),
        ) else {
            continue;
        };
        if gs != ws
            && let Some(class) = printer_delta(gs, ws)
        {
            *deltas.entry(class).or_default() += 1;
            let mut o = go.clone();
            o.insert("signature".into(), Value::String(ws.to_string()));
            *g = Value::Object(o);
        }
    }
    diff_lists(label, &got, want, out);
}
