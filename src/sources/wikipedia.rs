//! Wikipedia search + Wikimedia pageviews (separate lane, descriptive UA).

use chrono::{Duration, NaiveDate, Utc};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};
use crate::text::normalize_query;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearch {
    pub found: bool,
    /// True when a search hit's title equals the requested topic (accent/case/punctuation folded).
    pub exact: bool,
    pub title: Option<String>,
    pub pageid: Option<i64>,
    pub wordcount: Option<i64>,
    pub snippet: Option<String>,
    pub url: Option<String>,
    pub related_suggestion: Option<String>,
    pub lang: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageviewPoint {
    pub date: String,
    pub views: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pageviews {
    pub title: String,
    pub lang: String,
    pub points: Vec<PageviewPoint>,
    pub total_views: u64,
}

fn wiki_url(lang: &str, title: &str) -> String {
    let slug: String = url::form_urlencoded::byte_serialize(title.replace(' ', "_").as_bytes()).collect();
    format!("https://{lang}.wikipedia.org/wiki/{slug}")
}

fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Prefer an exact title among the first five hits, otherwise the top hit.
pub async fn search(engine: &Engine, ctx: &CallCtx, topic: &str, lang: &str) -> Result<WikiSearch> {
    let topic = topic.trim();
    if topic.is_empty() {
        return Err(AppError::validation("topic must not be empty"));
    }
    let lang = lang.trim().to_ascii_lowercase();
    validate_lang(&lang)?;
    let key = cache_key("wikipedia_search_v2", &[&topic.to_lowercase(), &lang]);
    let ttl = engine.settings().static_ttl;
    let url = match &engine.settings().wikipedia_api_base {
        Some(base) => format!("{base}/w/api.php"),
        None => format!("https://{lang}.wikipedia.org/w/api.php"),
    };
    let ua = engine.settings().app_ua();
    let topic_owned = topic.to_string();
    let lang_owned = lang.clone();
    let got = engine
        .cached(ctx, "wikipedia", &key, ttl, || async {
            let params = [
                ("action", "query"),
                ("list", "search"),
                ("srsearch", topic_owned.as_str()),
                ("format", "json"),
                ("formatversion", "2"),
                ("srlimit", "5"),
                ("srprop", "snippet|wordcount"),
            ];
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(
                    ctx,
                    "wikipedia",
                    "wikimedia",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("wikipedia", &e.to_string());
                AppError::decode("Wikipedia", format!("search response is not JSON ({e})"))
            })?;
            let hits = value
                .pointer("/query/search")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let suggestion = value
                .pointer("/query/searchinfo/suggestion")
                .and_then(Value::as_str)
                .map(String::from);
            let wanted = normalize_query(&topic_owned);
            let chosen = hits
                .iter()
                .find(|h| normalize_query(h.get("title").and_then(Value::as_str).unwrap_or("")) == wanted)
                .or_else(|| hits.first());
            let out = match chosen {
                None => WikiSearch {
                    found: false,
                    exact: false,
                    title: None,
                    pageid: None,
                    wordcount: None,
                    snippet: None,
                    url: None,
                    related_suggestion: suggestion,
                    lang: lang_owned.clone(),
                },
                Some(h) => {
                    let title = h.get("title").and_then(Value::as_str).unwrap_or("").to_string();
                    let exact = normalize_query(&title) == wanted;
                    let snippet = h.get("snippet").and_then(Value::as_str).map(strip_html);
                    WikiSearch {
                        found: true,
                        exact,
                        url: Some(wiki_url(&lang_owned, &title)),
                        pageid: h.get("pageid").and_then(Value::as_i64),
                        wordcount: h.get("wordcount").and_then(Value::as_i64),
                        snippet,
                        title: Some(title),
                        related_suggestion: None,
                        lang: lang_owned.clone(),
                    }
                }
            };
            Ok(out)
        })
        .await?;
    Ok(got.value)
}

/// Daily user pageviews for the `days` ending yesterday UTC (the latest complete day).
pub async fn pageviews(
    engine: &Engine,
    ctx: &CallCtx,
    title: &str,
    lang: &str,
    days: u32,
) -> Result<Pageviews> {
    let lang = lang.trim().to_ascii_lowercase();
    validate_lang(&lang)?;
    let days = days.clamp(1, 90);
    let last = Utc::now().date_naive() - Duration::days(1);
    let first = last - Duration::days(days as i64 - 1);
    let start_s = first.format("%Y%m%d").to_string();
    let end_s = last.format("%Y%m%d").to_string();
    let key = cache_key("wikipedia_pageviews", &[title, &lang, &start_s, &end_s]);
    let ttl = engine.settings().static_ttl;
    let slug: String = url::form_urlencoded::byte_serialize(title.replace(' ', "_").as_bytes()).collect();
    let url = format!(
        "{}/api/rest_v1/metrics/pageviews/per-article/{lang}.wikipedia/all-access/user/{slug}/daily/{start_s}/{end_s}",
        engine.settings().wikimedia_base
    );
    let ua = engine.settings().app_ua();
    let title_owned = title.to_string();
    let lang_owned = lang.clone();
    let got = engine
        .cached(ctx, "wikipedia", &key, ttl, || async {
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(
                    ctx,
                    "wikipedia",
                    "wikimedia",
                    Method::GET,
                    &url,
                    &headers,
                    None,
                    None,
                    &[404],
                )
                .await?;
            if resp.status == 404 {
                return Ok(Pageviews {
                    title: title_owned.clone(),
                    lang: lang_owned.clone(),
                    points: Vec::new(),
                    total_views: 0,
                });
            }
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("wikipedia", &e.to_string());
                AppError::decode("Wikipedia", format!("pageviews response is not JSON ({e})"))
            })?;
            let mut points = Vec::new();
            for item in value
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
            {
                let ts = item.get("timestamp").and_then(Value::as_str).unwrap_or("");
                if ts.len() < 8 {
                    continue;
                }
                let date = format!("{}-{}-{}", &ts[0..4], &ts[4..6], &ts[6..8]);
                let views = item.get("views").and_then(Value::as_u64).unwrap_or(0);
                points.push(PageviewPoint { date, views });
            }
            let total_views = points.iter().map(|p| p.views).sum();
            Ok(Pageviews {
                title: title_owned.clone(),
                lang: lang_owned.clone(),
                points,
                total_views,
            })
        })
        .await?;
    Ok(got.value)
}

/// Pageviews of a topic: exact article when available, otherwise search's top hit
/// (marked as a related, unconfirmed suggestion by the caller).
pub async fn attention(
    engine: &Engine,
    ctx: &CallCtx,
    topic: &str,
    lang: &str,
    days: u32,
) -> Result<(WikiSearch, Pageviews)> {
    let found = search(engine, ctx, topic, lang).await?;
    let Some(title) = found.title.clone() else {
        return Ok((
            found,
            Pageviews {
                title: String::new(),
                lang: lang.to_string(),
                points: Vec::new(),
                total_views: 0,
            },
        ));
    };
    let views = pageviews(engine, ctx, &title, lang, days).await?;
    Ok((found, views))
}

fn validate_lang(lang: &str) -> Result<()> {
    if lang.len() < 2 || lang.len() > 12 || !lang.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(AppError::validation(format!(
            "lang must be a Wikipedia edition code such as 'en', 'pt' or 'zh-yue' (got {lang:?})"
        )));
    }
    Ok(())
}

/// Parse a YYYY-MM-DD date for callers that build trend series from pageviews.
pub fn parse_iso_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_search_snippet_html() {
        assert_eq!(
            strip_html("<span class=\"searchmatch\">Espresso</span> &amp; milk"),
            "Espresso & milk"
        );
    }

    #[test]
    fn rejects_bad_lang_and_builds_wiki_url() {
        assert!(validate_lang("en").is_ok());
        assert!(validate_lang("zh-yue").is_ok());
        assert!(validate_lang("../etc/passwd").is_err());
        assert_eq!(
            wiki_url("en", "Espresso machine"),
            "https://en.wikipedia.org/wiki/Espresso_machine"
        );
    }
}
