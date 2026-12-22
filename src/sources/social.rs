//! Keyless social listening: Bluesky public search, Lemmy public search and
//! Mastodon public hashtag timelines. Reddit's public JSON is optional
//! (`TRENDS_REDDIT=1`) because Reddit now blocks many unauthenticated IPs.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};
use crate::text::content_tokens;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocialPost {
    pub source: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub community: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub engagement: u64,
    pub metrics: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocialWindow {
    Week,
    Month,
    Year,
    All,
}

impl SocialWindow {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "week" | "7d" => Ok(Self::Week),
            "month" | "30d" | "" => Ok(Self::Month),
            "year" | "12m" => Ok(Self::Year),
            "all" | "all-time" => Ok(Self::All),
            other => Err(AppError::validation(format!(
                "window must be week, month, year or all (got {other:?})"
            ))),
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
            Self::All => "all",
        }
    }
    fn lemmy_sort(self) -> &'static str {
        match self {
            Self::Week => "TopWeek",
            Self::Month => "TopMonth",
            Self::Year => "TopYear",
            Self::All => "TopAll",
        }
    }
}

fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn unescape_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

/// Bluesky public post search. `api.bsky.app` is the public AppView (the
/// `public.api.bsky.app` hostname is blocked by some CDNs, so the host is configurable).
pub async fn bluesky(engine: &Engine, ctx: &CallCtx, query: &str, limit: u32) -> Result<Vec<SocialPost>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let host = engine.settings().bluesky_host.clone();
    let key = cache_key(
        "bluesky_search",
        &[&host, &query.to_lowercase(), &limit.to_string()],
    );
    let ttl = engine.settings().social_ttl;
    let url = format!("{host}/xrpc/app.bsky.feed.searchPosts");
    let ua = engine.settings().app_ua();
    let q_owned = query.to_string();
    let got = engine
        .cached(ctx, "bluesky", &key, ttl, || async {
            let limit_s = limit.to_string();
            let params = [("q", q_owned.as_str()), ("limit", limit_s.as_str()), ("sort", "top")];
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(ctx, "bluesky", "bluesky", Method::GET, &url, &headers, Some(&params), None, &[])
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("bluesky", &e.to_string());
                AppError::decode("Bluesky", format!("search response is not JSON ({e})"))
            })?;
            let mut posts: Vec<SocialPost> = value
                .get("posts")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|p| {
                            let record = p.get("record")?;
                            let text = record.get("text")?.as_str()?.trim().to_string();
                            if text.is_empty() {
                                return None;
                            }
                            let handle = p.pointer("/author/handle").and_then(Value::as_str).unwrap_or("");
                            let rkey = p.get("uri")?.as_str()?.rsplit('/').next().unwrap_or("");
                            let url = if !handle.is_empty() && !rkey.is_empty() {
                                Some(format!("https://bsky.app/profile/{handle}/post/{rkey}"))
                            } else {
                                None
                            };
                            let likes = p.get("likeCount").and_then(Value::as_u64).unwrap_or(0);
                            let reposts = p.get("repostCount").and_then(Value::as_u64).unwrap_or(0);
                            let replies = p.get("replyCount").and_then(Value::as_u64).unwrap_or(0);
                            let quotes = p.get("quoteCount").and_then(Value::as_u64).unwrap_or(0);
                            let created_at = record.get("createdAt").and_then(Value::as_str).map(String::from)
                                .or_else(|| p.get("indexedAt").and_then(Value::as_str).map(String::from));
                            Some(SocialPost {
                                source: "bluesky".into(),
                                text,
                                url,
                                author: p.pointer("/author/displayName").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(String::from)
                                    .or_else(|| if handle.is_empty() { None } else { Some(handle.to_string()) }),
                                community: None,
                                created_at,
                                engagement: likes.saturating_add(reposts.saturating_mul(2)).saturating_add(replies.saturating_mul(2)).saturating_add(quotes),
                                metrics: json!({"likes": likes, "reposts": reposts, "replies": replies, "quotes": quotes}),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            posts.sort_by_key(|b| std::cmp::Reverse(b.engagement));
            Ok(posts)
        })
        .await?;
    Ok(got.value)
}

/// Lemmy public post search. Results are relevance-filtered locally because
/// Lemmy's full-text search is loose.
pub async fn lemmy(
    engine: &Engine,
    ctx: &CallCtx,
    query: &str,
    window: SocialWindow,
    limit: u32,
) -> Result<Vec<SocialPost>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let host = engine.settings().lemmy_host.clone();
    let key = cache_key(
        "lemmy_search",
        &[&host, &query.to_lowercase(), window.key(), &limit.to_string()],
    );
    let ttl = engine.settings().social_ttl;
    let url = format!("{host}/api/v3/search");
    let ua = engine.settings().app_ua();
    let q_owned = query.to_string();
    let got = engine
        .cached(ctx, "lemmy", &key, ttl, || async {
            let limit_s = limit.to_string();
            let sort = window.lemmy_sort();
            let params = [
                ("q", q_owned.as_str()),
                ("type_", "Posts"),
                ("sort", sort),
                ("limit", limit_s.as_str()),
            ];
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(
                    ctx,
                    "lemmy",
                    "lemmy",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("lemmy", &e.to_string());
                AppError::decode("Lemmy", format!("search response is not JSON ({e})"))
            })?;
            let q_tokens = content_tokens(&q_owned);
            let q_lower = q_owned.to_lowercase();
            let mut posts: Vec<SocialPost> = value
                .get("posts")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|entry| {
                            let post = entry.get("post")?;
                            let title = post.get("name")?.as_str()?.trim().to_string();
                            let body = post.get("body").and_then(Value::as_str).unwrap_or("");
                            let hay = format!("{} {}", title.to_lowercase(), body.to_lowercase());
                            let relevant = hay.contains(&q_lower)
                                || (!q_tokens.is_empty()
                                    && q_tokens.iter().all(|t| hay.contains(t.as_str())));
                            if title.is_empty() || !relevant {
                                return None;
                            }
                            let counts = entry.get("counts").cloned().unwrap_or(Value::Null);
                            let score =
                                counts.get("score").and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
                            let comments = counts.get("comments").and_then(Value::as_u64).unwrap_or(0);
                            let id = post.get("id").and_then(Value::as_i64).unwrap_or(0);
                            let url = post
                                .get("url")
                                .and_then(Value::as_str)
                                .filter(|u| u.starts_with("http"))
                                .map(String::from)
                                .unwrap_or_else(|| format!("{host}/post/{id}"));
                            Some(SocialPost {
                                source: "lemmy".into(),
                                text: title,
                                url: Some(url),
                                author: entry
                                    .pointer("/creator/name")
                                    .and_then(Value::as_str)
                                    .map(String::from),
                                community: entry
                                    .pointer("/community/name")
                                    .and_then(Value::as_str)
                                    .map(String::from),
                                created_at: counts.get("published").and_then(Value::as_str).map(String::from),
                                engagement: score.saturating_add(comments.saturating_mul(2)),
                                metrics: json!({"score": score, "comments": comments}),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            posts.sort_by_key(|b| std::cmp::Reverse(b.engagement));
            Ok(posts)
        })
        .await?;
    Ok(got.value)
}

/// Mastodon public hashtag timeline (no auth). Multi-word topics use the first
/// content word as the hashtag, which is the closest a hashtag timeline can get.
pub async fn mastodon(engine: &Engine, ctx: &CallCtx, query: &str, limit: u32) -> Result<Vec<SocialPost>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 40);
    let tag = content_tokens(query)
        .into_iter()
        .next()
        .map(|t| t.chars().filter(|c| c.is_alphanumeric()).collect::<String>())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| AppError::validation("topic needs at least one letter or digit to form a hashtag"))?;
    let host = engine.settings().mastodon_host.clone();
    let key = cache_key("mastodon_tag", &[&host, &tag, &limit.to_string()]);
    let ttl = engine.settings().social_ttl;
    let url = format!("{host}/api/v1/timelines/tag/{tag}");
    let ua = engine.settings().app_ua();
    let got = engine
        .cached(ctx, "mastodon", &key, ttl, || async {
            let limit_s = limit.to_string();
            let params = [("limit", limit_s.as_str())];
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(ctx, "mastodon", "mastodon", Method::GET, &url, &headers, Some(&params), None, &[])
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("mastodon", &e.to_string());
                AppError::decode("Mastodon", format!("timeline response is not JSON ({e})"))
            })?;
            let mut posts: Vec<SocialPost> = value
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| {
                            let text = strip_html(s.get("content").and_then(Value::as_str).unwrap_or(""));
                            if text.is_empty() {
                                return None;
                            }
                            let favs = s.get("favourites_count").and_then(Value::as_u64).unwrap_or(0);
                            let reblogs = s.get("reblogs_count").and_then(Value::as_u64).unwrap_or(0);
                            let replies = s.get("replies_count").and_then(Value::as_u64).unwrap_or(0);
                            Some(SocialPost {
                                source: "mastodon".into(),
                                text,
                                url: s.get("url").and_then(Value::as_str).map(String::from),
                                author: s.pointer("/account/acct").and_then(Value::as_str).map(String::from),
                                community: None,
                                created_at: s.get("created_at").and_then(Value::as_str).map(String::from),
                                engagement: favs.saturating_add(reblogs.saturating_mul(3)).saturating_add(replies.saturating_mul(2)),
                                metrics: json!({"favourites": favs, "reblogs": reblogs, "replies": replies, "hashtag": tag}),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            posts.sort_by_key(|b| std::cmp::Reverse(b.engagement));
            Ok(posts)
        })
        .await?;
    Ok(got.value)
}

/// Optional Reddit public search (`TRENDS_REDDIT=1`). Reddit blocks many
/// unauthenticated cloud IPs with HTTP 403; failures are reported per source.
pub async fn reddit(
    engine: &Engine,
    ctx: &CallCtx,
    query: &str,
    window: SocialWindow,
    limit: u32,
) -> Result<Vec<SocialPost>> {
    if !engine.settings().reddit_enabled {
        return Err(AppError::validation(
            "Reddit is disabled; set TRENDS_REDDIT=1 to opt in to public search",
        ));
    }
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let t = match window {
        SocialWindow::Week => "week",
        SocialWindow::Month => "month",
        SocialWindow::Year => "year",
        SocialWindow::All => "all",
    };
    let key = cache_key("reddit_search", &[&query.to_lowercase(), t, &limit.to_string()]);
    let ttl = engine.settings().social_ttl;
    let url = "https://www.reddit.com/search.json";
    let ua = engine.settings().google_ua().to_string();
    let q_owned = query.to_string();
    let got = engine
        .cached(ctx, "reddit", &key, ttl, || async {
            let limit_s = limit.to_string();
            let params = [
                ("q", q_owned.as_str()),
                ("sort", "top"),
                ("t", t),
                ("limit", limit_s.as_str()),
                ("raw_json", "1"),
            ];
            let headers = [("Accept", "application/json"), ("User-Agent", ua.as_str())];
            let resp = engine
                .http_text(
                    ctx,
                    "reddit",
                    "reddit",
                    Method::GET,
                    url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("reddit", &e.to_string());
                AppError::decode("Reddit", format!("search response is not JSON ({e})"))
            })?;
            let mut posts: Vec<SocialPost> = value
                .pointer("/data/children")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let d = c.get("data")?;
                            let title = d.get("title")?.as_str()?.trim().to_string();
                            let score = d.get("score").and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
                            let comments = d.get("num_comments").and_then(Value::as_u64).unwrap_or(0);
                            let permalink = d.get("permalink").and_then(Value::as_str).unwrap_or("");
                            let created = d
                                .get("created_utc")
                                .and_then(Value::as_f64)
                                .map(|v| v as i64)
                                .unwrap_or(0);
                            Some(SocialPost {
                                source: "reddit".into(),
                                text: title,
                                url: if permalink.is_empty() {
                                    None
                                } else {
                                    Some(format!("https://www.reddit.com{permalink}"))
                                },
                                author: d.get("author").and_then(Value::as_str).map(String::from),
                                community: d
                                    .get("subreddit")
                                    .and_then(Value::as_str)
                                    .map(|s| format!("r/{s}")),
                                created_at: if created > 0 {
                                    Some(crate::util::iso_from_unix(created))
                                } else {
                                    None
                                },
                                engagement: score.saturating_add(comments.saturating_mul(2)),
                                metrics: json!({"score": score, "comments": comments}),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            posts.sort_by_key(|b| std::cmp::Reverse(b.engagement));
            Ok(posts)
        })
        .await?;
    Ok(got.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_strip_and_entities() {
        assert_eq!(
            strip_html("<p>Coffee &amp; cream</p><p>next</p>"),
            "Coffee & cream next"
        );
    }

    #[test]
    fn social_window_parses() {
        assert_eq!(SocialWindow::parse("week").unwrap(), SocialWindow::Week);
        assert_eq!(SocialWindow::parse("30d").unwrap(), SocialWindow::Month);
        assert!(SocialWindow::parse("decade").is_err());
    }
}
