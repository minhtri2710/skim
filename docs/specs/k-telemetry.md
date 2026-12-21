# K. Telemetry (opt-in, local)

## Contract

- **Owner**: `crates/skim/src/telemetry.rs`. It writes to `<XDG_STATE_HOME or ~/.local/state>/skim/`:
  - `consent`: a `skim-telemetry-consent 1` artifact with a random 128-bit id and the time consent was given;
  - `telemetry.db`: one table, `events`, with SQLite `user_version` 1.
- **Consent**:
  - `skim telemetry on` writes the consent file and `off` removes it.
  - Until `on`, nothing is made and no file is read except a stat of the consent file.
  - A project cannot grant consent. The command is CLI only, with no MCP tool. Nothing is read from the repository.
  - A state directory inside the analyzed root, such as one an `.envrc` points into the repo, is refused by `on` and ignored when recording. Paths are compared after symlinks are resolved.
  - A consent file that is a symlink, or not a valid artifact, is an error, so nothing is recorded.
- **Row** (CHECK constraints enforce the allowlist):

  | Column | Content |
  | --- | --- |
  | `ts` | Time of the call. |
  | `surface` | `cli` or `mcp`. |
  | `command` | A CLI command name or MCP tool name from the fixed lists, else `other`. At most 32 characters, from `[a-z0-9_]`. |
  | `outcome` | `ok`, `usage`, `target` or `error`. |
  | `exit` | Exit code. |
  | `duration_ms` | How long the call took. |
  | `tokens` | Token estimate of stdout or of the MCP text. |
  | `repo` | First 16 hex characters of sha256("skim-telemetry", id, real root). |
  | `version` | skim version. |

  No row holds arguments, paths, queries, source, messages or secrets.
- **Retention**: rows older than 30 days (`ts < now - 30 days`) are deleted on every write and every `status`.
- **Commands**:
  - `status` (the default) shows the state, the directory, totals per command and the latest 10 rows.
  - `clear` deletes the database files.
  - `off` keeps the records.
- **Failure**: busy_timeout is 50 ms. A locked, damaged or foreign-schema database makes `record` return Err, which the CLI and MCP drop, so output and exit code stay the same. `status` reports the error (exit 1), and `clear` recovers.
- **Network**: none. The module opens no socket.

## Tests

- `telemetry::tests` (5) use a synthetic clock (`now` is a parameter).
  - Nothing is made without consent.
  - Retention boundaries: exactly 30 days is kept, 1 ms more is deleted, and status deletes expired rows.
  - clear and off.
  - The allowlist: an unknown command is stored as `other`, the pseudonym does not hold the path, and modes are 0700/0600.
  - A locked database fails in under 2 s and a damaged one is recovered by clear.
  - A directory inside the project, a consent copied into it, and a symlinked consent all grant nothing.
- `tests/telemetry.rs` (3) runs the binary.
  - When off, five commands and status make no directory.
  - When on, the same commands give byte-identical output and exit codes, MCP calls are recorded, and the totals are exact.
  - A canary name (symbol, file, query, failing target) and the project path appear in no file of the state directory.
  - After off, nothing is written; clear deletes the database.
  - A project cannot turn telemetry on, and a shipped consent is ignored.
  - A locked or damaged database changes no result.
