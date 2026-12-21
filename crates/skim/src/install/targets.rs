//! MCP configuration files of the supported agents (src/install/targets.ts).
//!   claude-code  .mcp.json, ~/.claude.json (mcpServers)
//!   cursor       .cursor/mcp.json, ~/.cursor/mcp.json (mcpServers)
//!   gemini       .gemini/settings.json, ~/.gemini/settings.json (mcpServers)
//!   codex        .codex/config.toml, $CODEX_HOME/config.toml (default ~/.codex) ([mcp_servers.skim])
//!   copilot      .mcp.json, $COPILOT_HOME/mcp-config.json (default ~/.copilot) (mcpServers)
//!   devin        .devin/mcp_config.json, ~/.config/devin/mcp_config.json (mcpServers)
//!   opencode     opencode.json(c), ~/.config/opencode/opencode.json(c) (mcp.servers)

use std::path::Path;

use crate::npath;
use skim_core::js::{Object, Value};

pub const TARGETS: &[&str] = &[
    "claude-code",
    "cursor",
    "gemini",
    "codex",
    "copilot",
    "devin",
    "opencode",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Project,
    Global,
}

#[derive(Clone)]
pub struct ConfigLocation {
    pub file: String,
    pub toml: bool,
    /// Key path of skim's entry: JSON members, or the TOML table name as one element.
    pub key: Vec<&'static str>,
    pub opencode: bool,
}

impl ConfigLocation {
    /// The server entry for a command line [command, ...args].
    pub fn entry(&self, command: &[String]) -> Value {
        let mut o = Object::new();
        if self.opencode {
            o.insert("type".into(), Value::str("local"));
            o.insert(
                "command".into(),
                Value::Array(command.iter().cloned().map(Value::String).collect()),
            );
        } else {
            o.insert("command".into(), Value::str(command[0].clone()));
            o.insert(
                "args".into(),
                Value::Array(command[1..].iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(o)
    }
}

fn home_dir() -> String {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::home_dir().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

fn env_or(name: &str, fallback: String) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or(fallback)
}

fn codex_home() -> String {
    env_or("CODEX_HOME", npath::join(&[&home_dir(), ".codex"]))
}

fn copilot_home() -> String {
    env_or("COPILOT_HOME", npath::join(&[&home_dir(), ".copilot"]))
}

/// Directories whose existence shows that an agent is used (project or global).
pub fn marker_dirs(target: &str, root: &str) -> Vec<String> {
    let home = home_dir();
    let j = |a: &str, b: &str| npath::join(&[a, b]);
    match target {
        "claude-code" => vec![j(root, ".claude"), j(&home, ".claude")],
        "cursor" => vec![j(root, ".cursor"), j(&home, ".cursor")],
        "gemini" => vec![j(root, ".gemini"), j(&home, ".gemini")],
        "codex" => vec![j(root, ".codex"), codex_home()],
        "copilot" => vec![copilot_home()],
        "devin" => vec![j(root, ".devin"), npath::join(&[&home, ".config", "devin"])],
        "opencode" => vec![
            j(root, ".opencode"),
            npath::join(&[&home, ".config", "opencode"]),
        ],
        _ => vec![],
    }
}

/// An existing opencode.jsonc next to the opencode.json path wins.
fn opencode_file(dir: &str) -> String {
    let jsonc = npath::join(&[dir, "opencode.jsonc"]);
    if Path::new(&jsonc).exists() {
        jsonc
    } else {
        npath::join(&[dir, "opencode.json"])
    }
}

pub fn location(target: &str, scope: Scope, root: &str) -> ConfigLocation {
    let home = home_dir();
    let g = scope == Scope::Global;
    let json = |file: String| ConfigLocation {
        file,
        toml: false,
        key: vec!["mcpServers", "skim"],
        opencode: false,
    };
    match target {
        "claude-code" => json(if g {
            npath::join(&[&home, ".claude.json"])
        } else {
            npath::join(&[root, ".mcp.json"])
        }),
        "cursor" => json(npath::join(&[
            if g { &home } else { root },
            ".cursor",
            "mcp.json",
        ])),
        "gemini" => json(npath::join(&[
            if g { &home } else { root },
            ".gemini",
            "settings.json",
        ])),
        "codex" => ConfigLocation {
            file: npath::join(&[
                &if g {
                    codex_home()
                } else {
                    npath::join(&[root, ".codex"])
                },
                "config.toml",
            ]),
            toml: true,
            key: vec!["mcp_servers.skim"],
            opencode: false,
        },
        "copilot" => json(if g {
            npath::join(&[&copilot_home(), "mcp-config.json"])
        } else {
            npath::join(&[root, ".mcp.json"])
        }),
        "devin" => json(if g {
            npath::join(&[&home, ".config", "devin", "mcp_config.json"])
        } else {
            npath::join(&[root, ".devin", "mcp_config.json"])
        }),
        "opencode" => ConfigLocation {
            file: opencode_file(&if g {
                npath::join(&[&home, ".config", "opencode"])
            } else {
                root.to_string()
            }),
            toml: false,
            key: vec!["mcp", "servers", "skim"],
            opencode: true,
        },
        other => unreachable!("unknown install target {other}"),
    }
}
