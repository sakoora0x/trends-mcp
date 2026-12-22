//! Google Autocomplete (the `suggestqueries.google.com` endpoint used by the
//! Firefox search bar). Stable for days, so results are cached for 24 h.

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestResult {
    pub query: String,
    pub suggestions: Vec<String>,
}

pub async fn suggest(engine: &Engine, ctx: &CallCtx, query: &str, geo: &str) -> Result<SuggestResult> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::validation("query must not be empty"));
    }
    let hl = engine.settings().hl_for(geo);
    let gl_country = geo.split('-').next().unwrap_or("").to_ascii_lowercase();
    let gl = if gl_country.is_empty() {
        "us".to_string()
    } else {
        gl_country
    };
    let key = cache_key("google_suggest", &[&query.to_lowercase(), &hl, &gl]);
    let url = format!("{}/complete/search", engine.settings().suggest_base);
    let ttl = engine.settings().static_ttl;
    let ua = engine.settings().google_ua().to_string();
    let accept_lang = format!("{hl},en;q=0.7");
    let q_lower = query.to_string();
    let got = engine
        .cached(ctx, "google_autocomplete", &key, ttl, || async {
            let params = [
                ("client", "firefox"),
                ("q", q_lower.as_str()),
                ("hl", hl.as_str()),
                ("gl", gl.as_str()),
            ];
            let headers = [
                ("Accept", "application/json, text/javascript, */*; q=0.01"),
                ("User-Agent", ua.as_str()),
                ("Accept-Language", accept_lang.as_str()),
                ("Referer", "https://www.google.com/"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_autocomplete",
                    "google_suggest",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(&resp.body).map_err(|e| {
                engine.note_source_error("google_autocomplete", &e.to_string());
                AppError::decode("Google Autocomplete", format!("response is not JSON ({e})"))
            })?;
            let suggestions = value
                .get(1)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect::<Vec<_>>()
                })
                .ok_or_else(|| AppError::decode("Google Autocomplete", "unexpected payload shape"))?;
            Ok(SuggestResult {
                query: q_lower.clone(),
                suggestions,
            })
        })
        .await?;
    Ok(got.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialises_suggest_result() {
        let r: SuggestResult = serde_json::from_value(
            serde_json::json!({"query": "espresso", "suggestions": ["espresso machine"]}),
        )
        .unwrap();
        assert_eq!(r.suggestions.len(), 1);
    }
}
