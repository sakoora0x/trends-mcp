# Changelog

All notable changes to `trends-mcp` are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses [Semantic Versioning](https://semver.org/).

## [0.1.0] — 2026-12-23

### Added

- Rust MCP server on `rmcp` 3.x with **32 tools**, **6 prompts** and **5 resources**, over stdio and Streamable HTTP (`/mcp`, `/health`).
- 11 keyless sources: Google Trends (direct explore + widget client with cookie session), Google Autocomplete, Google News RSS, Wikipedia + Wikimedia pageviews, Hacker News (Algolia), Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv. Optional Reddit public search.
- `discover_topics`, `aeo_opportunities` and `validate_topic` content/AEO composites with explainable score breakdowns, candidate filtering, site coverage labels and partial-failure reporting.
- One-shot `research_brief` (JSON or Markdown), `cross_source_pulse`, `social_pulse`, `developer_pulse`, `research_pulse` and `hacker_news`.
- Analytics: OLS + Theil–Sen slopes, Mann–Kendall trend tests, growth windows, thin-data handling, lifecycle classification, level-shift detection with shared/known artifact flags, month seasonality with variance strength and publish-by dates, damped Holt forecasts with 80% bands.
- Local SQLite (WAL) store combining a bounded TTL cache with single-flight coalescing and stale-if-error fallback, an observation archive, gap-limited snapshots and a watchlist.
- Per-lane rate limiting with jitter, 429 cooldowns, `Retry-After`, retries/backoff, rotating proxy clients and source health counters. `trends_status` reports everything without network access.
- Local tools: `what_changed`, `trend_history`, `recurring_topics`, `watchlist_add`, `watchlist_list`, `watchlist_remove`, `watchlist_digest`, `trends_status`, `cache_clear`.
- 10 localised question prefix languages with English fallback notes; angle classification, question realness scoring, spam/off-topic heuristics, lexicon tone.
- CLI: `serve [--http]`, `doctor`, `tools`, `cache stats|clear`.
- Offline test suite: 52 unit tests, 12 mock-upstream composite integration tests (all 11 sources) and 2 end-to-end stdio MCP protocol tests; `examples/live_sources.rs` optional live probe.
- CI for fmt, clippy (`-D warnings`), tests and release builds; tag release workflow for binaries and GHCR image; Dockerfile; MCP registry and Glama metadata; MCP guides and `SKILL.md`.
