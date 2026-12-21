# c-decisions: System-1 questions and verdicts

## Contract
- Consent is per invocation and comes from the user only. `--system1 jev|subq|openai` on `skim check`, `skim radar` (outliers view) or `skim ask`.
  - Without it, nothing is sent. `--dry-run`, `--max-requests` and `--max-tokens` alone are a usage error.
  - The repository cannot consent. A `decision` key in .skim-rules.yaml is "Unrecognized key".
  - MCP never calls a model; `hideRejected` was removed from `skim_check`. There are still ten tools.
- Endpoint, model and key come from the process environment only.
  - Variables: `SKIM_SYSTEM1_ENDPOINT`, `SKIM_SYSTEM1_MODEL`, `SUBQ_API_KEY`, `OPENAI_API_KEY`, `SKIM_SYSTEM1_API_KEY`.
  - A provider key goes only to its official root. Any other endpoint gets `SKIM_SYSTEM1_API_KEY`.
  - The endpoint is checked by `url::is_http_endpoint` (the url-canparse corpus): https, or http on loopback, with no credentials, query or fragment.
  - A missing key fails closed outside loopback and dry runs. Debug output redacts the key.
- The HTTP client never follows a redirect (`max_redirects(0)`). A 3xx is a failure of that request.
- Only the documented decision wires; no generic LLM. Evidence is in `target/arch/full/evidence/docs/` (fetched 2026-12-18 16:02 UTC):
  - **SubQ** (`subq-endpoints_decisions-api.md`): `POST https://api.subq.ai/v1/systemone`, Bearer `SUBQ_API_KEY`, model `subq-snap-1.3`.
    - Request: named `noul`/`choice` questions, 1-256 per request, 2-2500 options; `choice` criteria may be null.
    - Reply: `answers{name:{type,noul}|{type,choice,probabilities,confidence}}`, `model`, `usage.input_tokens`.
  - **OpenAI** (`openai-api_reference_resources_decisions_methods_create.md`): `post /decisions`; the example is `curl https://api.openai.com/v1/decisions`; "Only gpt-6-luna is supported".
    - Request: 1-400 ordered `predicate`/`choice` questions, 2-255 choices.
    - Reply: `answers` in question order; any one can be `refusal`.
  - **Jev**: no public documentation (jev.ai is parked; docs.jev.ai does not resolve). Only the wire evidenced by the earlier client (`git show 8de0fb9:crates/skim/src/decide/systemone.rs` and its tests) is spoken: `POST /v1/systemone`, one `noul` question named `real`, reply `answers.real.noul`, no model required in the reply. Choices, several questions and batches are refused for Jev (`--questions` usage error; one item per request); endpoint and model are always user-given.

## Owner
`decide/provider.rs` (wire, consent, strict replies) and `decide/ask.rs` (requests, redaction, cache identity, caps, staleness, independent outcomes) replace `decide/decide.rs` and `decide/systemone.rs`. The verdicts table is unchanged (schema v1).

## Requests
- **ask:** one request per distinct target (a symbol, or a `file:start-end` span), carrying every question (batching); identical targets are sent once.
  - Questions: `--questions` JSON of `{name, predicate}` or `{name, choice, options}`.
  - Names: 1-64 characters of `[A-Za-z0-9_-]`, unique.
  - Counts and options must fit the provider's documented limits.
- **check --system1:** one P(real) item per shown finding. Filters and triage narrow what is sent.
- **radar --system1:** one item per shown outlier not marked expected: group, difference, support k of n, counterexamples, static confidence and strength, uncertainty, source lines, and the member's own source. Other views are a usage error. The static candidates are unchanged; each gets a `decision` field; exit 1 when a request failed.
- **Batching:** items go up to `min(16, documented question limit)` per request (SubQ, OpenAI; Jev 1), as questions `i0..iN` over one state of `Item iK:` sections, within the state budget. Answers are split back per item: a refusal or bad answer fails only its item, a failed request fails all its items.
- Verdict: confirmed >= 0.7, rejected <= 0.3, else uncertain.
- **Filtered before sending:**
  - secret findings, env files, and files whose real path is outside the root or is an env file (symbolic links) are never sent;
  - every value the secret scanner recognizes is redacted (source, finding message, evidence, candidate fields); a question or option holding one is refused;
  - a state is capped at 24000 characters (a span over it is an error; finding evidence sections are dropped last-first).
- **Provenance:** each answer carries provider, model, endpoint, request hash and the files quoted; verdicts store `provider:model` and the hash.

## Cache identity and invalidation
Per item: `input_hash = sha256(provider:model, URL, policy, item question, item section, content hash of every quoted file)`, independent of the batch the item is sent in. The key is the finding id or `radar:kind:target:subject`.
- A stored verdict is reused only when this hash matches.
- Changing the model, provider, endpoint, policy or source asks again and replaces the verdict.
- ask answers are not cached.

## Fail closed
- Caps (default 50 requests, 200000 estimated tokens; `--max-requests`, `--max-tokens`) are checked before anything is sent; over them, nothing is sent.
- A file whose text differs from the indexed content hash fails its request, both before sending and when the answer arrives.
- Each request fails on its own and nothing replaces it (no fallback):
  - an invalid reply (shape, type, range, unknown or missing name, option not asked);
  - a reply naming another model;
  - a refusal;
  - an HTTP error or a redirect.
- No reply text reaches an error, log or output: errors name the endpoint, status and body size; parse errors name the path in the reply, never its values or keys; transport errors carry no peer detail.
- ask exits 1 when any request failed; usage errors exit 3.

## Gates
check findings, risk (severity x reachability x evidence confidence), triage, SARIF and exit codes are static and identical with or without --system1; radar candidates likewise. Verdicts are an extra `decision` field and line beside each finding or anomaly. `--hide-rejected` was removed.
- A verdict's probability is advice: it enters no packet confidence and no claim status (check's confidence is that of its static evidence), and `ask` states no confidence at all (`confidence: null`, caveat "advice only").

## Verification (loopback only)
- `decide/ask/tests.rs` (7 tests): besides the below, symbolic links outside/to `.env`, secrets in questions, messages and evidence, batching with per-item cache after re-batching, per-item refusal and staleness, caps counting requests, radar candidate items, and canary replies (8 shapes) never echoed;
  - exact request mapping for both wires, spans and redaction;
  - cache hits, and misses on model, provider, endpoint and source changes;
  - key isolation in the request head;
  - zero calls for dry runs, over caps, and for stale source;
  - independent failures: invalid reply, other model, redirect not followed, refusal.
- `decide/provider.rs` unit tests: consent and replies.
- `tests/system1.rs` (4 binary tests; also SubQ batching of check findings, radar triage with dry-run, cache, other views refused, canary 503, and Jev question limits):
  - zero calls by default, through MCP, with flags alone, and with a repository `decision` key;
  - check verdicts leave findings, risk and exit code unchanged, with cache hits;
  - ask batching, dedup, independent failure, and dry-run payload and cost.
