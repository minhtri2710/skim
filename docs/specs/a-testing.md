# a-testing: generated, replayable tests of the index and the watcher

## Invariants
- After every undisturbed index run, the incremental index equals a fresh index of the same tree. This covers facts, search tables, ranks and the generation. Running the index again changes nothing.
- A reader (`read_current`) never answers from an index that differs from a fresh one; it reports Stale instead.
- The stat cache trusts a file only when its size, mtime, ctime and inode all match, and its mtime is RACY_MS older than its last read. This catches a rewrite that restores the mtime and a rename that swaps files.
- A config that a tsconfig extends is an input. Inside the project it is an ambient file; outside it is hashed into the global salt.
- Watcher: a change wakes a refresh within the burst bound after its event (QUIET_MS, at most MAX_DELAY_MS). If its event is lost, the next interval finds it. A failed refresh is retried within min(interval, RETRY_MS).

## Mechanism
- `skim::testgen`: SplitMix64 `Gen`. `seeds(first, count)`: `SKIM_SEED=<n>` replays one seed; `SKIM_SEEDS=<count>` explores more seeds.
- `tests/incremental.rs` `generated`: random edits (body, signature, doc, effect, import, add, delete, rename, swap, restored mtime, extended tsconfig, rules) and index runs. Two sessions share one database file. Faults: a failing frontend, a competing writer committing mid-run, a save during extraction.
- `watch.rs`: the `Host` seam (clock and events). `System` is the real one. `tests::simulated` runs the loop on virtual time with event deliveries Event, Repeated, Lost, Rescan and Error, with no sleeps.

## Failure format
On failure the test prints `seed <n> action <k>: <identity> <what>`, the actions it was shrunk to and a `replay: SKIM_REPLAY=<file> cargo test ...` line. Shrinking, the replay artifact and the identities are specified in i-replay.md. The same seed gives the same actions.

## Checks and cost
- Default: 4 index seeds (about 30 s) and 24 watcher seeds (about 5 s). Deeper runs use `SKIM_SEEDS`.
- Mutation evidence: each of these is caught by a seed:
  - no ctime check;
  - no extended configs outside the project;
  - no retry after a failure;
  - no wake on a rescan;
  - no interval reconciliation.
- Known: `watch::tests::a_change_in_an_ignored_directory_is_found_by_reconciliation` uses real FSEvents. It is timing-dependent on the original code as well, and `simulated` covers its property deterministically.

## Database impact
`file_stats` gains `ctime_ms` and `ino`. An index built before this fails closed with "other columns" (schema v1, no migration). The rebuild is cache-only: remove only the reported index file `<root>/.skim/skim.db` and its `-wal` and `-shm` files, then re-run `skim index`. Every other file under `.skim` stays (lsp-cache.json, osv/, and the durable history and undo of K and L). The error message names the exact path. Decision verdicts cached in the index are lost and are only asked again with `--system1`.

## Residual timing risk
`watch::tests::a_change_in_an_ignored_directory_is_found_by_reconciliation` keeps its real FSEvents assertion that no event wakes a refresh. Under parallel load, a late FSEvents delivery of the setup writes can still wake one extra refresh. This happened in 1 of 3 `--lib` runs on the original code and in 1 of 2 full workspace runs here. The risk stays; the deterministic coverage is `simulated`.
