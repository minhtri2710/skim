//! What a lockfile records of the packages it locks, read as text (no install needed): the executables each package
//! provides and the packages each requires its dependent to install itself (peer dependencies). bun.lock and
//! package-lock.json are read; other lockfiles give nothing.

use std::collections::{HashMap, HashSet};

use super::config_ast::parse_jsonc;
use skim_core::js::Value;

#[derive(Debug, Default, Clone)]
pub struct Locked {
    /// Package name -> names of the executables it provides.
    pub bins: HashMap<String, Vec<String>>,
    /// Packages some locked package lists in peerDependencies.
    pub peers: HashSet<String>,
}

fn keys(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Object(o)) => o.iter().map(|(k, _)| k.clone()).collect(),
        _ => Vec::new(),
    }
}

fn record(out: &mut Locked, name: &str, meta: &skim_core::js::Object) {
    out.peers.extend(keys(meta.get("peerDependencies")));
    let bins = match meta.get("bin") {
        Some(Value::Object(o)) => o.iter().map(|(k, _)| k.clone()).collect(),
        Some(Value::String(_)) => vec![name.rsplit('/').next().unwrap_or(name).to_string()],
        _ => return,
    };
    out.bins.insert(name.to_string(), bins);
}

/// The package a bun.lock key like "pkg@1.0.0" or "@scope/pkg@1.0.0" names.
fn bun_name(spec: &str) -> &str {
    match spec[1..].rfind('@') {
        Some(i) => &spec[..=i],
        None => spec,
    }
}

pub fn read(file: &str, text: &str) -> Locked {
    let mut out = Locked::default();
    let name = file.rsplit('/').next().unwrap_or(file);
    let Some(Value::Object(root)) = parse_jsonc(file, text) else {
        return out;
    };
    let Some(Value::Object(packages)) = root.get("packages") else {
        return out;
    };
    for (key, entry) in packages.iter() {
        match (name, entry) {
            // bun.lock: "key": ["name@version", registry, { metadata }, integrity]
            ("bun.lock", Value::Array(a)) => {
                if let (Some(Value::String(spec)), Some(Value::Object(meta))) =
                    (a.first(), a.get(2))
                    && !spec.is_empty()
                {
                    record(&mut out, bun_name(spec), meta);
                }
            }
            // package-lock.json: "node_modules/a/node_modules/name": { metadata }
            ("package-lock.json", Value::Object(meta)) => {
                if let Some((_, pkg)) = key.rsplit_once("node_modules/") {
                    record(&mut out, pkg, meta);
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bun_and_npm_lockfiles_give_bins_and_peers() {
        let bun = r#"{ "lockfileVersion": 1, "packages": {
          "typescript": ["typescript@7.0.2", "", { "bin": { "tsc": "bin/tsc", "tsserver": "bin/tsserver" } }, "sha"],
          "@scope/ui": ["@scope/ui@1.0.0", "", { "peerDependencies": { "react": "^19", "@scope/theme": "*" } }, "sha"],
          "cli": ["cli@2.0.0", "", { "bin": "bin/cli.js", },  "sha"],
          "plain": ["plain@1.0.0", "", {}, "sha"],
        } }"#;
        let l = read("bun.lock", bun);
        assert_eq!(l.bins["typescript"], ["tsc", "tsserver"]);
        assert_eq!(l.bins["cli"], ["cli"]);
        assert!(!l.bins.contains_key("plain"));
        assert!(l.peers.contains("react") && l.peers.contains("@scope/theme"));
        assert!(!l.peers.contains("typescript"));
        let npm = r#"{ "packages": { "": { "peerDependencies": { "root-peer": "1" } },
          "node_modules/a/node_modules/@s/tool": { "bin": { "tool": "x.js" }, "peerDependencies": { "dep": "1" } } } }"#;
        let l = read("package-lock.json", npm);
        assert_eq!(l.bins["@s/tool"], ["tool"]);
        assert!(l.peers.contains("dep"));
        assert!(read("yarn.lock", "x").bins.is_empty());
    }
}
