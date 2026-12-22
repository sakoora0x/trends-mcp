# AGENTS.md — working on trends-mcp

## What this is

A Rust MCP server (official `rmcp` 3.x SDK) that combines Google Trends, Google Autocomplete, Google News, Wikipedia/Wikimedia, Hacker News, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv for content research, AEO and trend monitoring. It is keyless, local-first (SQLite cache + archive + snapshots + watchlist), and serves 32 tools, 6 prompts and 5 resources over stdio and Streamable HTTP.

## Layout

```
src/
  main.rs        CLI: serve [--http], doctor, tools, cache stats|clear
  lib.rs         crate exports (clippy allows too_many_arguments crate-wide)
  server.rs      rmcp tool_router + tools + prompts + resources + instructions
  transport.rs   stdio + Streamable HTTP (/mcp, /health)
  params.rs      input structs shared by MCP schema and service
  config.rs      Settings::from_env, geo→hl map, KNOWN_SOURCE_SHIFTS
  engine.rs      HTTP pool, lanes/cooldowns, retries, cached(), CallCtx, health
  db.rs          SQLite: cache, observations, snapshots, watchlist, meta
  analytics.rs   OLS, Theil–Sen, Mann–Kendall, lifecycle, seasonality, forecast
  text.rs        normalisation, angles, localised prefixes, realness, tone, suspect
  sources/       one module per upstream + rss.rs (Google News, Trending, arXiv)
  service/
    mod.rs           Service, validation, finish envelope, summaries, coverage
    trends_tools.rs  interest, compare, related, regions, mining, discover, aeo, validate…
    sources_tools.rs news, wiki, HN, social, developer, research, pulse, brief
    archive_tools.rs what_changed, history, recurring, watchlist, status, cache
  transport.rs
docs/            served as MCP resources (guide-start/metrics/sources)
SKILL.md         agent playbook, served as trends://guide/skill
tests/           unit tests inline + composites_mock.rs (local mock upstreams) + mcp_protocol.rs (real stdio binary)
examples/live_sources.rs  optional live upstream probe
```

## Rules

- **Upstream traffic goes through `sources/` and `Engine`.** Use `Engine::cached(ctx, source, key, ttl, || async { … http_text(…) })` so caching, single-flight coalescing, stale fallback, lane throttling, retries, cooldowns and health stay consistent. Never call `reqwest` from tools/service directly.
- **Upstream hosts are overridable for mirrors/tests** via `TRENDS_*_BASE` settings (`trends`, `suggest`, `news`, `wikipedia_api`, `wikimedia`, `hn`, `github`, `stackexchange`, `arxiv`, social hosts). Never hardcode a host in a new source; read it from `Settings`. Add a mock handler + test in `tests/composites_mock.rs` for new upstream parsing.
- **Use the right lane + source id.** Lanes: `trends`, `google_suggest`, `google_news`, `wikimedia`, `hn`, `github`, `stackexchange`, `arxiv`, `bluesky`, `lemmy`, `mastodon`, `reddit`. Source ids: `google_trends`, `google_autocomplete`, `google_news`, `wikipedia`, `hacker_news`, `bluesky`, `lemmy`, `mastodon`, `github`, `stack_exchange`, `arxiv`, plus `reddit` when enabled.
- **Google web endpoints need a browser User-Agent.** `Engine::http_text` sets it automatically for lane `trends`; session and news pass it explicitly. API sources use the descriptive app UA. Do not remove this or Google returns 429/411.
- **Explore bundles are shared** when the same keywords/timeframe/geo/category/gprop are requested (trend summary + related queries in `discover_topics`). Keep `TrendQuery` windows equal when you want that cache hit.
- **All tool results go through `finish(&ctx, data)`** in the server wrapper (adds `schema_version`, `generated_at`, `server_version`, `_meta`). Every service tool receives the same `CallCtx` the server created; never create a fresh `CallCtx` inside a service method (it loses request/cache counters). Sub-calls (composites) share the caller's `ctx`.
- **Errors.** Validation failures are `AppError::validation("field …")` → MCP tool error text `invalid argument: …`. Upstream failures are mapped to compact, query-string-free messages. Composites add partial failures to `errors[]`/`source_reports` instead of failing everything, except validation errors.
- **Empty results carry a `reason`.** Clamped limits/windows go through `clean_limit(ctx, …)` so they appear in `_meta.warnings`.
- **Panics are forbidden in request paths.** No `unwrap()`/`expect()` on network/user data. `expect` is only acceptable on compile-time/program invariants.
- **Archive writes.** Use `self.engine.db().record_observation(kind, subject, seed, geo, timeframe, ts, &json!({…}))` only when the fetch was fresh (`ctx.cache_misses()` and `ctx.stale_hits()` before/after, or `Fetched::is_fresh()`). Never archive a cache hit or stale fallback. Spam-like subjects are never archived as breakouts.
- **Snapshots** are stored at most every 6 hours per `(seed_norm, geo, timeframe)` via `Db::save_snapshot(..., min_gap_secs)`. Archive-disabled (`TRENDS_ARCHIVE=0`) skips automatic archive/snapshot writes; the explicit watchlist still works.
- **Secrets.** Never log or embed query strings/tokens in error messages. `TRENDS_GITHUB_TOKEN` is optional and only sent as an Authorization header.
- **Tool annotations.** Network reads: `read_only_hint=true, open_world_hint=true`. Local-only reads: `open_world_hint=false`. Watchlist/cache writes: `read_only_hint=false`; `watchlist_remove` also `destructive_hint=true`. Every tool is `idempotent_hint=true`.
- **Schema stability.** Adding a field is compatible. Removing or changing the meaning of a field requires bumping `SCHEMA_VERSION` in `config.rs`.
- **Docs stay in sync.** When adding/changing a tool or env var, update the `#[tool(description = …)]` attribute, README tables, the relevant `docs/guide-*.md` resource and SKILL.md if the workflow changes. The MCP integration test asserts 32 tools, 6 prompts and 5 resources — update it deliberately when those counts change.
- **ASCII/Unicode.** Code/identifiers ASCII; user-facing strings may use `—`, `→`, `★`, etc. Avoid emoji in output payloads.

## Commands

```bash
cargo fmt --check
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test                     # offline: 52 unit + 12 mock-upstream composites + 2 stdio protocol tests
cargo build --release --locked
cargo run --example live_sources   # hits real upstreams; Google may report 429 without failing
target/debug/trends-mcp doctor
target/debug/trends-mcp tools
```

Manual MCP probe over stdio: send `initialize` (`protocolVersion: "2025-06-18"`), then `notifications/initialized`, then `tools/list`, `tools/call`, `prompts/list`, `resources/read`.

Streamable HTTP check:

```bash
target/debug/trends-mcp serve --http --port 8791 &
curl -sS http://127.0.0.1:8791/health
```

## Analytics notes

- `summary.<kw>` is computed on the full series; only the returned `series` is downsampled to `TRENDS_MAX_SERIES_POINTS`.
- `direction_now` = recent slope over the last up-to-8 points, reported as `slope_30d_pct`; lifecycle requires ≥ 170 days, so 3-month windows return `unknown` with a note.
- `thin_data` never yields `declining` lifecycle and never yields a `skip` verdict.
- `annotate_shared_shifts` flags same-date steps across keywords and the known source shift week (`2026-07-12`) as `likely_artifact`.
- Seasonality needs ≥ 3 full calendar years of non-zero data; forecast needs ≥ 5 dated points.
- Coverage heuristic: content-token Jaccard/subset thresholds; see `coverage_of` and its unit tests.

## Common traps

- `format!` does not support Python's `{:,}` grouping; use the `commas()` helper in sources_tools.
- `json!` objects are BTree-sorted by key (serde_json without preserve_order) — fine for API payloads, but don't rely on insertion order in output.
- Google Trends returns 429 readily. Do not "fix" a 429 by retrying in a tight loop; the lane cooldown is intentional. In tests, never hit Google.
- `trends` lane includes RSS/entity suggestions/categories; keep it that way so one Google cookie/client and cooldown apply.
- `CacheDb::cache_put` accepts negative TTLs for tests (already-expired rows); production code only calls it via `cached` with `ttl > 0`.
- `tests/mcp_protocol.rs` spawns the built binary; it needs `CARGO_BIN_EXE_trends-mcp` (provided by `cargo test`) and no network.
