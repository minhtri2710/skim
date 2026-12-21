# d-goal-rank: skim radar --goal

## Contract
- `skim radar [outliers|hygiene|complexity] --goal <text> [--limit n] [--scope dir] [--system1 p [--dry-run] [--max-*]]`.
  - It ranks the candidates of one radar view by a goal.
  - It is offline and read-only without `--system1`.
  - MCP is unchanged: there are still ten tools, and none of them call a model.
- Inputs fail closed (usage error, exit 2):
  - a goal with no letter or digit;
  - a goal over 500 characters;
  - `--limit` that is not 1-50;
  - `--limit` without `--goal`;
  - the peers view (it has groups, not candidates).
- No match is an empty, successful answer.

## Owner
`rules/goal.rs` owns the ranking: `check_goal`, `rank_by_goal` and `GoalRank`. It uses three things:
- `store::search::rank_documents`: BM25 over a few four-column documents in a private in-memory FTS5 table, with the `symbol_text` tokenizer;
- `Store::symbol_words`: the member's indexed search words and its prior;
- `CallGraph`: entry points, and callers up to 3 deep.

Two more owners take part:
- `ops::radar_by_goal` builds the packet.
- The System-1 rerank uses c-decisions (`decide::ask::judge_relevance`, `relevance_id`). It has no wire of its own.

`Candidate.member` (the member's symbol id) was added to `rules/radar.rs`, so ranking reads indexed facts instead of parsing display targets.

## Ranking
- **Columns** of a candidate: claim, member, context and incidental.

  | Column | Holds | BM25 weight |
  | --- | --- | --- |
  | claim | the subject's names, without the callee's path | 10 |
  | member | name, signature, doc | 5 |
  | context | kind, group label, entry points | 2 |
  | incidental | paths, subject paths, evidence lines, counterexamples | 1 |

- Words of 3 or more characters also match as a prefix ("auth" finds "authorize").
- **Direct match:** a goal word is in the claim or member column.
  - It is ranked only if an indexed entry point is the member, or reaches it within 3 callers; the path is shown.
  - Without that evidence, a missing check is not an exposure, so the candidate is listed under "Not reached from an entry point" and is not ranked.
  - **Non-HTTP goals (libraries):** entry-point evidence applies only to a workspace project that has entry points indexed. In a project with none (a library), its exported API is the exposure: a member that is exported, or that an exported symbol reaches within 3 callers, ranks, and the line says "library …: no entry point indexed in it, its exported API is the exposure". So library candidates are not excluded wholesale when route evidence does not apply. A project with entry points keeps the stricter rule. A member is exported only when its enclosing class is (`lang/syntax.rs`, all tree-sitter languages): a public method of a private Python class `_Remote` is not exported API, so its match is unreached, not ranked. Test: `a_goal_in_a_library_ranks_matches_its_exported_api_reaches` (tests/radar.rs).
- **Incidental match:** goal words only in context or incidental columns. It is listed apart and never ranked.
- **Order:** distinct goal words in the claim or member, then BM25 plus prior (rounded to 0.001), then radar's order.
  - This makes the top k deterministic, and a smaller `--limit` is a prefix.
  - Ties at the top are reported as "ambiguous goal".
- **Retained baseline:** each line keeps `radar #k` (JSON `baseline`) and its words and columns.
- **Expected exceptions** are counted and not ranked.
- **Caveats** name:
  - the goal words used (at most 32, `truncated` when more were dropped);
  - the scope;
  - matched versus all candidates;
  - the limit when it cuts the list.
- **Cost:** at most 5 + 2 × 32 full-text queries, whatever the candidate count (JSON `goal.queries`), plus one entry-point walk (3 callers deep) per direct match.

## System-1 rerank (opt-in)
- With `--system1`, only the shown ranked candidates (at most `--limit`) are asked: "does this difference bear on the goal".
  - It uses the c-decisions item machinery: batching (Jev 1 per request), caps, dry-run, redaction, `quotable`, staleness, and per-item failure.
  - The cache key is `goal:<sha256(goal)[..16]>:radar:kind:target:subject`, with the per-item identity, which includes the question and so the goal.
- A goal holding a secret value is refused before anything is built.
- Answered candidates are reordered by P(relevant).
  - Unanswered ones follow in static order.
  - Each keeps `staticRank`, and the text shows `(static k)`.
- Candidates, strength and gates are unchanged. A failed request exits 1 and leaves the static order.

## Verification
- `tests/radar.rs`:
  - `a_goal_ranks_claims_reached_from_entry_points_and_sets_incidental_and_unreached_matches_apart`: known relevant targets, an unreached task skipping authorize, an incidental "auth" only in a path, and the retained baseline;
  - `goals_fail_closed_tie_in_radar_order_stay_stable_and_cost_a_bounded_number_of_queries`: empty and over-long goals, bad limits, the peers view, no match, ambiguity, stable top-k and limit prefix, 40-word truncation with 69 queries, and scope.
- `rules/goal.rs` unit test: subject words and `check_goal`.
- `tests/system1.rs` `radar_goal_rerank_is_opt_in_bounded_and_keeps_the_static_rank`:
  - no model field without consent;
  - dry-run sends 0;
  - rerank with `staticRank`;
  - goal in the question;
  - cache per goal;
  - `--limit` bounds what is asked, Jev one per request;
  - a secret goal is refused;
  - a 503 exits 1 with the static order.
