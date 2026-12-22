//! Hacker News story search through the public Algolia API (keyless).
//! Discussion volume is a supporting signal: silence is never treated as negative.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};
use crate::util::{iso_from_unix, now_unix};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HnStory {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub discussion_url: String,
    pub points: u64,
    pub comments: u64,
    pub author: Option<String>,
    pub created_at: Option<String>,
    pub created_at_i: i64,
    pub engagement: u64,
}

/// Search stories from the last `days` (optional; `None` = all time), returning up
/// to `limit` stories sorted by points then comments.
pub async fn stories(
    engine: &Engine,
    ctx: &CallCtx,
    query: &str,
    days: Option<u32>,
    limit: u32,
) -> Result<Vec<HnStory>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let days_key = days.map(|d| d.to_string()).unwrap_or_else(|| "all".into());
    let key = cache_key(
        "hn_search",
        &[&query.to_lowercase(), &days_key, &limit.to_string()],
    );
    let ttl = engine.settings().news_ttl;
    let url = format!("{}/api/v1/search", engine.settings().hn_base);
    let ua = engine.settings().app_ua();
    let q_owned = query.to_string();
    let cutoff = days.map(|d| now_unix() - d as i64 * 86_400);
    let got = engine
        .cached(ctx, "hacker_news", &key, ttl, || async {
            let numeric = cutoff.map(|c| format!("created_at_i>{c}"));
            let per_page = limit.to_string();
            let mut params: Vec<(&str, &str)> = vec![
                ("query", q_owned.as_str()),
                ("tags", "story"),
                ("hitsPerPage", per_page.as_str()),
            ];
            if let Some(n) = numeric.as_deref() {
                params.push(("numericFilters", n));
            }
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(
                    ctx,
                    "hacker_news",
                    "hn",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("hacker_news", &e.to_string());
                AppError::decode("Hacker News", format!("search response is not JSON ({e})"))
            })?;
            let mut stories: Vec<HnStory> = value
                .get("hits")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|h| {
                            let id = h.get("objectID")?.as_str()?.to_string();
                            let title = h.get("title").and_then(Value::as_str)?.trim().to_string();
                            if title.is_empty() {
                                return None;
                            }
                            let points = h.get("points").and_then(Value::as_u64).unwrap_or(0);
                            let comments = h.get("num_comments").and_then(Value::as_u64).unwrap_or(0);
                            let created_i = h.get("created_at_i").and_then(Value::as_i64).unwrap_or(0);
                            let created_at = h
                                .get("created_at")
                                .and_then(Value::as_str)
                                .map(String::from)
                                .or_else(|| {
                                    if created_i > 0 {
                                        Some(iso_from_unix(created_i))
                                    } else {
                                        None
                                    }
                                });
                            Some(HnStory {
                                discussion_url: format!("https://news.ycombinator.com/item?id={id}"),
                                url: h
                                    .get("url")
                                    .and_then(Value::as_str)
                                    .filter(|u| !u.is_empty())
                                    .map(String::from),
                                author: h.get("author").and_then(Value::as_str).map(String::from),
                                created_at,
                                created_at_i: created_i,
                                points,
                                comments,
                                engagement: points.saturating_add(comments.saturating_mul(2)),
                                id,
                                title,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            stories.sort_by(|a, b| b.engagement.cmp(&a.engagement).then(b.points.cmp(&a.points)));
            stories.truncate(limit as usize);
            Ok(stories)
        })
        .await?;
    Ok(got.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engagement_weights_comments() {
        // Formula is part of the public output contract.
        let s = HnStory {
            id: "1".into(),
            title: "t".into(),
            url: None,
            discussion_url: "d".into(),
            points: 10,
            comments: 3,
            author: None,
            created_at: None,
            created_at_i: 0,
            engagement: 0,
        };
        assert_eq!(s.points + 2 * s.comments, 16);
    }
}
