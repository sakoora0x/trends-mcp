# Metrics, scoring and caveats

Everything here applies to Google Trends series unless stated otherwise. Trend values are **relative 0–100 interest**, not search volume. They are relative to the peak across the keywords and window in the same request.

## Series summary (`summary.<keyword>`)

| Field | Meaning |
|---|---|
| `mean`, `median`, `latest` | Level descriptors on the 0–100 scale |
| `peak`, `trough`, `min`, `max` | `{value, date}` extremes |
| `direction` | Overall window direction (`rising`/`falling`/`stable`). Full-window slope blends OLS and robust Theil–Sen; classified when the normalized change exceeds 10% |
| `slope_per_day` | Per-day slope used for `direction` |
| `direction_now` | Recent direction over the last up-to-8 points: `rising` if `slope_30d_pct > 6`, `falling` if `< -6`, else `stable` |
| `slope_30d_pct` | Recent slope expressed as % change per 30 days relative to the recent mean |
| `change_pct` | Full-window normalized change |
| `recent_change_pct` | Last up-to-8-point mean vs the prior equal-length window |
| `growth_pct` | First third vs last third of the window |
| `growth_3m` / `growth_12m` | Last 90/365 days vs preceding 90/365 days; only when enough history exists |
| `r2`, `r2_now` | Fit quality of the overall and recent linear slopes |
| `mk_tau`, `mk_p` | Mann–Kendall trend correlation and two-sided p-value (tie-corrected normal approximation) |
| `volatility` | Standard deviation divided by mean |
| `consistency` | Share of adjacent steps that were non-decreasing |
| `nonzero_share`, `thin_data` | Coverage/sparsity flags; `thin_data` when fewer than 5 non-zero points, a non-zero share under 30%, or a peak under 8 |
| `lifecycle` | `{stage, action, reason, note?}` |
| `level_shift` | Detected sustained step: `date`, `before`, `after`, `step_pct`, `direction`, `t_stat`, `likely_artifact`, `note` |
| `warnings` | Codes such as `thin_data`, `level_shift`, `likely_artifact`, `low_resolution` |
| `insight` | Plain-English summary generated deterministically from the fields |

## Lifecycle stages

| Stage | Typical rule | Action |
|---|---|---|
| `emerging` | Recent slope > 8% per 30 days, recent ahead of prior, near the period high, low prior base | Publish early |
| `accelerating` | Recent slope > 8% and recent > prior, or turning up on a stable base | Publish now |
| `peaking` | Peak in the last 20% of the window, last 3 points within 15% of peak, slope ≤ 6% | Publish if relevant, plan refresh |
| `declining` | Recent slope < −8%, or recent < prior × 0.78 with negative slope | Refresh or deprioritise |
| `evergreen` | Volatility < 0.30 and no decisive slope, mean ≥ 10 (or stable fallback) | Durable resource |
| `dormant` | Recent mean < 4, or low non-zero share with recent < 8 | Do not prioritise |
| `volatile` | Volatility > 0.65 with no clear slope | Watch; narrow the query |
| `unknown` | Fewer than 6 points or < 170 days, or not enough history | Use `today 12-m` |

A short spike moves `direction_now` but not the lifecycle stage. Twelve months cannot distinguish a genuinely new topic from a seasonal one: use `seasonality` or `validate_topic` (5 years).

## Level shifts and artifacts

A split search finds the strongest sustained step (minimum 3 standard errors, magnitude at least max(8, 40% of the mean)). If the same date steps in multiple keywords in one response, or falls within a week of a known source shift (for example `2026-07-12`), the shift is marked `likely_artifact`. Judge growth after the step, not across it.

## Seasonality

Requires at least three full calendar years with non-zero data. Monthly means are indexed to 100 = overall average. `seasonal_strength` is between-month variance / total variance (0–1). `peak_months` lists the top three; `peak_window_start` walks back through adjacent strong months (≥ 94% of peak); `publish_by` is 42 days before the window starts. `in_peak_now` checks whether today falls inside the peak window. `next_peak.expected_start` rolls to the next year once the peak is more than 45 days past.

## Forecast

Damped Holt linear trend: level α 0.35, trend β 0.12, damping φ 0.90. With ≥ 700 days and step ≤ 8 days, values are divided by month factors (clamped 0.5–1.8) before fitting and multiplied back afterwards. Output points follow the median cadence (capped at 60 steps); values and bands are clamped to 0–100. The 80% band is ±1.28 × residual std × √h × seasonal factor. Confidence is `medium` when residual std ≤ 6 and mean absolute residual ≤ 5, else `low`. Structural breaks invalidate the model; use it for planning ranges only.

## Coverage labels (`site_queries`)

Queries the site already ranks for or has pages about are compared on content tokens (stopwords removed). `covered` when every candidate token is in a site query or Jaccard ≥ 0.75; `partial` for partial overlap (Jaccard ≥ 0.34, subset, or ≥ 60% of the smaller token set); otherwise `gap`. Without `site_queries` the label is `unknown`.

## Score breakdowns

**`discover_topics`** (0–100):
- signal (35): breakout 35; rising 22 + min(8, growth/30); top 10 + min(8, value/12.5)
- seed momentum (25): recent slope mapped from −15…+30% per 30 days; neutral 10 when trend context is unavailable; ×0.6 on thin seed data
- seed lifecycle (15): accelerating/emerging 15, evergreen 10, peaking/unknown 8, volatile 5, declining/dormant 0
- recurrence (10): +5 per additional seed sharing the candidate, up to 10
- intent (10): how-to/comparison 10, definition/verdict/listicle 8, news 7, unclassified 4
- long-tail (5): 3–5 words 5, 6+ words 4, 2 words 3, 1 word 1
- off-topic penalty (−15) for a multi-word seed with zero shared content words

**`aeo_opportunities`** (0–100): demand (30; seed level + momentum, thin capped at 6, unavailable 8), news freshness (25; 7-day and 30-day article counts, unavailable 8), authority (15; exact Wikipedia 15, related 7, none 3), gap (20; gap 20, partial 12, covered 0, unknown 10), citability (10; by angle).

**`validate_topic`** opportunity score (0–100): demand (25; mean and momentum), timing (20; write_now 20, update_existing 16, schedule 14, watch 6, skip/null 0), gap (15; gap 15, partial 10, covered 3, unknown 8), supporting evidence (15; four binary signals), news freshness (10). The verdict is rule-driven, not a threshold on this score.

## `validate_topic` rules

- Missing/unreadable 12-month web series → `verdict: null` + `verdict_reason`; not a no.
- Thin data → `watch`, confidence `low`, never `skip`.
- Covered by `site_queries` → `update_existing`.
- Strong seasonality (strength ≥ 0.28): inside peak and not falling → `write_now`; inside peak but falling → `watch`; outside peak → `schedule` with `publish_by`.
- Declining/dormant → `skip`, unless strong supporting signals (≥ 5 news articles in 7 days, HN ≥ 200 points, or social engagement ≥ 300) → `watch`.
- Peaking: falling now → `watch`; otherwise `write_now`.
- Emerging/accelerating → `write_now`. Evergreen → `write_now` (refresh recommendation in `next_step`). Volatile/unknown → `watch`.
- Confidence: high for clean, consistent, statistically notable series with supporting signals (or a strong accelerating/emerging trend with one support); low for thin/missing; otherwise medium.

## Tone and attention

Social tone is a lexicon score: `(positive words − negative words) / matched words`, label `positive` ≥ 0.25, `negative` ≤ −0.25, else `mixed/neutral`. Source attention labels (`high`/`moderate`/`low`/`none`) are transparent thresholds over raw counts, points, stars, votes or engagement; they are not comparable across platforms and are never summed.

## Error and partial-result model

- Validation problems raise MCP tool errors beginning `invalid argument:` with actionable text.
- Rate limits and upstream failures in a composite go into `errors[]`/`source_reports`, not a crash.
- Clamped `limit`/window values appear in `_meta.warnings`.
- Served stale cache data is flagged with `_meta.stale_hits` and `stale_age_s`.
