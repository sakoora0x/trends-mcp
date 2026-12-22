---
name: trends-mcp
description: Use trends-mcp to decide what to write, when to publish, and which evidence to cite. Combines Google Trends, Autocomplete, News, Wikipedia, Hacker News, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv behind 32 MCP tools.
---

# trends-mcp agent skill

Use this skill whenever the user asks what to write about, whether a topic is worth covering now, which content format or channel to use, who already covers a topic, what people are asking, or what changed since last week.

## Core rules

1. **Start with one seed.** Broad lists are rate-limit bait. `discover_topics` takes 1–5 seeds; use one (two if comparing), then expand the strongest.
2. **Trends values are relative 0–100, not volume.** Compare shapes and growth, never absolute levels across requests. Rising/Breakout values are growth, not size.
3. **Use `direction_now` for "now".** `direction` describes the whole window. A rising year can be falling this month.
4. **Quote the evidence, don't recompute it.** Use `insight` sentences, `score_breakdown`, `verdict`, `reasons`, `timing.publish_by` and `headline` as returned. Do not invent numbers, quotes or dates.
5. **A null verdict is not a no.** In `validate_topic` it means the required trend read was unavailable (rate limit/no data); report `verdict_reason`, attach what evidence exists, and retry or validate a broader term.
6. **Thin data never yields skip.** Treat low-volume series as low confidence.
7. **Respect rate limits.** If a call returns a 429/cooldown, stop calling that lane, read `_meta.rate_limited` or `trends_status`, and continue with independent or archive-only tools. Never hammer.
8. **Only touch local state when asked.** `watchlist_add/remove` and `cache_clear` write locally; snapshots and archive are automatic bookkeeping.
9. **Check coverage before recommending a duplicate.** Pass `site_queries` when the user has Search Console data or page titles; `covered` means `update_existing`, not `write_now`.
10. **Be explicit about missing data.** Use `errors`, `reason`, `warnings`, `_meta.stale_hits` and say what could not be answered.

## Play 1 — Blog ideas from a topic

1. `discover_topics(seed_keywords=[most specific seed], geo, timeframe="today 12-m", site_queries?, exclude_covered=false)`
   Read `ranked`, `questions`, `filtered_out`, `seed_reports` and `errors`. Prefer a mix: one breakout/rising bet, one evergreen practical angle, one question-led AEO piece.
2. `mine_questions(seed=<strongest seed>, geo, limit=20)`
   Use strong questions for H2/FAQ headings; `weak: true` items need corroboration.
3. `compare_keywords(keywords=[3–5 finalist terms], timeframe="today 12-m", geo)`
   Follow `winner`, `rows[].role` and `content_implication`. Quote `winner_reason`.
4. `validate_topic(topic=<top finalist>, geo, site_queries?)`
   Follow the verdict. If `schedule`, quote `timing.publish_by` and the peak window. If `update_existing`, produce a refresh plan, not a new post.
5. Optional: `aeo_opportunities(seeds=[1–2], geo, site_queries, exclude_covered=true, prefix_budget=6)` for gap clusters; `news_coverage` for publishers to quote; `compare_channels` for format.

Deliver per idea: working title, angle, target keyword, 2–3 questions answered, the signal (numbers or tool insight), publish timing, one-line rationale, and what data was unavailable.

## Play 2 — Research a topic deeply

Call `research_brief(topic, audience, geo, site_queries?, format="markdown", depth="standard")`.

- Use `executive_summary`, `recommendation`, `angles`, `questions`, `news`, `cross_source`, `playbook`, `errors` and `report_markdown` directly.
- Switch to `depth="deep"` only if seasonality, channel momentum, GitHub or Stack Exchange could change the decision; it costs extra request-heavy calls.
- After the brief, run `validate_topic` on the top angle before committing to publish timing. The brief itself does not replace the go/no-go verdict.
- Evidence checklist: one dated statistic with source, one attributed quote (never invented), direct answer in 40–60 words, FAQ in the audience's wording, visible last-updated date and refresh trigger.

## Play 3 — Is this topic worth writing now?

Call `validate_topic(topic, geo, site_queries?, include_social=true)`.

| Verdict | Response |
|---|---|
| `write_now` | Build the piece now; cite `headline`/`reasons`; schedule a refresh from `next_step` |
| `schedule` | Put it on the calendar for `timing.publish_by`; explain the seasonal window |
| `update_existing` | Refresh the page your site already has; list what to add |
| `watch` | Explain what is missing or conflicting; suggest a follow-up date or broader term |
| `skip` | Say why; offer alternative rising queries from `discover_topics` or `related_queries` |
| `null` | Not a no: report `verdict_reason`, share attached evidence, retry later |

Useful follow-ups: `related_queries` for angles, `news_coverage` for saturated vs open coverage, `wiki_attention` for a definition anchor, `hacker_news`/`social_pulse` for audience language, `compare_channels` for format.

## Play 4 — Weekly review

1. `what_changed(seeds, geo, since_days=7, refresh=true)`.
   - `first_run: true`: report `first_seen` as current state, not changes; tell the user the `rerun_date`.
   - Quote `baseline_note` if the baseline is older than a week.
   - Read `new_breakouts`, `promoted` (act now), `new_rising` (consider), `cooled`, `dropped`, `direction_flip`, `lifecycle_change`.
2. Before retiring any `dropped`/`cooled` topic: `interest_over_time([item], timeframe="today 12-m", geo)`. Retire only if `direction_now` is falling and no seasonal explanation applies; otherwise refresh. If `level_shift.likely_artifact`, judge the curve after the step.
3. `seasonality` for rising evergreen/recurring candidates; use `publish_by`.
4. `compare_channels` for up to 3 candidates; `all_declining` means refresh, not a new format bet.
5. `aeo_opportunities` for answered-question gaps.
6. `recurring_topics` (free) for durable pages; `trend_history` (free) for familiar items.
7. If a watchlist exists, `watchlist_digest` is the faster path: act on `high`, review `medium`, ignore quiet unless asked.

Output sections: **Publish now**, **Plan for <date>**, **Refresh**, **Retire** (only confirmed falling). For each: title, target keyword, format, evidence type, signal (quote tool words/numbers), date. Say what the archive cannot answer yet.

## Play 5 — Newsjacking

1. `trending_now(geo, max_articles=3, limit=25, topic_filter?)`.
2. Drop `suspect: true` items. Keep only trends with credible linked headlines that fit the beat.
3. For the best 1–2: `news_coverage`, `wiki_attention`, and `validate_topic` if there is a durable topic underneath.
4. Separate **fade** (gone in 24 h) from **lasting** (deserves a durable page). Produce a 30-minute plan: headline, five H2s, three FAQs, one original data point to add, distribution, and what not to claim yet.

## Play 6 — AEO / answer-engine gaps

`aeo_opportunities(seeds=[1–2], geo, timeframe="today 3-m", limit=10, site_queries, exclude_covered=true, prefix_budget=6)`

- Clusters are seed × angle with questions, related rising queries, trend, news and Wikipedia evidence.
- Quote `score_breakdown` reasons, not the raw score alone.
- Prefer `gap` clusters; `partial` still has unanswered questions; `covered` is a refresh candidate.
- Pair with `answer_brief` or `content_brief` prompts to draft.

## Play 7 — Curate and monitor a watchlist

- `watchlist_add(topic, geo, notes)` for each tracked topic.
- `watchlist_digest(since_days=7, refresh=true, limit=20)`:
  - `high`: new breakout/promotion, improving lifecycle/direction, or a refresh failure — investigate now.
  - `medium`: new rising or cooling signals — review, confirm falling demand before retiring.
  - `low`: quiet or baseline.
- Start with a small watchlist (2–5 topics); each refreshed item makes up to 4 Google Trends calls. Snapshots are saved at most once per 6 hours per seed/geo/timeframe, so same-day reruns reuse the baseline.

## Interpreting specific fields

- `lifecycle`: `emerging`/`accelerating` → publish; `peaking` → publish if still rising or refresh; `declining`/`dormant` → refresh/skip; `evergreen` → durable resource; `volatile` → narrow the question; `unknown` → use a longer window.
- `score_breakdown`: every ranking is explainable; cite the top two components when recommending.
- `coverage`: `gap` = no matching site coverage; `partial` = overlapping coverage, deeper angle exists; `covered` = update existing; `unknown` = no site_queries supplied.
- `level_shift` / `likely_artifact`: a step, not a spike; growth across it may be a data artifact, especially if shared by keywords or near a `known_source_shifts` date.
- `stale_hits` in `_meta`: some data came from expired cache during a rate limit; say so when it matters.
- `tone`: lexicon heuristic only; do not present it as a trained sentiment model.
- `errors[]`: partial failures; distinguish rate limits (`retry_after_s`) from no-data.

## Never do

- Never invent statistics, dates, quotes, publishers, URLs or verdicts.
- Never present `score` as traffic or ranking probability.
- Never recommend publishing from a single Breakout query without checking its size/direction (`interest_over_time` or `validate_topic`).
- Never treat Hacker News/social silence as negative evidence.
- Never claim Wikipedia has no article when only a related hit was returned — call it a related suggestion and verify.
- Never hammer Google Trends after a 429; use `trends_status` and wait for the cooldown.
