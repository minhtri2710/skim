# f-targets-help: one target resolver, per-command help

## Contract
- One resolver for every command and MCP tool: `slice::target::resolve_target`.
  - Callers: context, refs, slice, query callers/callees/path, compare, show (symbol parts), graph --focus, map --focus, ask; MCP skim_context, skim_refs, skim_slice, skim_trace, skim_show.
  - skim_explore keeps its own reading: for a name shared by several symbols it lists them, and a single match resolves.
- Canonical forms are unchanged and round-trip: `<relpath>:<qualifiedName>` (overloads carry `@<line>`, e.g. `Calc.add@8`), `<relpath>:<line>` and `<relpath>:<start>-<end>`. Relative paths with `./` and absolute paths map to logical paths.
- Short forms resolve only when exactly one symbol matches:
  - an indexed file resolves to its module;
  - a name or qualified name resolves when it is unique in the workspace (Unicode names included);
  - `<relpath>:<name>` resolves to the one symbol of that file with that name, or whose qualified name ends in `.<name>`.
- Ambiguity is never guessed. Several matches give exit 2 (in MCP an error result) with `"<what>" names N symbols, none is chosen: pass one of <target> (<kind>, lines a-b: <signature>), ...`:
  - at most 10 are listed, plus "N more not listed";
  - signatures are cut at 80 characters;
  - a qualified name of an overloaded member (`Calc.add`) lists each overload.
- If nothing matches, symbols that start with or contain the text are offered (up to 5); otherwise the syntax hint is shown. A path-like text names a file that is not indexed.
- MCP target fields now have `minLength` 1 (was 3), so short names are accepted; the descriptions name the short forms. There are still 10 tools.

## Help and error recovery
- `usage::command_help(cmd)` takes one command's lines from USAGE (all its forms, e.g. radar and radar change), plus the target syntax and the global options. `skim <cmd> --help` prints it and exits 0.
- A usage error prints the message and then only that command's help, instead of the whole manual.
- An unknown command prints "Did you mean" (edit distance at most 2), the command names, and how to get help. It exits 2, also with `--help`.
- The command list comes from USAGE (`usage::command_names`); the duplicate `COMMANDS` list in cli.rs was removed, so help and dispatch cannot drift.
- Bounded: every per-command help is under a third of USAGE (unit test); context help and a usage error are under a tenth of `--help` (integration test).

## Tests
- `tests/targets.rs`:
  - round-trip of canonical targets across context, query callers, refs and slice (Java overloads, Unicode, TS methods);
  - line inside an overload; short forms; absolute and `./` paths;
  - the exact overload and duplicate ambiguity errors in CLI and MCP; similar-name and not-indexed errors;
  - MCP trace, slice and show with short forms;
  - per-command help, bounded usage errors, unknown command.
- `usage.rs` unit test: 29 commands, each with its own bounded help.
- `tests/mcp.rs`: `minLength` 1; an unknown bare name is a target error.
