# i-replay: failure identity, shrinking, replay artifacts and finding fingerprints

## Generated tests (extends a-testing)
- A run of a seed returns `Outcome` (crates/skim/src/testgen.rs):
  - `Fail(Failure { identity, step, detail })` or `Pass { checks }`.
  - The identity is the check that failed:
    - incremental: `stale-reader`, `differs-from-fresh`, `search-differs-from-fresh`, `reindex-wrote`, `generation-mismatch`, `index-failed`, `failed-run-changed-index`, `disturbed-run-ended-badly`;
    - watcher: `stale-refresh`, `change-not-found-in-bound`, `failed-refresh-not-retried`, `no-good-last-refresh`.
  - `invalid-actions` marks a kept list that cannot be run, e.g. a rename of a file whose creation was dropped.
- Shrinking (`shrink`) is delta debugging over the action indices. It removes chunks while the run still fails with the same identity, so a different failure (including `invalid-actions`) is never kept. It runs at most 400 times; a cut-short result still fails the same way and is marked `bounded`.
- Replay artifact (`Replay`, crate::artifact):
  - Text: `skim-replay 1`, then `test`, `seed`, `actions` (how many the seed generates), `keep` (increasing indices), `identity`, `shrunk` (complete|bounded), then a `sha256` line over the rest.
  - It holds no message, dump or file content.
  - At most 16 KiB; read with a bounded read.
  - Saved under `target/skim-replays/<test>-<seed>.replay`, or `SKIM_REPLAY_DIR`.
- `SKIM_REPLAY=<file> cargo test ...` runs only the kept actions of that seed.
  - Refused, by panic:
    - an oversized, cut, edited, foreign or other-test artifact;
    - keep out of range or unordered;
    - a seed that now generates another number of actions (the generator changed, so the indices would name other actions).
  - Results: `Reproduced` (same identity), `Different` (another identity), `Inconclusive` (no check ran) and `NotReproduced` (every check passed, the only passing result).

## Static findings (`skim reproduce`, crates/skim/src/rules/reproduce.rs)
- `skim reproduce <id-prefix> [--out path]` writes a `skim-finding 1` artifact (at most 64 KiB) to `.skim/findings/<id12>.finding`. The fingerprint holds:
  - the skim version, finding id, rule and location;
  - sha256 of [rule, message, evidence];
  - git HEAD (or `none`);
  - sha256 of .skim-rules.yaml and skim.workspace.yaml;
  - sha256 of each file the finding rests on: its own file and every indexed file its evidence names (path, target or symbol id), at most 64, with the rest counted as `unread`.
  - No source text, message or secret value is kept: a secret finding's file stores only its hash.
- `skim reproduce --verify <path>` runs the static checks (indexing first, like every read command) and executes nothing of the target.
  - Verdicts:
    - `reproduced` (same id and evidence hash, exit 0);
    - `different` (same id with other evidence, or another finding of the rule in the file, exit 1);
    - `gone` (exit 1);
    - `inconclusive` (the file is no longer analyzed, i.e. removed or excluded, exit 1).
  - Drift lists a revision change, a config change and each fingerprinted source changed, added or removed.
  - A corrupted, cut, oversized or foreign artifact is a target error (exit 2).
- CLI only: it writes a file, like triage. MCP keeps ten tools.

## Evidence (2026-12-19)
Planted defects ran in a disposable copy (target/arch/full/i-planted.sh) with artifacts in target/arch/full/evidence/i-replay/:
- no ctime check: seed 1 fails `stale-reader` at action 9 and shrinks to actions [7, 8, 9] of 25 in 18 runs. The replay is `Reproduced` on the planted copy and passes on the fixed copy.
- no wake on a rescan: seed 1 fails `change-not-found-in-bound` and shrinks to [3, 4] of 15 in 17 runs. The replay is `Reproduced` planted and passes fixed.
- generator changed (STEPS 24 to 25): the replay is refused with "now generates 26 actions, not 25".
