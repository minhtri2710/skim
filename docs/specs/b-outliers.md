# b-outliers: skim radar

`skim radar [outliers|peers|hygiene|complexity] [--scope path] [--json]` is offline and read-only. It reads indexed facts (entry points, overrides edges, call edges with provenance, decorators, effects, symbol ranges) and, for options and guards, the statement analysis of the member's own source (SourceView). It never runs analysed code and never sends anything.

## Peer groups
- Entry-point group: handlers of one entry-point kind (http, queue, webhook...) in one project and one language.
- Override group: the overrides of one base method.

Membership comes from facts, never from names. Excluded, each with its reason: files matching testFiles; generated files ("DO NOT EDIT" or "@generated" in the first 5 lines); bodies identical to another member's (collapsed to one voter). The denominator n is the number of distinct bodies. A member never counts as evidence about itself: a claim's support is k of the other members.

## Norms and candidates (n >= minGroup, default 5; support default 0.8)
| kind | view | the member... | while at least `support` of the peers... |
| --- | --- | --- | --- |
| missing-leading-call | outliers | does not call X | call X first (lowest call line) |
| late-leading-call | outliers | calls X after another call | call X first |
| call-option | outliers | calls shared callee X without option o | pass o to X (python keyword argument, TS/JS object-literal key) |
| guard | outliers | calls shared callee X with no guard or control condition before it | call X under one |
| missing-call | outliers | lacks a call or decorator | have it (not repeated when a leading claim covers it) |
| extra-effect | outliers | reaches an effect kind | do not reach it |
| complexity | complexity | is >= 3x the median lines or callees, and >= 20 lines or 8 callees | - |
| duplicate | hygiene | has the same body as another member | - |

Option and guard claims compare only peers whose same call was read (the denominator says how many). The `peers` view lists each group: members, n, norms (leading, call, option, guard with k of n), exclusions and members with unresolved calls.

Every candidate carries support k of n, up to three counterexamples (peers that, like the member, break the norm), confidence (the lowest provenance confidence of the call edges it rests on), the uncertainty, and source lines: the member's call and a peer's call (and the peer's guard) as file:line text.

## Strong anomalies and hypotheses, never defects
A candidate is strong only when it is a leading, option or guard claim, every edge it rests on has confidence >= 0.85 and, for a missing call, the member has no unresolved call. Everything else is a hypothesis with its uncertainty stated, e.g. python calls through self resolve at 0.75, so python override norms are hypotheses. Both are statistical anomalies: skim check findings, gates, exit codes and MCP tools do not use radar. Order: not expected before expected, strong before weak, then support ratio, confidence, kind, group, target, subject.

## Unsupported, stated as omissions
- Groups with n < minGroup make no claim.
- Languages without entry points or overrides: their file count, no claim.
- Members of languages without statement analysis: no option or guard claims (counted per group).
- Call options are read for python, typescript and javascript only; other groups say so.
- Not claimed at all: arbitrary missing or reordered calls beyond the leading call, argument values, guards that are not conditions in the member itself (a guard inside a callee or a decorator), and positional-argument differences.

## Sibling propagation
`skim radar siblings <target> [--scope path] [--json]` starts from an exemplar the user confirmed instead of a group norm, so one peer is enough.
- Siblings come from facts only: the other members of each entry-point group or override group of the exemplar, and the symbols wrapped by a decorator the project itself defines (`wrapped by @name`). Test and generated files are excluded with their reason; unrelated code is never compared.
- Properties of the exemplar: each call (resolved callee), the call it leads with, the guard before a call, each option it passes, each project wrapper, each effect kind it reaches within 3 calls. A call reached through another call of the sibling counts as present; a guard or option of such a call is listed as not compared.
- Divergences: missing-call, late-call, unguarded-call, missing-option, missing-wrapper, missing-effect, each with the sibling's and the exemplar's lines.
- Status (M2): supported when the facts settle it; partial when the effect depth bounds it; inconclusive for a missing call or effect when the sibling has unresolved calls (listed with their lines), which may reach it. A low confidence is stated, never counted. A guard or option not read for a sibling (no statement analysis) is listed as not compared.
- Each diverging sibling's section cites its verified source (M1, `declares` checked); the lines a divergence points at are required under a budget (M3). Compliant siblings are counted, not shown.
- A hypothesis, never a finding: check, its gates and exit codes never use it; no MCP tool was added.

## Intentional exceptions
```yaml
radar:
  minGroup: 5
  support: 0.8
  expected:
    - target: <regex over the member target>
      missing: <regex over the subject>
      note: <why>
```

A match moves the candidate to Expected with its note. The radar key is not serialized into rule documents and is not an index salt.

## Invariants
- Radar on an incremental index equals radar on a fresh index of the same tree; two runs give the same report.
- skim check output is identical before and after radar and under any radar settings.
- An unknown view fails with a usage error (exit 2); `siblings` without a target, or with --goal, --limit, --base, --head or --system1, too. No network.

## Verification
crates/skim/tests/radar.rs (python and typescript fixtures with leading, late, option and guard breaks, the CLI views, settings, parity; sibling propagation over TS handlers and python overrides and a project wrapper, with unresolved calls, compliant and unrelated code, CLI text/JSON parity and check unchanged), the options_of unit test in rules/radar.rs, and 13 mutations of rules/radar.rs (target/arch/full/mut_radar.py), all caught; sibling mutations in target/arch/full/evidence/n5-sibling-propagation.md.
