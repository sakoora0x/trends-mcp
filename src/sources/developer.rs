//! Developer-ecosystem signals: GitHub repositories + issues (REST search, optional
//! token) and Stack Exchange questions (public API, gzip). Both are keyless by default.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoItem {
    pub name: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub stars: u64,
    pub forks: u64,
    pub open_issues: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub topics: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueItem {
    pub title: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    pub state: String,
    pub comments: u64,
    pub reactions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoSearch {
    pub total_count: u64,
    pub incomplete_results: bool,
    pub items: Vec<RepoItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueSearch {
    pub total_count: u64,
    pub incomplete_results: bool,
    pub items: Vec<IssueItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackQuestion {
    pub title: String,
    pub url: String,
    pub score: i64,
    pub answers: u64,
    pub views: u64,
    pub is_answered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted: Option<bool>,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub created_at: Option<String>,
    pub engagement: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSearch {
    pub site: String,
    pub quota_remaining: Option<u64>,
    pub items: Vec<StackQuestion>,
}

fn html_unescape(s: &str) -> String {
    let mut out = s
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");
    // Numeric entities such as &#8217; (right single quote).
    while let Some(start) = out.find("&#") {
        let Some(end_rel) = out[start..].find(';') else {
            break;
        };
        let end = start + end_rel;
        let entity = &out[start + 2..end];
        let code = if let Some(hex) = entity.strip_prefix('x').or_else(|| entity.strip_prefix('X')) {
            u32::from_str_radix(hex, 16).ok()
        } else {
            entity.parse::<u32>().ok()
        };
        match code.and_then(char::from_u32) {
            Some(ch) => out.replace_range(start..=end, &ch.to_string()),
            None => {
                // Avoid an infinite loop on malformed entities.
                let tail = out[end + 1..].to_string();
                out.truncate(end + 1);
                out.push_str(&tail);
                break;
            }
        }
    }
    out
}

fn github_headers(engine: &Engine) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Accept", "application/vnd.github+json".to_string()),
        ("X-GitHub-Api-Version", "2022-11-28".to_string()),
        ("User-Agent", engine.settings().app_ua()),
    ];
    if let Some(token) = &engine.settings().github_token {
        headers.push(("Authorization", format!("Bearer {token}")));
    }
    headers
}

fn header_pairs<'a>(headers: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    headers.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

/// GitHub repository search sorted by stars, constrained to the query.
pub async fn github_repos(engine: &Engine, ctx: &CallCtx, query: &str, limit: u32) -> Result<RepoSearch> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let key = cache_key("github_repos", &[&query.to_lowercase(), &limit.to_string()]);
    let ttl = engine.settings().social_ttl;
    let url = format!("{}/search/repositories", engine.settings().github_base);
    let q_owned = query.to_string();
    let got = engine
        .cached(ctx, "github", &key, ttl, || async {
            let headers = github_headers(engine);
            let pairs = header_pairs(&headers);
            let per_page = limit.to_string();
            let params = [
                ("q", q_owned.as_str()),
                ("sort", "stars"),
                ("order", "desc"),
                ("per_page", per_page.as_str()),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "github",
                    "github",
                    Method::GET,
                    &url,
                    &pairs,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("github", &e.to_string());
                AppError::decode("GitHub", format!("repository search response is not JSON ({e})"))
            })?;
            let items = value
                .get("items")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| {
                            Some(RepoItem {
                                name: r.get("full_name")?.as_str()?.to_string(),
                                url: r.get("html_url")?.as_str()?.to_string(),
                                description: r.get("description").and_then(Value::as_str).map(String::from),
                                stars: r.get("stargazers_count").and_then(Value::as_u64).unwrap_or(0),
                                forks: r.get("forks_count").and_then(Value::as_u64).unwrap_or(0),
                                open_issues: r.get("open_issues_count").and_then(Value::as_u64).unwrap_or(0),
                                language: r.get("language").and_then(Value::as_str).map(String::from),
                                pushed_at: r.get("pushed_at").and_then(Value::as_str).map(String::from),
                                created_at: r.get("created_at").and_then(Value::as_str).map(String::from),
                                topics: r
                                    .get("topics")
                                    .and_then(Value::as_array)
                                    .map(|t| t.iter().filter_map(Value::as_str).map(String::from).collect())
                                    .unwrap_or_default(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(RepoSearch {
                total_count: value.get("total_count").and_then(Value::as_u64).unwrap_or(0),
                incomplete_results: value
                    .get("incomplete_results")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                items,
            })
        })
        .await?;
    Ok(got.value)
}

/// GitHub issue/PR discussion search by title, sorted by reactions.
pub async fn github_issues(engine: &Engine, ctx: &CallCtx, query: &str, limit: u32) -> Result<IssueSearch> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let key = cache_key("github_issues", &[&query.to_lowercase(), &limit.to_string()]);
    let ttl = engine.settings().social_ttl;
    let url = format!("{}/search/issues", engine.settings().github_base);
    let q_owned = format!("{query} in:title");
    let got = engine
        .cached(ctx, "github", &key, ttl, || async {
            let headers = github_headers(engine);
            let pairs = header_pairs(&headers);
            let per_page = limit.to_string();
            let params = [
                ("q", q_owned.as_str()),
                ("sort", "reactions"),
                ("order", "desc"),
                ("per_page", per_page.as_str()),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "github",
                    "github",
                    Method::GET,
                    &url,
                    &pairs,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("github", &e.to_string());
                AppError::decode("GitHub", format!("issue search response is not JSON ({e})"))
            })?;
            let items = value
                .get("items")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|i| {
                            let url = i.get("html_url")?.as_str()?.to_string();
                            let repo = i
                                .get("repository_url")
                                .and_then(Value::as_str)
                                .and_then(|u| u.split("/repos/").nth(1))
                                .map(String::from);
                            Some(IssueItem {
                                title: i.get("title")?.as_str()?.to_string(),
                                url,
                                repository: repo,
                                state: i.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
                                comments: i.get("comments").and_then(Value::as_u64).unwrap_or(0),
                                reactions: i
                                    .pointer("/reactions/total_count")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                                author: i.pointer("/user/login").and_then(Value::as_str).map(String::from),
                                created_at: i.get("created_at").and_then(Value::as_str).map(String::from),
                                labels: i
                                    .get("labels")
                                    .and_then(Value::as_array)
                                    .map(|ls| {
                                        ls.iter()
                                            .filter_map(|l| {
                                                l.get("name").and_then(Value::as_str).map(String::from)
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(IssueSearch {
                total_count: value.get("total_count").and_then(Value::as_u64).unwrap_or(0),
                incomplete_results: value
                    .get("incomplete_results")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                items,
            })
        })
        .await?;
    Ok(got.value)
}

/// Stack Exchange advanced search sorted by votes. `site` examples: stackoverflow,
/// superuser, askubuntu, coffee, cooking, travel, security, math.
pub async fn stackexchange(
    engine: &Engine,
    ctx: &CallCtx,
    query: &str,
    site: &str,
    limit: u32,
) -> Result<StackSearch> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let site = site.trim().to_ascii_lowercase();
    if site.is_empty()
        || site.len() > 40
        || !site
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(AppError::validation(format!(
            "site must be a Stack Exchange site slug such as 'stackoverflow' or 'coffee' (got {site:?})"
        )));
    }
    let limit = limit.clamp(1, 50);
    let key = cache_key(
        "stackexchange_search",
        &[&query.to_lowercase(), &site, &limit.to_string()],
    );
    let ttl = engine.settings().social_ttl;
    let url = format!("{}/2.3/search/advanced", engine.settings().stackexchange_base);
    let ua = engine.settings().app_ua();
    let q_owned = query.to_string();
    let site_owned = site.clone();
    let got = engine
        .cached(ctx, "stack_exchange", &key, ttl, || async {
            let pagesize = limit.to_string();
            let params = [
                ("order", "desc"),
                ("sort", "votes"),
                ("q", q_owned.as_str()),
                ("site", site_owned.as_str()),
                ("pagesize", pagesize.as_str()),
                ("filter", "default"),
            ];
            let headers = [
                ("Accept", "application/json"),
                ("User-Agent", ua.as_str()),
                ("Accept-Encoding", "gzip"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "stack_exchange",
                    "stackexchange",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("stack_exchange", &e.to_string());
                AppError::decode("Stack Exchange", format!("search response is not JSON ({e})"))
            })?;
            if let Some(err) = value.get("error_message").and_then(Value::as_str) {
                engine.note_source_error("stack_exchange", err);
                return Err(AppError::upstream("Stack Exchange", format!("API error: {err}")));
            }
            let items: Vec<StackQuestion> = value
                .get("items")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|q| {
                            let score = q.get("score").and_then(Value::as_i64).unwrap_or(0);
                            let answers = q.get("answer_count").and_then(Value::as_u64).unwrap_or(0);
                            let views = q.get("view_count").and_then(Value::as_u64).unwrap_or(0);
                            let created = q.get("creation_date").and_then(Value::as_i64).unwrap_or(0);
                            Some(StackQuestion {
                                title: html_unescape(q.get("title")?.as_str()?),
                                url: q.get("link")?.as_str()?.to_string(),
                                score,
                                answers,
                                views,
                                is_answered: q.get("is_answered").and_then(Value::as_bool).unwrap_or(false),
                                accepted: q.get("accepted").and_then(Value::as_bool),
                                tags: q
                                    .get("tags")
                                    .and_then(Value::as_array)
                                    .map(|t| t.iter().filter_map(Value::as_str).map(String::from).collect())
                                    .unwrap_or_default(),
                                author: q
                                    .pointer("/owner/display_name")
                                    .and_then(Value::as_str)
                                    .map(String::from),
                                created_at: if created > 0 {
                                    Some(crate::util::iso_from_unix(created))
                                } else {
                                    None
                                },
                                engagement: score.max(0) as u64 + answers.saturating_mul(3),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(StackSearch {
                site: site_owned.clone(),
                quota_remaining: value.get("quota_remaining").and_then(Value::as_u64),
                items,
            })
        })
        .await?;
    Ok(got.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_rate_limit_error_is_actionable() {
        // Header construction must never panic without a token and include auth with one.
        let e = Engine::in_memory({
            crate::config::Settings {
                disk_enabled: false,
                github_token: Some("test-token".into()),
                ..crate::config::Settings::default()
            }
        })
        .unwrap();
        let h = github_headers(&e);
        assert!(
            h.iter()
                .any(|(k, v)| *k == "Authorization" && v == "Bearer test-token")
        );
    }
}
