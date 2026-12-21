# L. Opt-in embeddings

## Premise

The default ranking is text plus call graph. It finds symbols by the words in their name, scope, signature and
comment, and by their PageRank prior. It cannot find a symbol by meaning when the query's words are not in it
("again" for resubmitCharge). Embeddings close that gap. They also send code to a model, so the design keeps them
opt-in per invocation, apart from the index, and out of every default path. If a measured corpus showed no recall
gain over the text ranking, the feature would be wrong; tests/embed.rs fusion_recalls_what_text_misses... shows one.

## Model

- **Source of truth**: the index (skim.db). Symbols, file content hashes and priors are owned by indexing.
- **Derived view**: .skim/vectors.db (schema v1, its own file, rollback journal).
  - `meta(model = provider:model, dims, next_model, next_dims)`.
  - `vectors(id PK, file, file_hash, fingerprint, vec BLOB int8)`: the set in use, of `model`.
  - `next(...)`, the same columns: the set of another model while it is filled.
  - The fingerprint is sha256(text policy, provider:model, redacted text).
  - Only `skim embed` without `--dry-run` writes vectors.db. It catches up on demand.
  - `--dry-run` opens vectors.db read-only when it exists and never creates it. It plans against the set the run
    would fill and sends nothing.
  - A reader trusts a vector only while `file_hash` equals the file's indexed hash and the model is the one asked
    for. Anything else is missing and ranks by text and call graph. The output counts those symbols.
- **Invalidation**:
  - **Changed text** (body, comment, name, file path): new fingerprint, so the symbol is embedded again.
  - **Moved but same text** (lines above inserted): the fingerprint is equal, so only file_hash is updated and
    nothing is sent.
  - **Removed symbol**: its row is deleted.
  - **Another model**: its vectors go to `next`, reset when `next_model` is not that model. The set in use
    stays and keeps ranking. Once `next` holds a vector of the current text for every symbol, one transaction
    makes it the set in use. A failed or capped switch leaves the old set in use.
  - **Another text policy** (version constant): every fingerprint changes.
- **Interrupted or competing runs**:
  - Each batch commits on its own, so a stop keeps what was stored, and the next run sends only the rest.
  - Before committing a batch, the run checks that the set it fills still belongs to its model and has the
    dimensions it saw. If a competing embed changed either, the run stops without mixing vector spaces; the
    replacement checks the same and that `next` is whole.
  - Writers take BEGIN IMMEDIATE with busy_timeout 10 s and hold no transaction while a request is in flight.
    Readers open read-only with 1 s. Both use NOFOLLOW; SQLite also refuses a journal that is a link.
    There is no WAL, so a reader creates no -wal or -shm file.
  - A vectors.db that is not exactly the current layout (user_version 1 and the tables above; so a foreign, partial
    or corrupt file too) is refused on read and write, unchanged, with advice to remove it and embed again. There
    is no migration.

## Contract

- **Consent**: `skim embed ollama|openai` and `discover --embed ollama|openai` only, with `--dry-run`,
  `--max-requests` (50) and `--max-tokens` (200000).
  - Endpoint, model and key come from the process environment: `SKIM_EMBED_ENDPOINT`, `SKIM_EMBED_MODEL`,
    `SKIM_EMBED_API_KEY`, and `OPENAI_API_KEY` only for https://api.openai.com.
  - Nothing comes from the repository, MCP or System-1. The shared `url::server_root` (also used by System-1
    now, one path) accepts https, or http only on loopback, with no credentials, query or fragment.
- **Wires**:
  - ollama: `POST /api/embed` `{"model","input":[..]}` -> `{"embeddings":[[..]]}`.
  - OpenAI: `POST /v1/embeddings` `{"model","input":[..],"encoding_format":"float"}` -> `{"data":[{"index","embedding"}]}`.
  - Replies are checked whole: count, index (unique, in range), dimensions (equal to stored dims, 1..8192),
    finite, not all zero.
  - Errors name the endpoint, the status and the body size, never reply text. No redirect is followed
    (http.rs max_redirects 0).
- **Payload**: file, kind, qualified name, the doc comment and source lines of the symbol, passed through
  `redact_secrets` and then cut to 2000 UTF-16 units.
  - Excluded: env files (`quotable`), files resolving outside the root, and files changed since indexing.
  - A query holding a secret (`holds_secret`) is not sent.
- **Ranking**: RRF, k = 60, over three rankings:
  - text: ranked_symbols, top 100;
  - vectors: int8 cosine, top 50;
  - graph: the prior over the union, with equal priors sharing a rank.
  - Fallback to text and the reason as a caveat when there is no current vector, another model, a dry run, a
    query over --max-tokens, a secret, or a request failure.
- **Isolation**: index/check/blast/MCP never open vectors.db. MCP stays at 10 tools; `discover` through MCP has
  `embed: None`.

## Tests

- **Unit tests** (embed::tests, 5):
  - consent (keys per host, System-1 variables ignored, endpoint refusals, Debug hides the key);
  - both wire bodies;
  - 15 malformed replies;
  - int8 order equals the f32 order;
  - RRF and tied ranks.
- **tests/embed.rs** (10, loopback mock that embeds by concept):
  - Nothing is sent or stored without consent: index, check, blast, discover, explore, System-1 check/ask, MCP
    with the environment set.
  - embed then discover finds by meaning. Secrets are not sent, int8 is 1 byte per dimension, and re-running
    sends nothing.
  - OpenAI's key stays on its own host and index ordering is respected.
  - Stale: shift vs change, removal, another model, a foreign db.
  - Bad replies, a redirect, a partial run that resumes, and a failed query that falls back.
  - Caps, dry run and usage errors.
  - A dry run (no database, another model, moved and changed symbols) leaves every vectors.db file byte for byte
    and sends nothing. A failed switch keeps model A ranking. A complete switch replaces it in one commit.
  - A competing change of the next set's model or dimensions stops an embed with A kept. vectors.db or its
    journal as a link is never written through.
  - An embed in flight blocks no command.
  - Recall`5 of fusion vs text, with exact names still first.
