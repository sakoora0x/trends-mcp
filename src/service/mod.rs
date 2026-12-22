//! Tool logic, independent of the MCP transport. Every public method takes a
//! shared `CallCtx` and returns `(content, meta)`-ready values; the MCP layer adds
//! `schema_version`, `generated_at` and `_meta` via [`finish`].

pub mod archive_tools;
pub mod sources_tools;
pub mod trends_tools;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use chrono::{Datelike, NaiveDate};
use serde_json::{Value, json};

use crate::analytics::{SeriesSummary, round1};
use crate::config::{APP_VERSION, SCHEMA_VERSION, Settings};
use crate::engine::{CallCtx, Engine};
use crate::error::{AppError, Result};
use crate::sources::hackernews::HnStory;
use crate::sources::rss::NewsArticle;
use crate::sources::social::SocialPost;
use crate::sources::trends::{RelatedQueries, SeriesData};
use crate::sources::wikipedia::{Pageviews, WikiSearch};
use crate::text::{content_tokens, normalize_query, tone};
use crate::util::{iso_from_unix, now_iso};

#[derive(Clone)]
pub struct Service {
    pub engine: Engine,
}

impl Service {
    pub fn new(engine: Engine) -> Self {
        Self { engine }
    }

    pub fn settings(&self) -> &Settings {
        self.engine.settings()
    }
}

/// Attach envelope fields to any tool result object.
pub fn finish(ctx: &CallCtx, mut data: Value) -> Value {
    if let Some(obj) = data.as_object_mut() {
        obj.insert("schema_version".into(), json!(SCHEMA_VERSION));
        obj.insert("generated_at".into(), json!(now_iso()));
        obj.insert("server_version".into(), json!(APP_VERSION));
        obj.entry("_meta").or_insert_with(|| ctx.meta());
        data
    } else {
        json!({
            "schema_version": SCHEMA_VERSION,
            "generated_at": now_iso(),
            "server_version": APP_VERSION,
            "result": data,
            "_meta": ctx.meta(),
        })
    }
}

// ---------------------------------------------------------------------- validation

pub fn clean_keyword(raw: &str, field: &str) -> Result<String> {
    let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return Err(AppError::validation(format!("{field} must not be empty")));
    }
    if cleaned.chars().count() > 160 {
        return Err(AppError::validation(format!(
            "{field} must be 160 characters or fewer"
        )));
    }
    if cleaned.chars().any(|c| c.is_control()) {
        return Err(AppError::validation(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(cleaned)
}

pub fn clean_keywords(raw: &[String], min: usize, max: usize, field: &str) -> Result<Vec<String>> {
    if raw.len() < min || raw.len() > max {
        return Err(AppError::validation(format!(
            "{field} must contain between {min} and {max} search terms (got {})",
            raw.len()
        )));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (i, item) in raw.iter().enumerate() {
        let cleaned = clean_keyword(item, &format!("{field}[{i}]"))?;
        let norm = normalize_query(&cleaned);
        if !seen.insert(norm) {
            return Err(AppError::validation(format!(
                "{field} contains a duplicate term: {cleaned:?}"
            )));
        }
        out.push(cleaned);
    }
    Ok(out)
}

pub fn clean_geo(raw: &str) -> Result<String> {
    let geo = raw.trim().to_ascii_uppercase();
    if geo.is_empty() {
        return Ok(geo);
    }
    let ok = if let Some((country, region)) = geo.split_once('-') {
        country.len() == 2
            && country.chars().all(|c| c.is_ascii_alphabetic())
            && (1..=3).contains(&region.len())
            && region.chars().all(|c| c.is_ascii_alphanumeric())
    } else {
        geo.len() == 2 && geo.chars().all(|c| c.is_ascii_alphabetic())
    };
    if !ok {
        return Err(AppError::validation(format!(
            "geo must be '' (worldwide), an ISO country code like 'US' or 'BR', or a region like 'US-CA' (got {raw:?})"
        )));
    }
    Ok(geo)
}

pub fn clean_timeframe(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    let aliases = [
        ("now 1-h", "now 1-H"),
        ("now 4-h", "now 4-H"),
        ("now 1-d", "now 1-d"),
        ("now 7-d", "now 7-d"),
        ("today 1-m", "today 1-m"),
        ("today 3-m", "today 3-m"),
        ("today 12-m", "today 12-m"),
        ("today 5-y", "today 5-y"),
        ("all", "all"),
    ];
    if let Some((_, canonical)) = aliases.iter().find(|(k, _)| *k == lower) {
        return Ok((*canonical).to_string());
    }
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() == 2 && parts[0].len() == 10 && parts[1].len() == 10 {
        let start = NaiveDate::parse_from_str(parts[0], "%Y-%m-%d").ok();
        let end = NaiveDate::parse_from_str(parts[1], "%Y-%m-%d").ok();
        if let (Some(s), Some(e)) = (start, end) {
            if s < e && s.year() >= 2004 && e <= chrono::Utc::now().date_naive() + chrono::Duration::days(1) {
                return Ok(format!("{} {}", parts[0], parts[1]));
            }
            if s >= e {
                return Err(AppError::validation(
                    "custom timeframe start date must be before the end date",
                ));
            }
        }
    }
    Err(AppError::validation(format!(
        "timeframe must be one of now 1-H, now 4-H, now 1-d, now 7-d, today 1-m, today 3-m, today 12-m, today 5-y, all, or 'YYYY-MM-DD YYYY-MM-DD' (got {raw:?})"
    )))
}

pub fn clean_gprop(raw: &str) -> Result<String> {
    let v = raw.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "web" => Ok(String::new()),
        "news" | "youtube" | "images" | "froogle" | "shopping" => {
            Ok(if v == "shopping" { "froogle".into() } else { v })
        }
        other => Err(AppError::validation(format!(
            "gprop must be '', web, news, youtube, images or froogle/shopping (got {other:?})"
        ))),
    }
}

pub fn clean_category(raw: i64) -> Result<i64> {
    if !(0..=3000).contains(&raw) {
        return Err(AppError::validation(format!(
            "category must be between 0 and 3000 (got {raw})"
        )));
    }
    Ok(raw)
}

pub fn clean_limit(ctx: &CallCtx, value: u32, min: u32, max: u32, field: &str) -> u32 {
    if value < min {
        ctx.warn(format!(
            "{field} {value} is below the minimum {min}; clamped to {min}."
        ));
        min
    } else if value > max {
        ctx.warn(format!(
            "{field} {value} is above the maximum {max}; clamped to {max}."
        ));
        max
    } else {
        value
    }
}

pub fn clean_site_queries(raw: &Option<Vec<String>>) -> Result<Option<Vec<String>>> {
    let Some(list) = raw else {
        return Ok(None);
    };
    if list.len() > 300 {
        return Err(AppError::validation("site_queries accepts at most 300 queries"));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, q) in list.iter().enumerate() {
        let cleaned = clean_keyword(q, &format!("site_queries[{i}]"))?;
        if seen.insert(normalize_query(&cleaned)) {
            out.push(cleaned);
        }
    }
    Ok(Some(out))
}

pub fn timeframe_days(tf: &str) -> f64 {
    match tf {
        "now 1-H" => 1.0 / 24.0,
        "now 4-H" => 4.0 / 24.0,
        "now 1-d" => 1.0,
        "now 7-d" => 7.0,
        "today 1-m" => 30.0,
        "today 3-m" => 92.0,
        "today 12-m" => 365.0,
        "today 5-y" | "all" => 1826.0,
        other => {
            let parts: Vec<&str> = other.split_whitespace().collect();
            if parts.len() == 2
                && let (Ok(a), Ok(b)) = (
                    NaiveDate::parse_from_str(parts[0], "%Y-%m-%d"),
                    NaiveDate::parse_from_str(parts[1], "%Y-%m-%d"),
                )
            {
                return (b - a).num_days() as f64;
            }
            365.0
        }
    }
}

pub fn is_rate_limited(err: &AppError) -> bool {
    matches!(err, AppError::RateLimited { .. })
}

pub fn error_json(err: &AppError) -> Value {
    match err {
        AppError::RateLimited { retry_after, .. } => json!({
            "error": err.to_string(),
            "rate_limited": true,
            "retry_after_s": retry_after.map(|d: Duration| d.as_secs()),
        }),
        _ => json!({"error": err.to_string()}),
    }
}

pub fn stage_error_value(stage: &str, seed: Option<&str>, mut err: Value) -> Value {
    if let Some(obj) = err.as_object_mut() {
        obj.insert("stage".into(), json!(stage));
        if let Some(s) = seed {
            obj.insert("seed".into(), json!(s));
        }
    }
    err
}

pub fn stage_error(stage: &str, seed: Option<&str>, err: &AppError) -> Value {
    stage_error_value(stage, seed, error_json(err))
}

pub fn retry_after_s(err: &AppError) -> Option<u64> {
    match err {
        AppError::RateLimited { retry_after, .. } => retry_after.map(|d| d.as_secs()),
        _ => None,
    }
}

// ---------------------------------------------------------------------- coverage

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    inter / union
}

/// Compare a candidate against what the site already covers.
/// Returns (label, matched_site_queries): covered / partial / gap / unknown.
pub fn coverage_of(candidate: &str, site_queries: &Option<Vec<String>>) -> (String, Vec<String>) {
    let Some(site) = site_queries else {
        return ("unknown".into(), Vec::new());
    };
    if site.is_empty() {
        return ("unknown".into(), Vec::new());
    }
    let cand = content_tokens(candidate).into_iter().collect::<HashSet<_>>();
    let mut best = 0.0_f64;
    let mut covered_by = Vec::new();
    let mut partial_by = Vec::new();
    for q in site {
        let qt = content_tokens(q).into_iter().collect::<HashSet<_>>();
        if qt.is_empty() || cand.is_empty() {
            continue;
        }
        let j = jaccard(&cand, &qt);
        let cand_in_q = cand.is_subset(&qt);
        let q_in_cand = qt.is_subset(&cand);
        if cand_in_q || j >= 0.75 {
            covered_by.push(q.clone());
            best = best.max(1.0);
        } else if j >= 0.34
            || q_in_cand
            || (cand.intersection(&qt).count() >= 1
                && cand.intersection(&qt).count() as f64 / cand.len().min(qt.len()) as f64 >= 0.6)
        {
            partial_by.push(q.clone());
            best = best.max(j.max(0.5));
        }
    }
    if !covered_by.is_empty() {
        ("covered".into(), covered_by.into_iter().take(3).collect())
    } else if !partial_by.is_empty() {
        ("partial".into(), partial_by.into_iter().take(3).collect())
    } else {
        ("gap".into(), Vec::new())
    }
}

// ---------------------------------------------------------------------- source summaries

/// Downsample a vector of point indices evenly, always keeping first and last.
pub fn downsample_indices(n: usize, max: usize) -> Vec<usize> {
    if n <= max || max < 2 {
        return (0..n).collect();
    }
    let mut out = Vec::with_capacity(max);
    for i in 0..max {
        out.push((i * (n - 1)) / (max - 1));
    }
    out.dedup();
    out
}

/// Build per-keyword summaries and forward-fill arrays from a Trends series.
pub fn summarize_series(series: &SeriesData, timeframe_hint_days: f64) -> Vec<(String, SeriesSummary)> {
    let dates: Vec<String> = series.points.iter().map(|p| p.date.clone()).collect();
    series
        .keywords
        .iter()
        .enumerate()
        .map(|(i, kw)| {
            let values: Vec<f64> = series
                .points
                .iter()
                .map(|p| p.values.get(i).copied().unwrap_or(0.0))
                .collect();
            (
                kw.clone(),
                crate::analytics::summarize(&dates, &values, timeframe_hint_days),
            )
        })
        .collect()
}

pub fn summaries_to_json(summaries: Vec<(String, SeriesSummary)>) -> Value {
    let mut map = serde_json::Map::new();
    for (kw, summary) in summaries {
        map.insert(kw, serde_json::to_value(summary).unwrap_or(Value::Null));
    }
    Value::Object(map)
}

pub fn top_summaries_for_json(mut pairs: Vec<(String, SeriesSummary)>) -> (Value, Value) {
    crate::analytics::annotate_shared_shifts(&mut pairs);
    let mut warnings = Vec::new();
    for (kw, s) in &pairs {
        for w in &s.warnings {
            warnings.push(json!({"keyword": kw, "warning": w}));
        }
    }
    (summaries_to_json(pairs), Value::Array(warnings))
}

pub fn parse_iso_ts(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp())
}

/// Publisher counts, recency buckets and a coverage label for a list of articles.
pub fn news_digest(articles: &[NewsArticle], now_ts: i64) -> Value {
    let mut buckets = [0usize; 4]; // 24h, 7d, 30d, older
    let mut unknown = 0usize;
    let mut publisher_counts: HashMap<String, usize> = HashMap::new();
    let mut seen_titles = HashSet::new();
    let mut unique = 0usize;
    let mut dated: Vec<i64> = Vec::new();
    for a in articles {
        if !seen_titles.insert(normalize_query(&a.title)) {
            continue;
        }
        unique += 1;
        if let Some(p) = &a.publisher {
            *publisher_counts.entry(p.clone()).or_insert(0) += 1;
        }
        if let Some(ts) = a.published.as_deref().and_then(parse_iso_ts) {
            dated.push(ts);
            let age = now_ts - ts;
            if age <= 86_400 {
                buckets[0] += 1;
            } else if age <= 7 * 86_400 {
                buckets[1] += 1;
            } else if age <= 30 * 86_400 {
                buckets[2] += 1;
            } else {
                buckets[3] += 1;
            }
        } else {
            unknown += 1;
        }
    }
    let mut pubs: Vec<(String, usize)> = publisher_counts.into_iter().collect();
    pubs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let publishers: Vec<Value> = pubs
        .iter()
        .take(10)
        .map(|(p, c)| json!({"publisher": p, "articles": c}))
        .collect();
    let last7 = buckets[0] + buckets[1];
    let label = if unique == 0 {
        "none"
    } else if last7 >= 10 || (unique >= 40 && last7 >= 5) {
        "heavy"
    } else if last7 >= 3 {
        "active"
    } else if buckets[0] + buckets[1] + buckets[2] > 0 {
        "light"
    } else {
        "stale"
    };
    let latest = dated.iter().max().copied().map(iso_from_unix);
    let oldest = dated.iter().min().copied().map(iso_from_unix);
    let coverage = match label {
        "heavy" => {
            "Heavy recent coverage: many outlets have published in the last week; spend effort on a differentiated angle or data nobody else has."
        }
        "active" => {
            "Active coverage: several recent articles; a fresh angle, data or expert quote is needed to stand out."
        }
        "light" => {
            "Light coverage: few recent articles; an explainer or original data can still own the query."
        }
        "stale" => {
            "Stale coverage: articles exist but nothing recent; a refreshed, date-aware piece is an opening."
        }
        _ => {
            "No matching articles were returned; verify the query wording before concluding nobody covers it."
        }
    };
    json!({
        "articles": unique,
        "publishers_total": pubs.len(),
        "top_publishers": publishers,
        "recency": {"last_24h": buckets[0], "last_7d": buckets[1], "last_30d": buckets[2], "older": buckets[3], "unknown_date": unknown},
        "latest_published": latest,
        "oldest_published": oldest,
        "coverage_label": label,
        "coverage_insight": coverage,
    })
}

pub fn wiki_digest(search: &WikiSearch, views: &Pageviews) -> Value {
    if !search.found {
        return json!({
            "has_article": false,
            "exact_title_match": false,
            "related_suggestion": search.related_suggestion,
            "note": "No Wikipedia article matched. A related suggestion (if present) is unverified and not proof of a gap.",
        });
    }
    let dates: Vec<String> = views.points.iter().map(|p| p.date.clone()).collect();
    let vals: Vec<f64> = views.points.iter().map(|p| p.views as f64).collect();
    let recent7: u64 = views.points.iter().rev().take(7).map(|p| p.views).sum();
    let prior7: u64 = views.points.iter().rev().skip(7).take(7).map(|p| p.views).sum();
    let wow_pct = if prior7 > 0 {
        Some(round1((recent7 as f64 - prior7 as f64) / prior7 as f64 * 100.0))
    } else {
        None
    };
    // Pageviews are absolute daily counts, so do not reuse Trends' 0-100 lifecycle wording.
    let summary = if vals.len() >= 3 {
        let s = crate::analytics::summarize(&dates, &vals, views.points.len() as f64);
        Some(json!({
            "mean_daily_views": round1(s.mean),
            "latest_daily_views": round1(s.latest),
            "peak": s.peak,
            "direction": s.direction,
            "direction_now": s.direction_now,
            "change_pct": s.change_pct,
            "slope_30d_pct": s.slope_30d_pct,
            "growth_pct": s.growth_pct,
            "volatility": s.volatility,
            "insight": format!("Average {:.0} daily pageviews; latest day {:.0}. Over the window views are {} ({:+.0}%); right now {} ({:+.1}% per 30 days).{}", s.mean, s.latest, s.direction, s.change_pct, s.direction_now, s.slope_30d_pct, if s.thin_data { " Traffic is low/noisy, so percentage swings are unreliable." } else { "" }),
        }))
    } else {
        None
    };
    json!({
        "has_article": true,
        "exact_title_match": search.exact,
        "title": search.title,
        "url": search.url,
        "pageid": search.pageid,
        "wordcount": search.wordcount,
        "snippet": search.snippet,
        "lang": search.lang,
        "pageviews": {
            "days": views.points.len(),
            "total": views.total_views,
            "recent_7d": recent7,
            "prior_7d": prior7,
            "wow_change_pct": wow_pct,
            "trend": summary,
            "series": views.points.iter().map(|p| json!({"date": p.date, "views": p.views})).collect::<Vec<_>>(),
        },
    })
}

pub fn hn_digest(stories: &[HnStory]) -> Value {
    if stories.is_empty() {
        return json!({
            "stories": 0, "total_points": 0, "total_comments": 0, "discussion_level": "none",
            "top_stories": [],
            "insight": "No Hacker News stories matched. Silence is not negative evidence; it only means this audience did not discuss it.",
        });
    }
    let total_points: u64 = stories.iter().map(|s| s.points).sum();
    let total_comments: u64 = stories.iter().map(|s| s.comments).sum();
    let top_points = stories.iter().map(|s| s.points).max().unwrap_or(0);
    let level = if top_points >= 500 || total_points >= 1500 {
        "high"
    } else if top_points >= 100 || total_points >= 300 {
        "moderate"
    } else {
        "low"
    };
    json!({
        "stories": stories.len(),
        "total_points": total_points,
        "total_comments": total_comments,
        "max_points": top_points,
        "discussion_level": level,
        "top_stories": stories.iter().take(5).map(|s| json!({
            "title": s.title, "url": s.url, "discussion_url": s.discussion_url, "points": s.points,
            "comments": s.comments, "created_at": s.created_at, "engagement": s.engagement,
        })).collect::<Vec<_>>(),
        "insight": match level {
            "high" => "Strong Hacker News discussion: technical audiences care; expect informed comments and cite the threads.",
            "moderate" => "Moderate Hacker News interest: enough discussion to validate a technical or startup angle.",
            _ => "Low Hacker News discussion so far; useful as a minor supporting signal only.",
        },
    })
}

pub fn social_digest(posts: &[SocialPost]) -> Value {
    if posts.is_empty() {
        return json!({"posts": 0, "total_engagement": 0, "tone": "neutral", "tone_score": 0.0, "top_posts": []});
    }
    let total: u64 = posts.iter().map(|p| p.engagement).sum();
    let mut pos = 0usize;
    let mut neg = 0usize;
    let mut tone_sum = 0.0;
    for p in posts {
        let (label, score) = tone(&p.text);
        match label {
            "positive" => pos += 1,
            "negative" => neg += 1,
            _ => {}
        }
        tone_sum += score;
    }
    let avg = tone_sum / posts.len() as f64;
    let label = if avg >= 0.15 {
        "positive"
    } else if avg <= -0.15 {
        "negative"
    } else {
        "mixed/neutral"
    };
    json!({
        "posts": posts.len(),
        "total_engagement": total,
        "avg_engagement": round1(total as f64 / posts.len() as f64),
        "tone": label,
        "tone_score": crate::analytics::round2(avg),
        "positive_posts": pos,
        "negative_posts": neg,
        "top_posts": posts.iter().take(5).map(|p| json!({
            "text": crate::text::truncate_chars(&p.text, 240), "url": p.url, "author": p.author,
            "community": p.community, "created_at": p.created_at, "engagement": p.engagement,
            "metrics": p.metrics, "source": p.source,
        })).collect::<Vec<_>>(),
    })
}

/// Build the "answer first" insight for a related-queries result.
pub fn related_insight(rq: &RelatedQueries) -> String {
    let breakouts = rq.rising.iter().filter(|i| i.is_breakout).count();
    let rising = rq.rising.len();
    let top = rq.top.len();
    if rising == 0 && top == 0 {
        return "Google Trends returned no related queries for this phrase and window; try a shorter head term or a longer timeframe.".into();
    }
    let mut parts = vec![format!("{top} top and {rising} rising related queries")];
    if breakouts > 0 {
        parts.push(format!(
            "{breakouts} marked Breakout (fastest-growing; size is unknown until checked separately)"
        ));
    }
    if let Some(first) = rq.rising.first() {
        let growth = first
            .formatted_value
            .clone()
            .unwrap_or_else(|| first.value.map(|v| format!("{v:.0}")).unwrap_or_default());
        parts.push(format!("top riser: \"{}\" ({growth})", first.query));
    } else if let Some(first) = rq.top.first() {
        parts.push(format!("top query: \"{}\"", first.query));
    }
    format!(
        "{}. Relative values only; validate finalists with interest_over_time.",
        parts.join("; ")
    )
}

/// Try to parse a JSON value embedded after a JSONP/anti-XSSI prefix.
pub fn strip_jsonp_body(body: &str) -> &str {
    body.find('{').map(|i| &body[i..]).unwrap_or(body)
}

/// Map a geo to a Wikipedia language code (e.g. "BR" -> "pt", "DE" -> "de", "US" -> "en").
pub fn wiki_lang_for_geo(geo: &str) -> &'static str {
    let hl = crate::config::hl_for_geo(geo);
    match hl.split('-').next().unwrap_or("en") {
        "pt" => "pt",
        "es" => "es",
        "fr" => "fr",
        "de" => "de",
        "it" => "it",
        "pl" => "pl",
        "nl" => "nl",
        "tr" => "tr",
        "id" => "id",
        "ru" => "ru",
        "cs" => "cs",
        "da" => "da",
        "fi" => "fi",
        "no" => "no",
        "sv" => "sv",
        "el" => "el",
        "hu" => "hu",
        "ro" => "ro",
        "uk" => "uk",
        "ar" => "ar",
        "he" => "he",
        "ja" => "ja",
        "ko" => "ko",
        "zh" => "zh",
        "vi" => "vi",
        "th" => "th",
        "ms" => "ms",
        _ => "en",
    }
}

/// Frequency map used by seed reports and status summaries.
pub fn count_by<T, F: Fn(&T) -> Option<String>>(items: &[T], f: F) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for item in items {
        if let Some(k) = f(item) {
            *out.entry(k).or_insert(0) += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geo_timeframe_and_gprop_validation() {
        assert_eq!(clean_geo(" us-ca ").unwrap(), "US-CA");
        assert_eq!(clean_geo("").unwrap(), "");
        assert!(clean_geo("USA").is_err());
        assert!(clean_geo("U").is_err());
        assert_eq!(clean_timeframe("TODAY 3-M").unwrap(), "today 3-m");
        assert!(clean_timeframe("yesterday").is_err());
        assert!(clean_timeframe("2026-12-01 2026-11-01").is_err());
        assert!(clean_timeframe("2026-01-01 2026-02-01").is_ok());
        assert_eq!(clean_gprop("shopping").unwrap(), "froogle");
        assert!(clean_gprop("tiktok").is_err());
    }

    #[test]
    fn coverage_labels() {
        let site = Some(vec![
            "how to descale espresso machine".to_string(),
            "best espresso beans".to_string(),
        ]);
        assert_eq!(
            coverage_of("how to descale an espresso machine", &site).0,
            "covered"
        );
        assert_eq!(coverage_of("espresso machine cleaning", &site).0, "partial");
        assert_eq!(coverage_of("espresso martini recipe", &site).0, "gap");
        assert_eq!(coverage_of("anything", &None).0, "unknown");
    }

    #[test]
    fn downsample_keeps_endpoints() {
        let idx = downsample_indices(100, 10);
        assert_eq!(idx.first(), Some(&0));
        assert_eq!(idx.last(), Some(&99));
        assert!(idx.len() <= 10);
        assert_eq!(downsample_indices(5, 10), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn news_and_social_digests_are_compact() {
        let now = 1_800_000_000;
        let articles = vec![
            NewsArticle {
                title: "A".into(),
                publisher: Some("X".into()),
                url: None,
                published: Some(iso_from_unix(now - 3600)),
            },
            NewsArticle {
                title: "A".into(),
                publisher: Some("X".into()),
                url: None,
                published: Some(iso_from_unix(now - 3600)),
            },
            NewsArticle {
                title: "B".into(),
                publisher: Some("Y".into()),
                url: None,
                published: Some(iso_from_unix(now - 2 * 86_400)),
            },
            NewsArticle {
                title: "C".into(),
                publisher: Some("Y".into()),
                url: None,
                published: Some(iso_from_unix(now - 3 * 86_400)),
            },
        ];
        let d = news_digest(&articles, now);
        assert_eq!(d["articles"], 3);
        assert_eq!(d["recency"]["last_24h"], 1);
        assert_eq!(d["recency"]["last_7d"], 2);
        assert_eq!(d["coverage_label"], "active");
    }

    #[test]
    fn wiki_lang_mapping() {
        assert_eq!(wiki_lang_for_geo("BR"), "pt");
        assert_eq!(wiki_lang_for_geo("DE"), "de");
        assert_eq!(wiki_lang_for_geo("US"), "en");
        assert_eq!(wiki_lang_for_geo(""), "en");
    }
}
