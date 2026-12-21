# e-change-radar: skim radar change

## Contract
- `skim radar change [--base ref] [--head ref] [--scope dir] [--system1 p [--dry-run] [--max-*]]`.
  - Base defaults to the merge-base with origin/main or main, else HEAD~1; head defaults to the working tree (untracked files included).
  - It is offline and read-only without `--system1`. Exit 0, or 1 when a System-1 request failed; usage errors exit 2.
  - MCP is unchanged: ten tools, none calls a model.
- Output: one section per check with candidates, then expected ones, then omissions. Each candidate has:
  - `check`, `target` (symbol, file or line) and `subject` (the claim);
  - `facts`: the static measurements it rests on (implementations, call sites, patched call sites, from/to version...);
  - `evidence`: lines of the change (`file:line text` in head, `was file:line text` in base);
  - `context`: the declared project stage and the target's blast radius (exported, dependents, entry points, tests);
  - `uncertainty`, `expected` and, with consent, `decision`.
- Candidates are hypotheses for a review: no finding, gate or exit code uses them.

## Owner
- `review/change_radar.rs` owns the eight checks. Its input is the existing change analysis (`review::change::analyze_change`, which now keeps the base and head indexes on `Change`), the renames, and `.skim-rules.yaml` `radar.change`.
- `blast::git` owns git reads: `diff` (plumbing `diff-tree`/`diff-index`, now with the text of added and removed lines), `renames` (`-M`), `commits` (bounded `log`).
- `git.rs` owns hardening for every git skim runs (below).
- `ops::radar_change` builds the packet; `decide::ask::judge_changes` asks System-1 through the c-decisions item machinery.

## Checks
| Check | Static evidence | Justified negative |
| --- | --- | --- |
| `change_shape` | 2+ changed callers of one unchanged symbol gain a condition within 5 lines before / 3 after their call | the callee changes too |
| `unneeded_compat_shim` | an exported symbol leaves a file that stays and re-exports it from its new home; a newly added deprecation marker | the old file is deleted |
| `gratuitous_schema_version_bump` | a `*schema/format/db/...*_version` or `user_version` constant raised | an indexed table, a migration/schema/SQL/proto file or DDL in the same file changed |
| `half_migrated_intermediate_state` | a new `xV2`/`newX`/`x_next` beside an `x` that stays (old/new caller counts) | the old one is removed |
| `accommodation_layer_workaround` | changed callers stop calling an unchanged symbol and call a new one that calls it | the wrapped symbol changes too |
| `unchosen_guarantee_bloat` | new symbols named for retry, cache, queue, idempotency, lock, circuit breaker or rate limit | the guarantee is listed in `radar.change.guarantees` |
| `over_abstraction_ceremony` | a new trait/interface/protocol/abstract class with at most one implementation (test doubles counted apart); a new factory with one product | two implementations |
| `silent_fallback_or_swallowed_error` | added lines with an empty catch, `except: pass`, `Err(_) => ...`, `let _ =`, `.ok();`, or a catch whose next line returns a default | the handler rethrows or reports |

- Renamed files (`-M`) are compared under their new path, so a move is neither added nor removed.
- Test files are not judged but count as implementations; unindexed files are only paths. Both are omissions.
- At most 50 candidates per check, the rest counted.

## Project context
`.skim-rules.yaml`:
```yaml
radar:
  change:
    stage: prelaunch        # or published; unset = unknown, said in a caveat
    guarantees: [retry]     # retry, cache, queue, idempotency, lock, circuit-breaker, rate-limit
    expected:
      - check: silent_fallback_or_swallowed_error
        target: '^src/schema\.ts:read$'
        note: a corrupt record reads as zero by contract
```
- `prelaunch`: compatibility paths serve no released consumer, so that uncertainty is dropped; `published` or unset keeps it.
- Invalid values fail closed (usage error naming the key).

## History and git safety
- Coverage is the net change base..head, not per commit: candidates come from one diff of the two endpoints and their two indexes. A state introduced and removed inside the range (a shim added in one commit and deleted in a later one) is not seen, and a revert hides its original. Commit subjects (at most 20 newest, with the total count) are context for a reader, not analyzed. To review each commit, run `radar change --base <c>~1 --head <c>` per commit.
- Bounded: one diff, one rename listing, `rev-list --count` and one `log -n20` per run; no blame. Refs are passed after `--end-of-options`, so an option-like ref is a revision name.
- Every git process (`git.rs` seam, which now also serves workspace discovery):
  - diffs use plumbing, which never refreshes the repository index (porcelain `git diff` rewrote it even with `GIT_OPTIONAL_LOCKS=0` in `evidence/gitprobe7.txt`, so that variable is not set);
  - `core.fsmonitor=false`, `core.hooksPath=/dev/null`, `diff.external=`, `log.showSignature=false`;
  - every `filter.<driver>` and `diff.<driver>` the configuration defines (all scopes, includes) gets its clean, smudge, process, textconv and command emptied and `required=false`;
  - the overrides travel as `GIT_CONFIG_COUNT` entries, which name a driver with `=` (`-c` cannot: `evidence/gitprobe4.txt`).
- Constraint: `index_revision` still materializes revisions with `checkout-index`; with the drivers emptied no smudge runs.

## System-1 (opt-in)
- Each candidate not marked expected becomes one item: check, claim, facts, context, uncertainty and the change's lines; with a working-tree head also the member's source, and its files must be unchanged when the answer arrives.
- Seven checks ask a predicate (P(real) = a real design problem); `over_abstraction_ceremony` asks a choice (`unnecessary`, `justified_by_existing_variation`, `justified_as_test_seam`), and P(real) is P(unnecessary).
- Jev's wire on record is one predicate named `real`: the choice is skipped for Jev, the predicates go one per request.
- Redaction, env-file refusal, caps, dry run, batching (16), per-item cache (`change:<check>:<target>:<subject>`) and per-request failure come from c-decisions.
