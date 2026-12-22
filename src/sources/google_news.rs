//! Google News RSS search (keyless, edition-aware).

use reqwest::Method;

use crate::config::hl_for_geo;
use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};
use crate::sources::rss::{NewsArticle, parse_google_news_rss};

/// Up to ~100 recent articles for a query in a Google News edition.
pub async fn search(engine: &Engine, ctx: &CallCtx, query: &str, geo: &str) -> Result<Vec<NewsArticle>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let geo = geo.trim().to_ascii_uppercase();
    let gl = if geo.is_empty() {
        "US".to_string()
    } else {
        geo.split('-').next().unwrap_or("US").to_string()
    };
    // News CEID is an edition, not a UI preference: do not use the pinned Trends language here.
    let hl = hl_for_geo(&gl).to_string();
    let lang = hl.split('-').next().unwrap_or("en");
    let ceid = format!("{gl}:{lang}");
    let key = cache_key("google_news_rss", &[&query.to_lowercase(), &gl, &hl]);
    let url = format!("{}/rss/search", engine.settings().news_base);
    let ttl = engine.settings().news_ttl;
    let ua = engine.settings().google_ua().to_string();
    let q_owned = query.to_string();
    let got = engine
        .cached(ctx, "google_news", &key, ttl, || async {
            let params = [
                ("q", q_owned.as_str()),
                ("hl", hl.as_str()),
                ("gl", gl.as_str()),
                ("ceid", ceid.as_str()),
            ];
            let headers = [
                ("Accept", "application/rss+xml, application/xml, text/xml, */*"),
                ("User-Agent", ua.as_str()),
                ("Accept-Language", "en-US,en;q=0.8"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_news",
                    "google_news",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let articles = parse_google_news_rss(&resp.body).inspect_err(|e| {
                engine.note_source_error("google_news", &e.to_string());
            })?;
            Ok(articles)
        })
        .await?;
    Ok(got.value)
}
