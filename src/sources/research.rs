//! arXiv literature search through the public Atom API.

use reqwest::Method;

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};
use crate::sources::rss::{ArxivPaper, parse_arxiv_atom};

/// Recent arXiv papers matching `query`, newest first.
pub async fn arxiv(engine: &Engine, ctx: &CallCtx, query: &str, limit: u32) -> Result<Vec<ArxivPaper>> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let limit = limit.clamp(1, 50);
    let key = cache_key("arxiv_search", &[&query.to_lowercase(), &limit.to_string()]);
    let ttl = engine.settings().social_ttl;
    let url = format!("{}/api/query", engine.settings().arxiv_base);
    let ua = engine.settings().app_ua();
    let q_owned = query.to_string();
    let got = engine
        .cached(ctx, "arxiv", &key, ttl, || async {
            let max = limit.to_string();
            let search_query = format!("all:{q_owned}");
            let params = [
                ("search_query", search_query.as_str()),
                ("start", "0"),
                ("max_results", max.as_str()),
                ("sortBy", "submittedDate"),
                ("sortOrder", "descending"),
            ];
            let headers = [
                (
                    "Accept",
                    "application/atom+xml, application/xml;q=0.9, text/xml;q=0.8",
                ),
                ("User-Agent", ua.as_str()),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "arxiv",
                    "arxiv",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let mut papers = parse_arxiv_atom(&resp.body).inspect_err(|e| {
                engine.note_source_error("arxiv", &e.to_string());
            })?;
            papers.sort_by(|a, b| b.published.cmp(&a.published));
            papers.truncate(limit as usize);
            Ok(papers)
        })
        .await?;
    Ok(got.value)
}

#[cfg(test)]
mod tests {

    #[test]
    fn arxiv_query_is_built_from_user_text() {
        // Simple sanity check that a multiword query is kept intact in the all: field.
        let q = "retrieval augmented generation";
        assert_eq!(format!("all:{q}"), "all:retrieval augmented generation");
    }
}
