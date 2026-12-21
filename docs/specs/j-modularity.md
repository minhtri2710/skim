# J. Crates: pure core and host

## Graph

```diagram
╭──────────────────────────────╮
│ skim (bin + lib: host)       │
│ index, store, lang, extract, │
│ rules, nav, cli, mcp, watch… │
╰──────┬───────────────┬───────╯
       │               │
╭──────▼──────╮ ╭──────▼────────╮
│ skim-core   │ │ skim-grammars │
╰─────────────╯ ╰───────────────╯
```

- **skim-core**: computation only. It has no filesystem, process, network or database access, and no dependency on skim.
  - `js`: JS-compatible values and JSON.
  - `jsre`: JS regexes, with the `re!` macro.
  - `sort`: JS ordering, with the `keys!` macro.
  - `model`: index facts.
  - `merkle`: the file tree hash.
  - `yaml`: the YAML 1.2 parser and schema.
  - `output`: evidence packets and the markdown renderer.
  - The one host read is the process time zone, used by `js::date_to_string`, which renders JS `Date.toString`.
- **skim**: the host. It owns the file system, git, SQLite, the parsers' programs, LSP, HTTP, watch, CLI and MCP, and it uses core types directly with no re-export.
- There is still one binary (`crates/skim`), and `cargo install --path crates/skim` is unchanged.

## Why this seam

- A dependency scan of `crate::` paths found that these modules form a closed set: their only `crate::` references point at each other.
- Every other module depends on at least one of them.
- The seam moves ownership: the files moved as they were, and callers name `skim_core::…`.
- `yaml`'s parser surface goes from `pub(crate)` to `pub`, because its callers are in skim.
- The fixtures that the core tests read (`merkle.json`, `yaml-parse.json`) moved with the core.
- skim drops the dependencies that only the core used: base64, dragonbox_ecma, regress, saphyr-parser and sha2.

## Not split

These are not split into crates of their own:

- **Each feature.** Every feature module needs the store, the index or the session, so a feature crate would only add a cycle-free wrapper around skim.
- **Store/index.** They share the model and the session with rules and nav.
- **lang/extract.** They depend on config and workspace.
