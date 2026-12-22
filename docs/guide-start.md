# trends-mcp — start here

`trends-mcp` is a keyless, local-first trend-intelligence MCP server. It combines Google Trends, Google Autocomplete, Google News, Wikipedia, Hacker News, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv.

## Pick a workflow

| Goal | Calls, in order |
|---|---|
| Blog / content ideas from a topic | `discover_topics` (1 seed) → `mine_questions` → `compare_keywords` (finalists) → `validate_topic` (top 1–2) → optional `news_coverage`, `compare_channels`, `aeo_opportunities` |
| One-shot research brief | `research_brief(topic, format="markdown")` → `validate_topic(top angle)` → optional `depth="deep"` if seasonality/channels/developer sources could change the decision |
| Is this topic worth writing now? | `validate_topic(topic, geo, site_queries)` — read `verdict`, `confidence`, `headline`, `reasons`, `next_step`, `timing` |
| Find answer-engine gaps | `aeo_opportunities(seeds=[1–2], site_queries=[...], exclude_covered=true)` |
| Weekly monitoring | `what_changed` (first run records a baseline and `rerun_date`) → later runs for new/promoted/cooled/dropped changes → `interest_over_time` before retiring anything → `recurring_topics` for durable pages |
| Realtime newsjacking | `trending_now` (with `topic_filter`) → `news_coverage` on the best 1–2 fits → `validate_topic` if there is a durable topic underneath |
| Voice of customer / breadth | `cross_source_pulse` or the focused tools `social_pulse`, `developer_pulse`, `research_pulse`, `hacker_news` |
| Curated watchlist | `watchlist_add` topics → `watchlist_digest` weekly → drill into the per-topic report |

## Tool map

- **Google Trends**: `interest_over_time`, `compare_keywords`, `related_queries`, `related_topics`, `interest_by_region`, `suggest_keywords`, `trending_now`, `list_categories`, `seasonality`, `compare_channels`, `forecast_interest`, `mine_questions`.
- **Composites**: `discover_topics`, `aeo_opportunities`, `validate_topic`, `research_brief`.
- **Cross-source**: `news_coverage`, `wiki_attention`, `hacker_news`, `social_pulse`, `developer_pulse`, `research_pulse`, `cross_source_pulse`.
- **Local memory**: `what_changed`, `trend_history`, `recurring_topics`, `watchlist_add`, `watchlist_list`, `watchlist_remove`, `watchlist_digest`.
- **System**: `trends_status`, `cache_clear`.

Supported `timeframe` values: `now 1-H`, `now 4-H`, `now 1-d`, `now 7-d`, `today 1-m`, `today 3-m`, `today 12-m`, `today 5-y`, `all`, or `"YYYY-MM-DD YYYY-MM-DD"`. Lifecycle stages need at least six months, so use `today 12-m` or longer for `discover_topics` (its default), `interest_over_time` and `forecast_interest`.

`geo`: `""` = worldwide, ISO country like `US`/`BR`/`DE`, or region like `US-CA`. Language follows `geo` unless `TRENDS_HL` is set.

## Budgeting requests

- Start with **one seed**. `discover_topics` makes 3 Google Trends HTTP calls per seed (explore, multiline, related queries) plus a one-time session call; the trend summary and related queries share one explore bundle.
- `validate_topic` makes up to 4 Google Trends HTTP calls (12-month web + 5-year seasonality) plus best-effort News, Wikipedia, HN and social calls. Use it on finalists.
- `mine_questions` makes up to 16 quick Autocomplete calls on a separate lane; `prefix_budget` controls `aeo_opportunities`.
- `research_brief` standard depth stays lean; `depth="deep"` adds seasonality, channels (up to 10 Trends HTTP calls) and developer sources.
- If a call returns a rate-limit error, read `_meta.rate_limited` (or call `trends_status`). Cached and stale data remain available; other lanes keep working.

## Envelope

Every result contains `schema_version`, `generated_at`, `server_version`, `_meta`. `_meta` includes `tool`, `elapsed_ms`, `requests_made`, `cache_hit`, `cache_hits`, `cache_misses`, and when relevant `sources_touched`, `stale_hits`, `stale_age_s`, `rate_limited`, `warnings`.

Empty results explain themselves with a `reason` or `insight`. Partial failures appear in `errors[]`, and clamped inputs appear in `_meta.warnings`. Never invent data that the tool did not return.

## MCP prompts and resources

Prompts: `blog_ideas_from_trends`, `content_brief`, `answer_brief`, `weekly_review`, `trend_jacking_brief`, `research_to_post`.

Resources: `trends://guide/start` (this page), `trends://guide/metrics`, `trends://guide/sources`, `trends://guide/skill`, `trends://status`.
