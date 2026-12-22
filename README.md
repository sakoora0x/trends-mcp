# trends-mcp

[![CI](https://github.com/sakoora0x/trends-mcp/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/sakoora0x/trends-mcp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![MCP](https://img.shields.io/badge/MCP-32%20tools%20%C2%B7%206%20prompts%20%C2%B7%205%20resources-6f42c1.svg)](https://modelcontextprotocol.io)

**Keyless, local-first trend intelligence over MCP — Google Trends, Autocomplete, News, Wikipedia, Hacker News, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv in one fast Rust binary.**

`trends-mcp` turns "what should we write next?" into an evidence-backed decision. It discovers rising topics, mines real questions, finds answer-engine gaps, validates one topic with a go/no-go verdict, monitors changes over time, and keeps a local archive you own. No API keys, no accounts, no browser, no telemetry — just a single static binary and a SQLite file on your machine.

> Inspired by [phalkmin/trendzeist-mcp](https://github.com/phalkmin/trendzeist-mcp), rebuilt from scratch in Rust with more sources, stronger statistics, more tools, two transports, and a unified local cache/archive/watchlist.

---

## Why trends-mcp

| | trendzeist-mcp (Python) | **trends-mcp (Rust)** |
|---|---|---|
| Runtime | Python 3.11+, uv, pandas | Single Rust binary, no runtime |
| Data sources | 5 | **11** — adds Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange, arXiv |
| Tools | 20 | **32** tools + **6** prompts + **5** MCP resources |
| Transports | stdio | **stdio + Streamable HTTP** (`/mcp`) |
| Storage | JSON disk cache + SQLite archive | **One SQLite WAL database**: cache + archive + snapshots + watchlist |
| Cache behaviour | TTL + stale fallback | TTL + **single-flight request coalescing** + stale-if-error + bounded LRU eviction |
| Rate limiting | shared Google lane | **Per-lane** spacing, jitter, 429 cooldown, `Retry-After`, independent lanes so a Trends 429 never blocks Autocomplete, News, Wikipedia, HN, social, developer or research sources |
| Statistics | OLS, growth heuristics | OLS + **Theil–Sen**, **Mann–Kendall** trend test, **level-shift detection** (with shared/known artifact flags), variance-based seasonality, damped Holt forecast with 80% bands |
| Question mining | 15 English prefixes, 7 localised languages | 10 localised languages + realness scores with reasons + weak flags |
| Research workflow | separate calls | **`research_brief`** one-shot brief, **`cross_source_pulse`** across 9 sources, **`developer_pulse`**, **`research_pulse`**, **`social_pulse`** |
| Monitoring | `what_changed`, archive | Everything above plus a **persistent watchlist** and prioritised **`watchlist_digest`**, archive-only reads, 6-hour-gap snapshots |
| MCP surface | tools + prompts | tools + prompts + **resources** (guides, skill, live status) + tool annotations |
| Validation | strict whitelists | strict validation with actionable errors, clamped inputs surfaced in `_meta.warnings` |

Nothing is stubbed: every tool calls its real upstream source, handles partial failures, and returns a consistent envelope.

---

## Quick start

```bash
# 1) From source (Rust 1.88+)
cargo install --git https://github.com/sakoora0x/trends-mcp --locked

# 2) Or build the repo locally
git clone https://github.com/sakoora0x/trends-mcp && cd trends-mcp
cargo build --release
./target/release/trends-mcp doctor

# 3) Or Docker
docker build -t trends-mcp .
docker run --rm -i -v trends-mcp-data:/data trends-mcp
```

Prebuilt Linux/macOS binaries are attached to [Releases](https://github.com/sakoora0x/trends-mcp/releases). Homebrew and npm packages are intentionally not required: one binary, zero runtime.

### Connect an MCP client

**Claude Desktop / Cursor / Windsurf / generic stdio client** — add under `mcpServers`:

```json
{
  "mcpServers": {
    "trends": {
      "command": "trends-mcp"
    }
  }
}
```

If the binary is not on `PATH`, use its absolute path. Optional environment variables go in `"env": { "TRENDS_HL": "en-US" }`.

**Claude Code**

```bash
claude mcp add trends -- trends-mcp
```

**Codex CLI** (`~/.codex/config.toml`)

```toml
[mcp_servers.trends]
command = "trends-mcp"
```

**VS Code** (`.vscode/mcp.json`)

```json
{
  "servers": {
    "trends": { "type": "stdio", "command": "trends-mcp" }
  }
}
```

**Streamable HTTP** (local only; default bind `127.0.0.1:8787`)

```bash
trends-mcp serve --http --port 8787
# MCP endpoint: http://127.0.0.1:8787/mcp   health: http://127.0.0.1:8787/health
```

Clients that support Streamable HTTP can point at `http://127.0.0.1:8787/mcp`. The server validates `Host`/`Origin` for local hosts by default — do not expose it to the public internet without putting authentication in front of it.

---

## What it looks like

```
You:    Give me blog post ideas about home espresso for US readers.

Agent:  discover_topics(seed_keywords=["espresso"], geo="US")          # 1 seed, 12-month window
        → ranked breakout / rising / evergreen queries with scores, angles and questions
        mine_questions(seed="espresso", geo="US", limit=20)
        → long-tail questions with realness scores and angles
        validate_topic(topic="best espresso machine for home", geo="US", site_queries=[...])
        → verdict: write_now, confidence: medium, reasons + evidence
        news_coverage(topic="espresso", geo="US")     # who already covers it
        compare_channels(keyword="espresso", geo="US") # which Google property is growing
```

Every tool returns JSON with a stable envelope:

```json
{
  "schema_version": 1,
  "generated_at": "2026-12-23T00:00:00Z",
  "server_version": "0.1.0",
  "_meta": {
    "tool": "discover_topics",
    "elapsed_ms": 10833,
    "requests_made": 3,
    "cache_hit": false,
    "cache_hits": 0,
    "cache_misses": 2,
    "sources_touched": { "google_trends": 3 },
    "warnings": ["limit 80 is above the maximum 50; clamped to 50."]
  }
}
```

`_meta` also includes `stale_hits`/`stale_age_s` when expired cache data was served, and `rate_limited` with `retry_after_s` when an upstream refused a request. Empty results explain themselves with a `reason` or `insight`; partial failures appear in `errors[]` and clamped inputs in `_meta.warnings`.

---

## Tools (32)

### Google Trends & content discovery

| Tool | What it does | Requests / notes |
|---|---|---|
| `interest_over_time` | 1–5 keywords, 0–100 relative series, downsampled to ~60 points. Per-keyword summary: mean, median, latest, peak/trough, `direction`, `direction_now`, `slope_30d_pct`, growth windows, Mann–Kendall test, volatility, consistency, lifecycle, level shift, warnings, insight. | 2 Google Trends HTTP calls after session; cached 15 min |
| `compare_keywords` | 2–5 keywords on one shared scale: share, recent share, roles (`leader`, `rising_challenger`, `declining_leader`, `declining`, `niche`, `steady`), winner, recommended target, SEO interpretation. | 1 fetch; cached 15 min |
| `related_queries` | Top + rising related searches with growth, Breakout flags, angles, title angles, evidence types, questions, suspect filtering, title ideas. | 1 fetch; cached 15 min |
| `related_topics` | Knowledge-graph topics with mids/types; often empty, falls back to `related_queries` guidance. | 1 fetch; cached 15 min |
| `interest_by_region` | Countries, regions, cities or US metros with rank, value, share and per-keyword values. Strict resolution rules. | 1 fetch; cached 15 min |
| `suggest_keywords` | Google Trends entity suggestions (title, type, mid) for disambiguation. | 1 request; cached 24 h |
| `trending_now` | Realtime searches (~last 24 h) for a country or US state with approximate traffic, linked articles, topic filter and suspect flags. | 1 RSS request; cached 5 min |
| `list_categories` | Search/browse Google Trends category ids and paths. | 1 request; cached 24 h |
| `seasonality` | Five years of data → monthly index (avg 100), peak/trough months, strength, next peak window, publish-by date, insight. Requires ≥ 3 full calendar years. | 1 fetch; cached 24 h |
| `compare_channels` | Web / YouTube / News / Images / Shopping momentum with fastest channel, `format_hint` and insight. Separate scales: growth only. | Up to 10 HTTP calls; remaining channels skipped after 429 |
| `forecast_interest` | Damped Holt linear forecast (+ month factors when ≥ 2 years exist), 80% band, recent history, residual error, caveat. | 1 fetch |
| `mine_questions` | Long-tail questions from Google Autocomplete with localised prefixes (en, pt, es, fr, de, it, pl, nl, tr, id, ru; fallback note otherwise), realness score + reasons, weak flags, error reporting. | Up to 16 quick Autocomplete calls on their own lane; cached 24 h |
| `discover_topics` | 1–5 seeds → ranked breakout/rising/evergreen candidates with explainable scores, angles, title angles, evidence types, questions, site coverage and partial errors. Trend and related queries share one window/bundle. | 3 Google Trends HTTP calls per seed after the first; cached |
| `validate_topic` | Go/no-go for one topic: `write_now` / `schedule` (+ `publish_by`) / `update_existing` / `watch` / `skip`, confidence, headline, reasons, next step, timing, coverage, opportunity score, and evidence from web 12 m, 5-year seasonality, News, Wikipedia, HN, Bluesky/Lemmy. A null verdict means the required trend read was unavailable — not a no. | Up to 4 Google Trends HTTP calls + independent best-effort sources |
| `aeo_opportunities` | Answer-engine clusters by seed + angle, scored from demand, news freshness, Wikipedia authority, site gap and citability; explicit breakdown; drops fully covered clusters when asked. | Up to 4 Google Trends HTTP calls + `prefix_budget` quick Autocomplete calls + News + Wikipedia per seed |

### Cross-source intelligence

| Tool | What it does | Source(s) |
|---|---|---|
| `news_coverage` | Headlines, publisher frequency, recency buckets, coverage label (`heavy`/`active`/`light`/`stale`/`none`) and insight. | Google News RSS |
| `wiki_attention` | Exact-title match + related suggestion, daily pageviews 7–90 days, weekly change, pageview trend. | Wikipedia + Wikimedia |
| `hacker_news` | Top stories by points/comments with discussion links, totals and discussion level. `days=0` = all time. | HN Algolia |
| `social_pulse` | Bluesky + Lemmy + Mastodon (+ optional Reddit) cards: top posts, engagement, lexicon tone, combined digest and per-source caveats. | Public social APIs |
| `developer_pulse` | Top GitHub repos (stars), GitHub issues/PRs (reactions), Stack Exchange questions (votes, answers, tags), attention rating. | GitHub + Stack Exchange |
| `research_pulse` | Recent arXiv papers (authors, PDF, categories, abstract snippet) + Wikipedia pageviews, attention rating. | arXiv + Wikipedia |
| `cross_source_pulse` | Parallel breadth pulse across up to 9 sources, comparable cards, summary table, breadth label, attention ratings, per-source errors and insight. Never sums incomparable metrics. | All of the above |
| `research_brief` | One-shot brief: ranked angles, audience questions, news, cross-source pulse, deterministic playbook (working titles, outline, FAQ, evidence checklist), executive summary and recommended move. `depth="deep"` adds seasonality, channels, GitHub and Stack Exchange. `format="markdown"` adds `report_markdown`. | Composite |

### Local memory & monitoring

| Tool | What it does | Network? |
|---|---|---|
| `what_changed` | New breakouts/rising, promoted, cooled, dropped, rank moves, direction flips, lifecycle changes with an action for each. Refreshes first (`refresh=true`), compares with a snapshot at least `since_days` old; first run records a baseline and gives a rerun date. `refresh=false` is archive-only. | Up to 4 Google Trends HTTP calls per seed when refreshing |
| `trend_history` | Archive history for a keyword: observations by kind, breakout episodes, recurrence flag, direction timeline, lifecycle now, related evidence, seeds it appeared under. | **Zero** |
| `recurring_topics` | Topics with repeated breakout episodes in the archive, episode list, seeds, first/last dates and a durable-page action. | **Zero** |
| `watchlist_add` | Add/update a topic (geo, notes) in the local SQLite watchlist. | Local write |
| `watchlist_list` | List watched topics. | Local read |
| `watchlist_remove` | Remove by topic or id. | Local write |
| `watchlist_digest` | Refresh watched topics and sort into `high` / `medium` / `low` priority with reasons, counts and full reports. Snapshots are gap-limited to once per 6 hours. | Google Trends when refreshing |
| `trends_status` | Version, per-source health and counters, per-lane cooldown state, cache/archive/watchlist stats, effective settings, known source shifts. | **Zero** |
| `cache_clear` | Remove expired cache entries (default) or all cached payloads with `expired_only=false`. Archive, snapshots and watchlist are preserved. | Local write |

All tools carry MCP annotations (`readOnlyHint`, `idempotentHint`, `openWorldHint`, `destructiveHint`), so clients can safely parallelise network reads while treating watchlist/cache writes as local state changes.

### Prompts (6)

| Prompt | Use it for |
|---|---|
| `blog_ideas_from_trends` | Prioritised blog post ideas from a topic, audience, market and optional site coverage |
| `content_brief` | Full brief: titles, H2 outline, FAQ, regions, publishers, evidence checklist |
| `answer_brief` | Answer-engine-ready brief for one question: direct answer, statistic, quote, sources, FAQ, schema |
| `weekly_review` | Weekly content meeting: publish now / plan / refresh / retire |
| `trend_jacking_brief` | 30-minute newsjacking plan from `trending_now` |
| `research_to_post` | `research_brief` → one angle → `validate_topic` → publish decision |

### MCP resources (5)

| Resource | Contents |
|---|---|
| `trends://guide/start` | Tool selection and workflows |
| `trends://guide/metrics` | Metric definitions, scores, lifecycle, verdicts, caveats |
| `trends://guide/sources` | Source coverage, rate limits and reliability |
| `trends://guide/skill` | The agent playbook from [`SKILL.md`](SKILL.md) |
| `trends://status` | Live local status JSON (zero network requests) |

---

## Reading results

- **Envelope** — every result has `schema_version`, `generated_at`, `server_version`, `_meta`. Adding fields is backward compatible; `schema_version` increments only if a field changes meaning.
- **Relative interest** — Google Trends values are 0–100 relative to the peak across the keywords and window in that request. Never treat 50/100 as half of all searches, and never compare absolute levels across separate requests.
- **`direction` vs `direction_now`** — `direction` fits the whole window (blended OLS/Theil–Sen slope, Mann–Kendall tested). `direction_now` is the recent slope over the last up-to-8 points, expressed as `slope_30d_pct` (% change per 30 days relative to recent mean). Use `direction_now` for "publish now"; a topic can be `rising` over a year while `falling` now.
- **Growth** — `growth_pct` compares the first and last third of the window. `growth_3m` / `growth_12m` compare the last 90/365 days with the preceding 90/365 days and only appear when enough history exists.
- **`thin_data`** — low non-zero share, few non-zero points or a peak under 8/100. Thin data lowers confidence, caps scores, never produces `skip` and never justifies retiring a topic.
- **Lifecycle** — `emerging`, `accelerating`, `peaking`, `declining`, `evergreen`, `dormant`, `volatile`, or `unknown`. A stage needs ≥ about 6 months, so `today 3-m` returns `unknown` with a note. A short spike moves `direction_now` but not the stage. Twelve months cannot tell a new topic from a seasonal one: check `seasonality` or `validate_topic` (uses 5 years).
- **Level shifts** — a sustained step is reported per keyword and added to `warnings`. If the same step appears on the same date in multiple keywords, or matches a known source-shift week, it is flagged `likely_artifact`; growth spanning it overstates real change.
- **Thin/empty data** — empty results carry a `reason`; when Google returns no widgets the tool reports what happened instead of inventing zeros.
- **Score transparency** — `discover_topics` scores 0–100 from signal (max 35), seed momentum (25), seed lifecycle (15), recurrence across seeds (10), intent (10), long-tail (5) minus an off-topic penalty (15). `aeo_opportunities` scores demand (30), news freshness (25), Wikipedia authority (15), site gap (20) and citability (10). `validate_topic` opportunity score combines demand (25), timing (20), gap (15), supporting evidence (15) and news freshness (10). Every score ships with `score_breakdown`; the number is a ranking heuristic, not traffic or ranking probability.
- **Rising vs Breakout** — rising values are growth percentages; Breakout means >5000% growth and Google hides the size. Validate finalists with `interest_over_time` or `validate_topic`.
- **Suspect and off-topic** — spam-like related queries are kept out of rankings (listed under `suspect` / `filtered_out` with a reason). `off_topic` marks candidates sharing no content word with a multi-word seed; inspect before discarding a plausible adjacent topic.

### `validate_topic` verdicts

| Verdict | Meaning | Typical next step |
|---|---|---|
| `write_now` | Demand and timing support publishing now, and your site does not already fully cover it | Write; refresh in 2–4 weeks |
| `schedule` | Strong seasonality and the market is outside its peak window; `timing.publish_by` is 6 weeks before the next peak | Plan for the date, publish by `publish_by` |
| `update_existing` | The site already fully covers the topic | Improve the existing page instead of duplicating |
| `watch` | Thin/noisy, volatile, peaking-and-falling, or conflicting signals | Revisit later or validate a broader term |
| `skip` | Declining/dormant without a seasonal explanation or strong supporting spike | Do not publish a new piece now |
| `null` | Required 12-month trend read was unavailable (rate limit / no data) | Not a "no": retry, inspect `verdict_reason` and attached evidence |

`confidence` is `high` when the trend read is clean, consistent, statistically notable and supported by 2+ independent signals; `low` for thin data or a missing trend; otherwise `medium`.

### Seasonality and forecast

- **Seasonality** requires at least three full calendar years of non-zero data. `seasonal_strength` is the share of total variance explained by month; `peak_window_start` walks back through adjacent strong months; `publish_by` is 42 days before the window starts; `in_peak_now` says whether today falls inside it.
- **Forecast** is a damped Holt linear trend (α 0.35, β 0.12, φ 0.90), run on month-deseasonalised values when ≥ ~2 years exist, with month factors clamped to 0.5–1.8 and values bounded to 0–100. The 80% band grows with horizon from residual error. A structural break invalidates the band; use it for planning ranges, not precise predictions.

---

## Sources

| Source | Endpoint | Keyless? | Notes |
|---|---|---|---|
| Google Trends | `trends.google.com` explore + widgets + RSS | Yes | Undocumented; aggressive rate limits; NID cookie session reused for 1 h |
| Google Autocomplete | `suggestqueries.google.com/complete/search` | Yes | Fast, stable; cached 24 h |
| Google News | `news.google.com/rss/search` | Yes | Edition-aware (`gl`, `hl`, `ceid`); ~100 items max |
| Wikipedia + Wikimedia | `*.wikipedia.org/w/api.php`, `wikimedia.org/api/rest_v1` | Yes | Descriptive User-Agent required; pageviews end yesterday UTC |
| Hacker News | `hn.algolia.com/api/v1/search` | Yes | `TRENDS_HN=0` disables |
| Bluesky | `api.bsky.app/xrpc/app.bsky.feed.searchPosts` | Yes | Public AppView; host configurable (`public.api.bsky.app` is blocked by some CDNs) |
| Lemmy | `lemmy.world/api/v3/search` | Yes | Relevance-filtered locally; host configurable |
| Mastodon | `mastodon.social/api/v1/timelines/tag/{tag}` | Yes | Public hashtag timeline; multi-word topics use the first content word |
| GitHub | `api.github.com/search/{repositories,issues}` | Yes, optional token | 10 searches/min unauthenticated, 30 with `TRENDS_GITHUB_TOKEN` |
| Stack Exchange | `api.stackexchange.com/2.3/search/advanced` | Yes | `stack_site` selects the site (`stackoverflow`, `coffee`, `cooking`, …) |
| arXiv | `export.arxiv.org/api/query` | Yes | Atom API; newest first; no citation counts |
| Reddit (optional) | `www.reddit.com/search.json` | Off by default | `TRENDS_REDDIT=1`; Reddit blocks many unauthenticated IPs with 403 |

Best-effort is a feature, not a bug: if one source fails, the others still return; failures appear in `errors[]` with `rate_limited`, `retry_after_s` and a short message that never contains request query strings or tokens.

**Tone** in social digests is a small lexicon heuristic (positive/negative word counts), not a trained sentiment model. News headlines and public posts are discovery leads; verify before quoting. Hacker News or social silence is neutral evidence, never negative.

---

## Rate limits and reliability

Google Trends is the fragile source: its API is undocumented and aggressively rate-limited. `trends-mcp` is built around that reality.

- **Separate lanes** — `trends`, `google_suggest`, `google_news`, `wikimedia`, `hn`, `github`, `stackexchange`, `arxiv`, `bluesky`, `lemmy`, `mastodon`, `reddit` each have their own spacing, jitter and 429 cooldown. A Trends 429 does not stop Autocomplete, News, Wikipedia, HN, social, developer or research calls. `trends` covers the Trends endpoints (explore/widgets/RSS/entity suggestions/categories) and shares one cooldown.
- **Cooldown** — on HTTP 429 the lane records `Retry-After` (or `TRENDS_COOLDOWN`, default 60 s, capped at 600 s) and fails fast for uncached calls in that lane. `trends_status` shows `cooling_down`, `retry_after_s` and the cooldown source/detail.
- **Stale-if-error** — expired cache rows are retained for `TRENDS_STALE_GRACE` (default 7 days) and served during rate limits or upstream failures. Results are labelled `_meta.stale_hits` / `stale_age_s` and a top-level warning, so the model knows the data is old.
- **Single-flight coalescing** — concurrent calls for the same cache key wait on a shard lock and re-check the cache, so parallel composites do not duplicate upstream requests.
- **Retries** — transient 5xx/transport errors retry with exponential backoff + jitter up to `TRENDS_RETRIES` (default 3). 429s are not retried; they start a cooldown immediately.
- **Session reuse** — the Google NID cookie is obtained once per process (1 h TTL) and reused; with proxies configured, Google traffic rotates across clients, each with its own cookie session.
- **Partial results** — composites record per-seed/per-stage errors and still return whatever succeeded. When Trends is cooling down, `discover_topics` skips remaining seeds and says exactly why.

Practical guidance:

1. Start composites with **one seed**. `discover_topics` needs 3 Google Trends HTTP calls per seed (explore, multiline, related queries), plus one session call on first use; the explore bundle is shared between the trend summary and related queries.
2. Run `validate_topic` on **one or two finalists**, not on a list. It uses up to 4 Google Trends HTTP calls (12-month web + 5-year seasonality).
3. If you see 429s, read `trends_status` and wait for the cooldown (Google's limit can outlast one cooldown after heavy use), reduce the number of seeds, or configure `TRENDS_PROXIES`.
4. `compare_channels` calls up to 5 channel bundles (10 HTTP calls); after a 429 the remaining channels are reported as `skipped` and the ones already fetched are kept.
5. `research_brief` is deliberately lazy: `depth="standard"` uses trend + related, 4 Autocomplete prefixes, News, cross-source pulse and a deterministic playbook. `depth="deep"` adds seasonality, channel momentum, GitHub and Stack Exchange.

---

## Configuration

All settings are environment variables (also honoured by stdio MCP client `env` blocks). Defaults are tuned for safety over speed.

| Variable | Default | Purpose |
|---|---|---|
| `TRENDS_DATA_DIR` | OS data dir | Directory for `trends.db` (alias: `TRENDS_CACHE_DIR`) |
| `TRENDS_CACHE` | `1` | `0`/`false` = in-memory SQLite only (no persistence) |
| `TRENDS_ARCHIVE` | `1` | `0` disables observation archive and snapshot writes (cache and the explicit watchlist still work) |
| `TRENDS_ARCHIVE_DAYS` | `365` | Observation/snapshot retention in days (1–3650) |
| `TRENDS_HL` | unset | Pin Trends/Autocomplete/question language (e.g. `en-US`); otherwise follows `geo` |
| `TRENDS_TZ` | `0` | Google Trends timezone offset in minutes (UTC) |
| `TRENDS_EXPLORE_TTL` | `900` | Trends explore/series/related/region cache seconds |
| `TRENDS_NEWS_TTL` | `900` | Google News and Hacker News cache seconds |
| `TRENDS_RSS_TTL` | `300` | Realtime trending feed cache seconds |
| `TRENDS_STATIC_TTL` | `86400` | Categories, entity suggestions, Autocomplete, Wikipedia cache seconds |
| `TRENDS_SOCIAL_TTL` | `900` | Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange, arXiv cache seconds |
| `TRENDS_GOOGLE_MIN_INTERVAL` | `3.0` | Min seconds between `trends` lane HTTP requests (before jitter) |
| `TRENDS_SUGGEST_MIN_INTERVAL` | `0.35` | Min seconds between Autocomplete requests |
| `TRENDS_NEWS_MIN_INTERVAL` | `0.5` | Min seconds between Google News requests |
| `TRENDS_WIKI_MIN_INTERVAL` | `0.5` | Min seconds between Wikimedia requests |
| `TRENDS_WEB_MIN_INTERVAL` | `1.0` | Min seconds between Hacker News requests |
| `TRENDS_SOCIAL_MIN_INTERVAL` | `0.6` | Min seconds between each social source's requests |
| `TRENDS_DEVELOPER_MIN_INTERVAL` | `1.0` | Min seconds between GitHub / Stack Exchange requests |
| `TRENDS_RESEARCH_MIN_INTERVAL` | `1.0` | Min seconds between arXiv requests |
| `TRENDS_JITTER` | `0.5` | Random extra spacing as a fraction of the lane interval |
| `TRENDS_RETRIES` | `3` | Retries for transient 5xx/transport errors (0–10) |
| `TRENDS_BACKOFF` | `1.5` | Exponential backoff factor |
| `TRENDS_HTTP_TIMEOUT` | `20` | Per-request timeout in seconds |
| `TRENDS_COOLDOWN` | `60` | Seconds to fail fast after a 429 when no `Retry-After` is sent; `0` disables unless the header is present |
| `TRENDS_COOLDOWN_MAX` | `600` | Upper bound for cooldown seconds |
| `TRENDS_STALE_FALLBACK` | `1` | Serve expired-but-retained cache data during rate limits/upstream failures, with flags |
| `TRENDS_STALE_GRACE` | `604800` | Seconds an expired cache row is retained for stale fallback (7 days) |
| `TRENDS_MAX_SERIES_POINTS` | `60` | Returned points per interest series (10–2000); analytics always use all points |
| `TRENDS_MAX_CACHE_ENTRIES` | `5000` | Bounded cache size; oldest entries evicted in batches |
| `TRENDS_PROXIES` / `TRENDS_PROXY` | unset | Comma-separated proxy URLs; Google traffic rotates across them (each with its own cookie jar) |
| `TRENDS_USER_AGENT` | unset | Override the browser UA used for Google web endpoints (API sources keep the descriptive app UA) |
| `TRENDS_GITHUB_TOKEN` | unset | Optional GitHub token (raises search limit from 10 to 30 req/min) |
| `TRENDS_HN` | `1` | `0` disables Hacker News lookups |
| `TRENDS_REDDIT` | `0` | `1` opts in to Reddit public search (often blocked with 403) |
| `TRENDS_BLUESKY_HOST` | `https://api.bsky.app` | Bluesky public AppView base URL |
| `TRENDS_LEMMY_HOST` | `https://lemmy.world` | Lemmy instance base URL |
| `TRENDS_MASTODON_HOST` | `https://mastodon.social` | Mastodon instance base URL |
| `TRENDS_HTTP_HOST` / `TRENDS_HTTP_PORT` | `127.0.0.1` / `8787` | Defaults for `--http`; `--host`/`--port` flags override |
| `TRENDS_LOG_LEVEL` / `RUST_LOG` | `warn` | Stderr logging filter (stdout is reserved for stdio MCP) |
| `TRENDS_TRENDS_BASE`, `TRENDS_SUGGEST_BASE`, `TRENDS_NEWS_BASE` | upstream hosts | Host overrides for mirrors/tests |
| `TRENDS_WIKIPEDIA_API_BASE` | unset | Optional Wikipedia API root; requests go to `{base}/w/api.php` instead of `https://{lang}.wikipedia.org/w/api.php` |
| `TRENDS_WIKIMEDIA_BASE` | `https://wikimedia.org` | Wikimedia REST base (pageviews) |
| `TRENDS_HN_BASE` | `https://hn.algolia.com` | Hacker News Algolia base |
| `TRENDS_GITHUB_BASE` | `https://api.github.com` | GitHub REST base |
| `TRENDS_STACKEXCHANGE_BASE` | `https://api.stackexchange.com` | Stack Exchange API base |
| `TRENDS_ARXIV_BASE` | `https://export.arxiv.org` | arXiv API base |

Config is validated at startup: invalid numbers, booleans or proxy URLs fail fast with an explicit message.

---

## Local storage, archive and watchlist

Everything lives in one SQLite file (`TRENDS_DATA_DIR/trends.db`) opened in WAL mode with a 5 s busy timeout and owner-only permissions (directory `0700`, file `0600` on Unix). It is safe to share the directory between a stdio server and an HTTP server.

Tables:

- `cache` — key, source, JSON value, stored/expires timestamps. Bounded by `TRENDS_MAX_CACHE_ENTRIES`; expired rows are retained for stale fallback then pruned.
- `observations` — fresh (non-cached, non-stale) results archived as they happen: `interest` summaries, `channel` summaries, `related_rising`, `related_top`, `breakout` (breakout rising queries), and question/related observations when applicable. Duplicate observations of the same kind/subject/geo/seed within one hour are collapsed. Spam-like queries are never archived as breakouts.
- `snapshots` — per seed/geo/timeframe JSON snapshots used by `what_changed` and `watchlist_digest`, stored at most once every 6 hours per key.
- `watchlist` — topic (normalised unique), geo, notes, created time.
- `meta` — reserved for internal bookkeeping.

**How the archive fills.** Only fresh upstream fetches are recorded; cache hits and stale fallbacks are not new observations. That means `trend_history`, `recurring_topics` and `what_changed` become more useful the more you use discovery, validation and weekly reviews. `what_changed` is the easiest way to build a regular cadence: run it weekly per seed; the first run records a baseline and returns `first_seen` plus a `rerun_date`.

**Archive-only tools.** `trend_history`, `recurring_topics`, `watchlist_list`, `trends_status` and `what_changed(refresh=false)` make zero network requests. `trends://status` does too.

**Privacy.** No telemetry, no accounts, no analytics. Requests go only to the source hosts listed above. Your watchlist and archive never leave the machine. `cache_clear` never deletes the archive, snapshots or watchlist. To opt out of automatic archive/snapshot persistence, set `TRENDS_ARCHIVE=0` (the watchlist you create explicitly still persists); to opt out of all persistence, set `TRENDS_CACHE=0`.

---

## CLI

```bash
trends-mcp                       # MCP over stdio (default)
trends-mcp serve                 # same, explicit
trends-mcp serve --http          # Streamable HTTP at 127.0.0.1:8787/mcp
trends-mcp serve --http --host 127.0.0.1 --port 9000
trends-mcp doctor                # JSON: config, storage, 32 tools, live status (no network)
trends-mcp tools                 # JSON catalogue of tools and input schemas
trends-mcp cache stats           # cache + archive stats
trends-mcp cache clear           # remove expired cache rows
trends-mcp cache clear --all     # remove all cached payloads (archive kept)
trends-mcp --version
```

---

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                       # 66 offline tests: 52 unit, 12 mock-upstream composites, 2 stdio MCP protocol
cargo build --release
```

The offline suite includes:

- analytics gold tests (OLS/Theil–Sen recovery, Mann–Kendall, lifecycle, thin-data rules, level shifts, shared-artifact flags, seasonality, forecast bands)
- validation, text normalisation, localised prefixes, question realness, tone, spam/off-topic heuristics
- cache coalescing, stale-if-error fallback, lane cooldown isolation, database CRUD, snapshot gap limits
- snapshot diff tests (new/promoted/cooled/dropped/moved-to-top/direction flip/lifecycle change)
- archive history and recurring-episode tests seeded from synthetic observations
- 12 composite integration tests against a local mock of all 11 upstreams: explore-bundle reuse/cache hits, series parsing, `compare_keywords` challenger logic, related-query filtering and questions, `discover_topics` scoring/filtering/coverage/off-topic/exclusion, localised question mining, seasonality + forecast, regions/entities/categories/trending/news parsing, `validate_topic` across all five verdicts plus null/schedule/update paths, `aeo_opportunities` cluster scoring/coverage gating, `cross_source_pulse` + focused source tools, and `research_brief` standard/deep + Markdown
- a real `trends-mcp` child process over stdio: handshake, `tools/list` (32), `prompts/list` (6), `resources/list` (5), resource read, prompt render, local tools, validation errors

A live source probe (hits real upstreams; may report Google 429s without failing the process):

```bash
cargo run --example live_sources
```

Project layout:

```
src/
  main.rs            CLI (serve, doctor, tools, cache)
  lib.rs             crate exports
  server.rs          rmcp tool router, prompts, resources, instructions
  transport.rs       stdio + Streamable HTTP
  params.rs          input schemas shared by MCP and service
  service/           tool logic (trends_tools, sources_tools, archive_tools)
  sources/           trends, autocomplete, google_news, wikipedia, hackernews,
                     social, developer, research, rss parsers
  analytics.rs       OLS, Theil–Sen, Mann–Kendall, lifecycle, seasonality, forecast
  text.rs            normalisation, angles, localised prefixes, realness, tone
  engine.rs          HTTP pool, lanes, cooldowns, retries, cache, CallCtx, health
  db.rs              SQLite cache/archive/snapshots/watchlist
  config.rs          settings, geo→language, known shifts
  error.rs           model-safe errors
docs/                resources served over MCP
tests/mcp_protocol.rs end-to-end stdio protocol test
examples/live_sources.rs live upstream probe
```

CI runs fmt, clippy with warnings as errors, the full offline test suite and a release build on Linux; development and testing are also done on macOS, and tagged releases build Linux, Apple Silicon macOS and Intel macOS binaries plus a container image (`.github/workflows/release.yml`).

See [`AGENTS.md`](AGENTS.md) for the architecture and contribution rules, [`SKILL.md`](SKILL.md) for an agent-ready operating playbook and [`llms-install.md`](llms-install.md) for copy-paste client setup.

---

## Limitations and responsible use

- Google Trends, Autocomplete, Google News, Google's realtime feed and the social endpoints are public but **undocumented**; they may change, rate-limit or disappear. `trends-mcp` is not affiliated with Google, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange, arXiv or Wikimedia.
- Google Trends quota is real. A 429 is reported with a cooldown and retry time; do not hammer it. Respect each service's terms and robots policies; you are responsible for how you use the data.
- Interest is relative, not volume. Forecasts are statistical extrapolations, not guarantees. Seasonality needs three full years. Scores are transparent heuristics, not ranking probabilities.
- Coverage, authority and tone signals are deliberately modest and labelled; they help you ask better questions, not replace editorial judgement.
- Social APIs are best-effort: Bluesky search may be incomplete, Lemmy is filtered locally, Mastodon hashtags only match a single tag, and Reddit is off by default because it blocks many unauthenticated IPs.
- `research_brief` generates deterministic structure (titles/outline/FAQ) from data, not prose. Always verify facts, dates and quotes before publishing; never invent a statistic or quotation.

---

## Contributing

Issues and PRs are welcome. Keep changes small and evidence-backed:

1. Run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test`.
2. Add or update tests for analytics, validation, archive and protocol behaviour.
3. Keep upstream traffic inside `sources/` and reuse `Engine::cached` + `http_text` so rate limiting, caching, stale fallback and health tracking stay consistent.
4. Update this README, `SKILL.md`, docs guides and tool descriptions when behaviour changes.

## License

MIT © 2026 sakoora0x. See [LICENSE](LICENSE).
