# Data sources and reliability

`trends-mcp` uses public, keyless endpoints. Google Trends and the social endpoints are undocumented; anything can change or rate-limit. Nothing here is affiliated with or endorsed by the upstream providers.

| Source | What it provides | Lane | Default spacing | Cache | Caveats |
|---|---|---|---|---|---|
| Google Trends | Explore widgets: interest over time, regions, related queries/topics; entity suggestions; categories; realtime RSS | `trends` | 3.0 s + 0–50% jitter | 15 min explore; 5 min RSS; 24 h static | Most fragile source. Quota limited; 429 cooldowns. Explore bundle shared between trend + related queries when windows match |
| Google Autocomplete | Question / keyword completions (`client=firefox`) | `google_suggest` | 0.35 s | 24 h | Fast and stable; cached aggressively |
| Google News | Edition-aware RSS search | `google_news` | 0.5 s | 15 min | ~100 items max per feed; titles stripped of ` - Publisher` suffix |
| Wikipedia + Wikimedia | Search, exact-title check, daily pageviews | `wikimedia` | 0.5 s | 24 h | Descriptive UA sent; pageviews end yesterday UTC; 404 pageviews → empty |
| Hacker News | Story search via Algolia | `hn` | 1.0 s | 15 min | Disabled with `TRENDS_HN=0`; silence is neutral |
| Bluesky | Public post search (`app.bsky.feed.searchPosts`) | `bluesky` | 0.6 s | 15 min | Uses `api.bsky.app` (not `public.api.bsky.app`, which some CDNs block); host configurable |
| Lemmy | Post search on a public instance | `lemmy` | 0.6 s | 15 min | Search is loose; locally relevance-filtered; host configurable |
| Mastodon | Public hashtag timeline | `mastodon` | 0.6 s | 15 min | One hashtag per query; multi-word topics use the first content word; host configurable |
| GitHub | Repository and issue/PR search | `github` | 1.0 s | 15 min | 10 searches/min unauthenticated; optional `TRENDS_GITHUB_TOKEN` raises to 30 |
| Stack Exchange | Advanced question search | `stackexchange` | 1.0 s | 15 min | `quota_remaining` reported; site slug selects the community |
| arXiv | Atom API paper search | `arxiv` | 1.0 s | 15 min | No citation counts; field-specific; slow-moving |
| Reddit (optional) | Public post search | `reddit` | 0.6 s | 15 min | Off by default (`TRENDS_REDDIT=1`); Reddit often returns 403 to unauthenticated IPs |

## Lanes, retries and cooldowns

- Every request goes through a lane with a minimum interval plus random jitter. Lanes are independent, so a Google Trends 429 does not block Autocomplete, News, Wikipedia, HN, social, developer or research calls.
- On HTTP 429 the lane enters cooldown for `Retry-After` seconds if present, otherwise `TRENDS_COOLDOWN` (default 60 s), capped at `TRENDS_COOLDOWN_MAX` (600 s). Uncached calls on that lane fail fast with `retry_after_s`; cached and retained stale rows remain available.
- Google's quota can outlast a single cooldown after heavy use. If you keep seeing 429s, wait, use fewer seeds, or configure `TRENDS_PROXIES`.
- Transient 5xx and transport errors retry up to `TRENDS_RETRIES` (default 3) with exponential backoff × `TRENDS_BACKOFF` plus jitter. 429s are not retried.
- The Google session cookie (NID) is reused for 1 h per client. With proxies configured, Google traffic rotates across clients, each with its own cookie jar.

## Cache and stale fallback

- Fresh cache hits are returned with no network request (`_meta.cache_hits`).
- Concurrent misses for the same key are coalesced: one fetch runs, waiters re-check and reuse the result.
- Expired rows are retained for `TRENDS_STALE_GRACE` (default 7 days). If a fresh fetch fails with a rate limit, upstream error or decode error, the retained copy is served and flagged (`_meta.stale_hits`, `stale_age_s`, warning). Validation errors never use stale data.
- Cache rows are capped at `TRENDS_MAX_CACHE_ENTRIES` and evicted oldest-first in batches.
- `TRENDS_CACHE=0` makes the database in-memory only.

## Archive and snapshots

- Only fresh fetches (cache misses that succeed without stale fallback) are recorded as observations.
- Observation kinds: `interest`, `channel`, `related_rising`, `related_top`, `breakout`, `question` (where applicable). Duplicate observations of the same kind/subject/geo/seed within one hour are collapsed.
- Spam-like queries are excluded before archiving breakouts.
- Snapshots used by `what_changed` and `watchlist_digest` are stored at most once every 6 hours per seed/geo/`today 3-m`.
- `TRENDS_ARCHIVE=0` disables automatic observation and snapshot writes. The explicit watchlist still works.
- `trend_history`, `recurring_topics`, `watchlist_list`, `trends_status` and `what_changed(refresh=false)` make zero network requests.

## Mirrors and host overrides

Every upstream host is configurable for self-hosted mirrors and tests: `TRENDS_TRENDS_BASE`, `TRENDS_SUGGEST_BASE`, `TRENDS_NEWS_BASE`, `TRENDS_WIKIPEDIA_API_BASE`, `TRENDS_WIKIMEDIA_BASE`, `TRENDS_HN_BASE`, `TRENDS_GITHUB_BASE`, `TRENDS_STACKEXCHANGE_BASE`, `TRENDS_ARXIV_BASE`, `TRENDS_BLUESKY_HOST`, `TRENDS_LEMMY_HOST` and `TRENDS_MASTODON_HOST`. The mock-upstream integration suite uses these to exercise every tool without touching the real network.

## Error messages

Errors shown to the model are short and safe: upstream request failures report the source and status or a sanitized transport reason, never full query strings (which can contain Google tokens). Validation errors name the offending field and the accepted range. Decode errors say the response was not JSON and never echo raw payloads.
