# e-change-radar: skim radar change

## Contract
- `skim radar change [--base ref] [--head ref] [--scope dir] [--system1 p [--dry-run] [--max-*]]`.
  - Base defaults to the merge-base with origin/main or main, else HEAD~1; head defaults to the working tree (untracked files included).
  - It is offline and read-only without `--system1`. Exit 0, or 1 when a System-1 request failed; usage errors exit 2.
  - MCP is unchanged: ten tools, none calls a model.
- Output: one section per check with candidates, then expected ones, then omissions. Each candidate has:
  - `check`, `target` (symbol, file or line) and `subject` (the claim);
  - `facts`: the static measurements it rests on (implementations, resolved call sites, changed callers with a guard line, from/to version...);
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
| `change_shape` | 2+ changed callers of one unchanged symbol have an added line with a guard word within 5 lines before / 3 after their call (see Guard lines) | the callee changes too, or a function nested in it |
| `unneeded_compat_shim` | an exported symbol leaves a file that stays and re-exports it from its new home; a symbol newly marked deprecated; an added line that names a deprecation (see Deprecations) | the old file is deleted |
| `gratuitous_schema_version_bump` | a `*schema/format/db/...*_version` or `user_version` constant raised | an indexed table, a migration/schema/SQL/proto file or DDL in the same file changed |
| `half_migrated_intermediate_state` | a new `xV2`/`newX`/`x_next` beside an `x` that stays (callers of both, see Caller counts) | the old one is removed |
| `accommodation_layer_workaround` | changed callers stop calling an unchanged symbol and call a new one that calls it (direct callers left, see Caller counts) | the wrapped symbol changes too |
| `unchosen_guarantee_bloat` | new symbols named for retry, cache, queue, idempotency, lock, circuit breaker or rate limit | the guarantee is listed in `radar.change.guarantees` |
| `over_abstraction_ceremony` | a new trait/interface/protocol/abstract class with at most one implementation (test doubles counted apart); a new factory with one product | two implementations |
| `silent_fallback_or_swallowed_error` | added lines with an empty catch, `except: pass`, `Err(_) => ...`, `let _ =`, `.ok();`, or a catch whose next line returns a default | the handler rethrows or reports |

### Which symbol is which
- An id does not say it: the second symbol of a name in a file holds its line in its id, and a callback is named for its line. The symbols of all changed files, judged or not, are matched once between base and head, from the outside in, and every check and every call before and after the change uses that match.
- In this order, among the symbols of one name in one matched parent: the name occurs once on both sides (its kind may have changed); its name and kind occur once on both sides; several of one kind, signature and text, in order, when their number is equal; a signature no other of its kind and name had or has. Signatures are compared without the annotations and attributes before the declaration, and not at all where they may go on behind what was read: the index keeps 200 characters, and only the first line where the grammar names no body, so the rest is read from the changed files (n-loss-report.md, "Signatures"). Limit: where the parameters are not read, an overload that was marked or edited is not known: a Kotlin function over several lines, an annotation line included, with an expression body and no declared return type; a head over several lines in Elixir, of a function without a body in a Scala trait or a Dart class, or of a Lua function assigned to a field; a file whose text cannot be read.
- A symbol is held by the innermost one that its id names and whose lines enclose it. A method written outside its type (Go, Rust, C++) is held by its file under its full name, so it is the same when only the type moves. A symbol left without a match in its place is then looked for by its full name in the file: it may have kept it while what held it came, went or became another symbol. It is not matched across two holders of one name that are not each other's match.
- Callbacks match by equal text, and an edited one by its registration (the kinds and details of its entry points, for example GET /orders) when it alone in its parent holds it before and after. Where text and registration disagree they do not match. Limit: a route moved to another router object in the same parent counts as the same.
- When some of a name (or some callbacks) are left on both sides, they are not known: not added, removed, changed as a caller, unchanged or newly marked, and an omission counts them. Limit: in Python a comment on the first line of a body is part of the indexed signature. The heads read from the changed files leave it out, so an overload whose body and such a comment both changed is not known only where that text cannot be read.
- Matched symbols of one name in another relative order are each what they were, but the symbols around them count as changed. A shift alone changes nothing.

### Guard lines
- change_shape reads added lines as text, not as code. A guard word in a comment or a string counts, and so does a line that was only moved or indented, or a condition that guards something else. The candidate says that whether a line guards the call, and whether it is new, is not known.
- A symbol is unchanged when its own text, signature and decorator names are as in the base and no named function nested in it was added, changed or removed. Changes in tests and outside `--scope` count too. A declaration the index has no symbol of is not called unchanged in a changed file. Limit: outside TS/JS a changed argument of a decorator or attribute is not seen.

### Deprecations
- A marker (`@deprecated`, `@Deprecated`, `#[deprecated]`, `[Obsolete]`, `[[deprecated]]`) belongs to the declaration that follows the rest of its comment and other attributes, or to the one whose own attributes hold it. When the text shows none, the candidate says that what it marks could not be determined.
- A symbol the base already marks is not newly marked, also when it moved: a symbol of the same name, text and signature that is gone from another changed file, in a test or outside `--scope` too. A symbol the change adds with its marker is said to be added already marked. If the old text cannot be read, if two such symbols differ in their marker, or if only a symbol of that name with another text is gone, whether it was marked before is said to be unknown.
- A line of code that names a deprecation, a warning or only a string, says nothing about the function around it: the candidate says that the line was added there and that what it deprecates, if anything, is not known. The same line removed from the same function is a move; removed elsewhere, the candidate says that it may only have moved. Limit: a line at module level that is removed from one file and added in another is taken as moved and is not reported.
- Words in a comment that are no tag are not reported.

### Caller counts
- `resolved ...` facts count callers (or call sites, or consumer files) the index ties to the symbol: a lower bound, with test files always apart. A call matched by name only is not one of them. For TS/JS, a call the index stores for the function around the called parameter or returned method, or as a read of a getter, counts only where the caller has a reference to the symbol itself.
- `unresolved lines` (`half_migrated_intermediate_state`, `accommodation_layer_workaround`) counts the lines of the head revision that hold the name as a whole word where the index ties no call or import: name-only matches, calls it could not resolve, uses as a value, comments, strings, other declarations of the name. Whether they call it is unknown; up to 3 places are shown. The fact is absent when the lines could not all be read, and the uncertainty says why.
- "No caller left" means: no resolved caller, no import, and the name stands nowhere else in the text git reads at head. It is not said for a method (a base type, an interface or a framework may call it), a decorated symbol, an entry point, or a name with letters outside ASCII. A call under another name or one built at run time is not excluded.
- Ignored files and submodules are not read, nor, for the working tree, files a sparse checkout leaves out.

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
- Bounded: one diff, one rename listing, `rev-list --count` and one `log -n20` per run, and one `git grep` per name whose callers are stated; no blame. The searches of a run share 60 s and each reads at most 4 MiB of output; a number a limit cuts short is unknown, so on a very large repository or a busy machine it can be known in one run and unknown in the next. None fetches a missing object of a partial clone. Refs are passed after `--end-of-options`, so an option-like ref is a revision name.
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
