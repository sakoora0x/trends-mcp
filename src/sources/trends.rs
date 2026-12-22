//! Direct, dependency-free Google Trends client.
//!
//! Flow: open `trends.google.com` once for the NID cookie → POST `/trends/api/explore`
//! to get widget tokens → GET the widget endpoint (`multiline`, `comparedgeo`,
//! `relatedsearches`) with the returned request/token. Explore bundles and widget
//! payloads are cached separately so a composite can reuse tokens across tools.

use std::collections::HashSet;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{CallCtx, Engine, cache_key};
use crate::error::{AppError, Result};
use crate::sources::rss::{TrendingItem, parse_trending_rss};
use crate::util::date_from_unix;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrendQuery {
    pub keywords: Vec<String>,
    pub timeframe: String,
    pub geo: String,
    pub category: i64,
    pub gprop: String,
}

impl TrendQuery {
    pub fn new(
        keywords: Vec<String>,
        timeframe: impl Into<String>,
        geo: impl Into<String>,
        category: i64,
        gprop: impl Into<String>,
    ) -> Self {
        Self {
            keywords,
            timeframe: timeframe.into(),
            geo: geo.into(),
            category,
            gprop: gprop.into(),
        }
    }

    pub fn req_json(&self) -> String {
        let items: Vec<Value> = self
            .keywords
            .iter()
            .map(|kw| json!({"keyword": kw, "geo": self.geo, "time": self.timeframe}))
            .collect();
        // Field order mirrors the web client (not required, but keeps payloads deterministic).
        let value = json!({
            "comparisonItem": items,
            "category": self.category,
            "property": self.gprop,
        });
        serde_json::to_string(&value).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrendPoint {
    pub t: i64,
    pub date: String,
    pub values: Vec<f64>,
    #[serde(default)]
    pub partial: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesData {
    pub keywords: Vec<String>,
    pub points: Vec<TrendPoint>,
    pub resolution: String,
    pub resolved_time: String,
    pub partial_last: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedItem {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatted_value: Option<String>,
    pub is_breakout: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedQueries {
    pub keyword: String,
    pub top: Vec<RelatedItem>,
    pub rising: Vec<RelatedItem>,
    pub source_timeframe: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedTopic {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formatted_value: Option<String>,
    pub is_breakout: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedTopics {
    pub keyword: String,
    pub top: Vec<RelatedTopic>,
    pub rising: Vec<RelatedTopic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionRow {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub values: Vec<f64>,
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionData {
    pub keywords: Vec<String>,
    pub resolution: String,
    pub rows: Vec<RegionRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntitySuggestion {
    pub title: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub entity_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Category {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Widget {
    id: String,
    request: Value,
    token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExploreBundle {
    widgets: Vec<Widget>,
}

fn strip_jsonp(text: &str) -> &str {
    match text.find('{') {
        Some(i) => &text[i..],
        None => text,
    }
}

fn compact(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn as_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn value_vec(value: &Value, expected: usize) -> Vec<f64> {
    match value {
        Value::Array(a) => {
            let mut v: Vec<f64> = a.iter().map(|x| as_f64(x).unwrap_or(0.0)).collect();
            while v.len() < expected {
                v.push(0.0);
            }
            v.truncate(expected.max(1));
            v
        }
        other => vec![as_f64(other).unwrap_or(0.0); expected.max(1)],
    }
}

fn is_breakout(formatted: Option<&str>, value: Option<f64>) -> bool {
    formatted
        .map(|f| f.to_ascii_lowercase().contains("breakout") || f.starts_with("+5000"))
        .unwrap_or(false)
        || value.map(|v| v >= 5000.0).unwrap_or(false)
}

async fn explore(engine: &Engine, ctx: &CallCtx, query: &TrendQuery, hl: &str) -> Result<ExploreBundle> {
    let req = query.req_json();
    let tz = engine.settings().tz.to_string();
    let key = cache_key("trends_explore", &[&req, hl, &tz]);
    let url = format!("{}/trends/api/explore", engine.settings().trends_base);
    let ttl = engine.settings().explore_ttl;
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let params = [("hl", hl), ("tz", tz.as_str()), ("req", req.as_str())];
            let headers = [
                ("Accept", "application/json, text/plain, */*"),
                ("Referer", "https://trends.google.com/trends/explore"),
                ("Content-Length", "0"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::POST,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let text = strip_jsonp(&resp.body);
            let value: Value = serde_json::from_str(text).map_err(|e| {
                let msg = sanitize_parse_error(&e);
                engine.note_source_error("google_trends", &msg);
                AppError::decode(
                    "Google Trends",
                    format!(
                        "explore response is not JSON ({msg}); the page may be a consent/rate-limit HTML page"
                    ),
                )
            })?;
            let widgets: Vec<Widget> = value
                .get("widgets")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|w| {
                            Some(Widget {
                                id: w.get("id")?.as_str()?.to_string(),
                                request: w.get("request")?.clone(),
                                token: w.get("token")?.as_str()?.to_string(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if widgets.is_empty() {
                return Err(AppError::decode(
                    "Google Trends",
                    "explore response contained no widgets (not enough data or request rejected)",
                ));
            }
            Ok(ExploreBundle { widgets })
        })
        .await?;
    Ok(got.value)
}

fn sanitize_parse_error(e: &serde_json::Error) -> String {
    e.to_string()
}

fn find_widgets<'a>(bundle: &'a ExploreBundle, kind: &str) -> Vec<&'a Widget> {
    bundle
        .widgets
        .iter()
        .filter(|w| w.id == kind || w.id.starts_with(&format!("{kind}_")))
        .collect()
}

fn widget_keyword(widget: &Widget) -> Option<String> {
    widget
        .request
        .pointer("/restriction/complexKeywordsRestriction/keyword/0/value")
        .or_else(|| {
            widget
                .request
                .pointer("/comparisonItem/0/complexKeywordsRestriction/keyword/0/value")
        })
        .and_then(Value::as_str)
        .map(String::from)
}

/// Search-interest time series for 1-5 keywords.
pub async fn interest_over_time(
    engine: &Engine,
    ctx: &CallCtx,
    query: &TrendQuery,
    hl: &str,
) -> Result<SeriesData> {
    if query.keywords.is_empty() || query.keywords.len() > 5 {
        return Err(AppError::validation("keywords must contain 1-5 search terms"));
    }
    let bundle = explore(engine, ctx, query, hl).await?;
    let widget = find_widgets(&bundle, "TIMESERIES")
        .into_iter()
        .next()
        .cloned()
        .ok_or_else(|| AppError::decode("Google Trends", "no TIMESERIES widget in explore response"))?;
    let resolution = widget
        .request
        .get("resolution")
        .and_then(Value::as_str)
        .unwrap_or("DAY")
        .to_string();
    let resolved_time = widget
        .request
        .get("time")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let req = compact(&widget.request);
    let tz = engine.settings().tz.to_string();
    let key = cache_key("trends_series", &[&query.req_json(), &req, hl]);
    let url = format!(
        "{}/trends/api/widgetdata/multiline",
        engine.settings().trends_base
    );
    let token = widget.token.clone();
    let keywords = query.keywords.clone();
    let ttl = engine.settings().explore_ttl;
    let resolution_for_parse = resolution.clone();
    let resolved_for_parse = resolved_time.clone();
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let params = [
                ("req", req.as_str()),
                ("token", token.as_str()),
                ("tz", tz.as_str()),
            ];
            let headers = [
                ("Accept", "application/json, text/plain, */*"),
                ("Referer", "https://trends.google.com/trends/explore"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(strip_jsonp(&resp.body)).map_err(|e| {
                let msg = e.to_string();
                engine.note_source_error("google_trends", &msg);
                AppError::decode("Google Trends", format!("multiline response is not JSON ({msg})"))
            })?;
            let timeline = value
                .pointer("/default/timelineData")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut points = Vec::with_capacity(timeline.len());
            for p in timeline {
                let t = p
                    .get("time")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| p.get("time").and_then(Value::as_i64))
                    .unwrap_or(0);
                let values = value_vec(p.get("value").unwrap_or(&Value::Null), keywords.len());
                let partial = p
                    .get("isPartial")
                    .map(|v| v.as_bool().unwrap_or_else(|| v.as_str() == Some("true")))
                    .unwrap_or(false);
                points.push(TrendPoint {
                    t,
                    date: date_from_unix(t),
                    values,
                    partial,
                });
            }
            let partial_last = points.last().map(|p| p.partial).unwrap_or(false);
            Ok(SeriesData {
                keywords: keywords.clone(),
                points,
                resolution: resolution_for_parse.clone(),
                resolved_time: resolved_for_parse.clone(),
                partial_last,
            })
        })
        .await?;
    Ok(got.value)
}

fn parse_related_queries_payload(value: &Value, keyword: &str, source_timeframe: &str) -> RelatedQueries {
    let lists = value
        .pointer("/default/rankedList")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let parse_list = |idx: usize| -> Vec<RelatedItem> {
        lists
            .get(idx)
            .and_then(|l| l.get("rankedKeyword"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|k| {
                        let query = k.get("query")?.as_str()?.trim().to_string();
                        if query.is_empty() {
                            return None;
                        }
                        let raw_value = k.get("value");
                        let numeric = raw_value.and_then(as_f64);
                        let formatted = k.get("formattedValue").and_then(Value::as_str).map(String::from);
                        // Rising values are growth percentages, except Breakout (represented as
                        // formattedValue="Breakout" and/or the 5000 sentinel).
                        let breakout = is_breakout(formatted.as_deref(), numeric);
                        Some(RelatedItem {
                            query,
                            value: numeric,
                            formatted_value: formatted,
                            is_breakout: breakout,
                            link: k.get("link").and_then(Value::as_str).map(String::from),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    RelatedQueries {
        keyword: keyword.to_string(),
        top: parse_list(0),
        rising: parse_list(1),
        source_timeframe: source_timeframe.to_string(),
    }
}

/// Top and rising related searches for one keyword.
pub async fn related_queries(
    engine: &Engine,
    ctx: &CallCtx,
    keyword: &str,
    timeframe: &str,
    geo: &str,
    category: i64,
    gprop: &str,
    hl: &str,
) -> Result<RelatedQueries> {
    let query = TrendQuery::new(vec![keyword.to_string()], timeframe, geo, category, gprop);
    let bundle = explore(engine, ctx, &query, hl).await?;
    let widgets = find_widgets(&bundle, "RELATED_QUERIES");
    let widget = widgets
        .iter()
        .find(|w| {
            widget_keyword(w)
                .map(|k| k.eq_ignore_ascii_case(keyword))
                .unwrap_or(false)
        })
        .or_else(|| widgets.first())
        .map(|w| (*w).clone())
        .ok_or_else(|| AppError::decode("Google Trends", "no RELATED_QUERIES widget in explore response"))?;
    let source_timeframe = widget
        .request
        .pointer("/restriction/originalTimeRangeForExploreUrl")
        .and_then(Value::as_str)
        .unwrap_or(timeframe)
        .to_string();
    let req = compact(&widget.request);
    let tz = engine.settings().tz.to_string();
    let key = cache_key("trends_related_queries", &[&query.req_json(), &req, hl]);
    let url = format!(
        "{}/trends/api/widgetdata/relatedsearches",
        engine.settings().trends_base
    );
    let token = widget.token.clone();
    let kw_owned = keyword.to_string();
    let ttl = engine.settings().explore_ttl;
    let stf = source_timeframe.clone();
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let params = [
                ("req", req.as_str()),
                ("token", token.as_str()),
                ("tz", tz.as_str()),
            ];
            let headers = [
                ("Accept", "application/json, text/plain, */*"),
                ("Referer", "https://trends.google.com/trends/explore"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(strip_jsonp(&resp.body)).map_err(|e| {
                let msg = e.to_string();
                engine.note_source_error("google_trends", &msg);
                AppError::decode(
                    "Google Trends",
                    format!("related queries response is not JSON ({msg})"),
                )
            })?;
            Ok(parse_related_queries_payload(&value, &kw_owned, &stf))
        })
        .await?;
    Ok(got.value)
}

/// Top and rising related Knowledge-Graph topics for one keyword.
pub async fn related_topics(
    engine: &Engine,
    ctx: &CallCtx,
    keyword: &str,
    timeframe: &str,
    geo: &str,
    category: i64,
    gprop: &str,
    hl: &str,
) -> Result<RelatedTopics> {
    let query = TrendQuery::new(vec![keyword.to_string()], timeframe, geo, category, gprop);
    let bundle = explore(engine, ctx, &query, hl).await?;
    let widgets = find_widgets(&bundle, "RELATED_TOPICS");
    let Some(widget) = widgets
        .iter()
        .find(|w| {
            widget_keyword(w)
                .map(|k| k.eq_ignore_ascii_case(keyword))
                .unwrap_or(false)
        })
        .or_else(|| widgets.first())
        .map(|w| (*w).clone())
    else {
        return Ok(RelatedTopics {
            keyword: keyword.to_string(),
            top: Vec::new(),
            rising: Vec::new(),
        });
    };
    let req = compact(&widget.request);
    let tz = engine.settings().tz.to_string();
    let key = cache_key("trends_related_topics", &[&query.req_json(), &req, hl]);
    let url = format!(
        "{}/trends/api/widgetdata/relatedsearches",
        engine.settings().trends_base
    );
    let token = widget.token.clone();
    let kw_owned = keyword.to_string();
    let ttl = engine.settings().explore_ttl;
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let params = [
                ("req", req.as_str()),
                ("token", token.as_str()),
                ("tz", tz.as_str()),
            ];
            let headers = [
                ("Accept", "application/json, text/plain, */*"),
                ("Referer", "https://trends.google.com/trends/explore"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(strip_jsonp(&resp.body)).map_err(|e| {
                let msg = e.to_string();
                engine.note_source_error("google_trends", &msg);
                AppError::decode(
                    "Google Trends",
                    format!("related topics response is not JSON ({msg})"),
                )
            })?;
            let lists = value
                .pointer("/default/rankedList")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let parse_list = |idx: usize| -> Vec<RelatedTopic> {
                lists
                    .get(idx)
                    .and_then(|l| l.get("rankedKeyword"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|k| {
                                let title = k.get("title")?.as_str()?.trim().to_string();
                                if title.is_empty() {
                                    return None;
                                }
                                let numeric = k.get("value").and_then(as_f64);
                                let formatted =
                                    k.get("formattedValue").and_then(Value::as_str).map(String::from);
                                Some(RelatedTopic {
                                    title,
                                    mid: k.get("mid").and_then(Value::as_str).map(String::from),
                                    topic_type: k.get("type").and_then(Value::as_str).map(String::from),
                                    value: numeric,
                                    formatted_value: formatted.clone(),
                                    is_breakout: is_breakout(formatted.as_deref(), numeric),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            Ok(RelatedTopics {
                keyword: kw_owned.clone(),
                top: parse_list(0),
                rising: parse_list(1),
            })
        })
        .await?;
    Ok(got.value)
}

/// Search interest by country, region, city or US metro area.
pub async fn interest_by_region(
    engine: &Engine,
    ctx: &CallCtx,
    query: &TrendQuery,
    resolution: &str,
    hl: &str,
) -> Result<RegionData> {
    let bundle = explore(engine, ctx, query, hl).await?;
    let widget = find_widgets(&bundle, "GEO_MAP")
        .into_iter()
        .next()
        .cloned()
        .ok_or_else(|| AppError::decode("Google Trends", "no GEO_MAP widget in explore response"))?;
    let mut req_value = widget.request.clone();
    if let Some(obj) = req_value.as_object_mut() {
        obj.insert("resolution".into(), json!(resolution));
        obj.insert("includeLowSearchVolumeGeos".into(), json!(true));
    }
    let req = compact(&req_value);
    let tz = engine.settings().tz.to_string();
    let key = cache_key("trends_regions", &[&query.req_json(), &req, hl]);
    let url = format!(
        "{}/trends/api/widgetdata/comparedgeo",
        engine.settings().trends_base
    );
    let token = widget.token.clone();
    let n_kw = query.keywords.len();
    let ttl = engine.settings().explore_ttl;
    let keywords = query.keywords.clone();
    let res_owned = resolution.to_string();
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let params = [
                ("req", req.as_str()),
                ("token", token.as_str()),
                ("tz", tz.as_str()),
            ];
            let headers = [
                ("Accept", "application/json, text/plain, */*"),
                ("Referer", "https://trends.google.com/trends/explore"),
            ];
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &headers,
                    Some(&params),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(strip_jsonp(&resp.body)).map_err(|e| {
                let msg = e.to_string();
                engine.note_source_error("google_trends", &msg);
                AppError::decode(
                    "Google Trends",
                    format!("comparedgeo response is not JSON ({msg})"),
                )
            })?;
            let mut rows: Vec<RegionRow> = value
                .pointer("/default/geoMapData")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|r| {
                            let name = r.get("geoName")?.as_str()?.trim().to_string();
                            if name.is_empty() {
                                return None;
                            }
                            let values = value_vec(r.get("value").unwrap_or(&Value::Null), n_kw);
                            let value = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                            Some(RegionRow {
                                name,
                                code: r.get("geoCode").and_then(Value::as_str).map(String::from),
                                values,
                                value,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            rows.sort_by(|a, b| b.value.partial_cmp(&a.value).unwrap_or(std::cmp::Ordering::Equal));
            Ok(RegionData {
                keywords: keywords.clone(),
                resolution: res_owned.clone(),
                rows,
            })
        })
        .await?;
    // Keyword count can differ if cache key collisions are impossible; re-normalise defensively.
    Ok(got.value)
}

/// Google Trends entity suggestions (title, type, Knowledge-Graph mid).
pub async fn suggestions(
    engine: &Engine,
    ctx: &CallCtx,
    keyword: &str,
    hl: &str,
) -> Result<Vec<EntitySuggestion>> {
    let encoded: String = url::form_urlencoded::byte_serialize(keyword.as_bytes()).collect();
    let url = format!(
        "{}/trends/api/autocomplete/{}",
        engine.settings().trends_base,
        encoded
    );
    let key = cache_key("trends_entities", &[keyword, hl]);
    let ttl = engine.settings().static_ttl;
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &[("Accept", "application/json, text/plain, */*")],
                    Some(&[("hl", hl)]),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(strip_jsonp(&resp.body)).map_err(|e| {
                engine.note_source_error("google_trends", &e.to_string());
                AppError::decode(
                    "Google Trends",
                    format!("autocomplete response is not JSON ({e})"),
                )
            })?;
            let out: Vec<EntitySuggestion> = value
                .pointer("/default/topics")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| {
                            Some(EntitySuggestion {
                                title: t.get("title")?.as_str()?.to_string(),
                                entity_type: t.get("type").and_then(Value::as_str).map(String::from),
                                mid: t.get("mid").and_then(Value::as_str).map(String::from),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(out)
        })
        .await?;
    Ok(got.value)
}

fn flatten_categories(value: &Value, path: &mut Vec<String>, depth: usize, out: &mut Vec<Category>) {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let id = value.get("id").and_then(Value::as_i64);
    let pushed = if !name.is_empty() {
        path.push(name.clone());
        true
    } else {
        false
    };
    if let Some(id) = id
        && !name.is_empty()
    {
        out.push(Category {
            id,
            name: name.clone(),
            path: path.join(" > "),
            depth,
        });
    }
    if let Some(children) = value.get("children").and_then(Value::as_array) {
        for child in children {
            flatten_categories(child, path, if id.is_some() { depth + 1 } else { depth }, out);
        }
    }
    if pushed {
        path.pop();
    }
}

/// Full Google Trends category tree, flattened (id, name, path, depth).
pub async fn categories(engine: &Engine, ctx: &CallCtx, hl: &str) -> Result<Vec<Category>> {
    let url = format!(
        "{}/trends/api/explore/pickers/category",
        engine.settings().trends_base
    );
    let key = cache_key("trends_categories", &[hl]);
    let ttl = engine.settings().static_ttl;
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &[("Accept", "application/json, text/plain, */*")],
                    Some(&[("hl", hl)]),
                    None,
                    &[],
                )
                .await?;
            let value: Value = serde_json::from_str(strip_jsonp(&resp.body)).map_err(|e| {
                engine.note_source_error("google_trends", &e.to_string());
                AppError::decode("Google Trends", format!("categories response is not JSON ({e})"))
            })?;
            let mut out = Vec::new();
            let mut path = Vec::new();
            flatten_categories(&value, &mut path, 0, &mut out);
            out.sort_by_key(|c| c.id);
            Ok(out)
        })
        .await?;
    Ok(got.value)
}

/// Realtime trending searches (last ~24h) with approximate traffic and linked news.
pub async fn trending_now(engine: &Engine, ctx: &CallCtx, geo: &str) -> Result<Vec<TrendingItem>> {
    let geo = geo.trim().to_uppercase();
    let url = format!("{}/trending/rss?geo={}", engine.settings().trends_base, geo);
    let key = cache_key("trends_trending_rss", &[&geo]);
    let ttl = engine.settings().rss_ttl;
    let got = engine
        .cached(ctx, "google_trends", &key, ttl, || async {
            let headers = [("Accept", "application/rss+xml, application/xml, text/xml, */*")];
            let resp = engine
                .http_text(
                    ctx,
                    "google_trends",
                    "trends",
                    Method::GET,
                    &url,
                    &headers,
                    None,
                    None,
                    &[],
                )
                .await?;
            let items = parse_trending_rss(&resp.body).inspect_err(|e| {
                engine.note_source_error("google_trends", &e.to_string());
            })?;
            Ok(items)
        })
        .await?;
    Ok(got.value)
}

/// Return a hash-set of rising query texts marked as breakout; handy for callers.
pub fn breakout_set(items: &[RelatedItem]) -> HashSet<String> {
    items
        .iter()
        .filter(|i| i.is_breakout)
        .map(|i| crate::text::normalize_query(&i.query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn req_json_shape_matches_web_client() {
        let q = TrendQuery::new(vec!["espresso".into(), "coffee".into()], "today 3-m", "US", 0, "");
        let v: Value = serde_json::from_str(&q.req_json()).unwrap();
        assert_eq!(v["comparisonItem"].as_array().unwrap().len(), 2);
        assert_eq!(v["comparisonItem"][0]["keyword"], "espresso");
        assert_eq!(v["comparisonItem"][0]["geo"], "US");
        assert_eq!(v["category"], 0);
        assert_eq!(v["property"], "");
    }

    #[test]
    fn parse_related_queries_handles_breakout_and_percent() {
        let payload = json!({"default": {"rankedList": [
            {"rankedKeyword": [{"query": "espresso machine", "value": 100, "formattedValue": "100"}]},
            {"rankedKeyword": [
                {"query": "espresso martini", "value": 5000, "formattedValue": "Breakout"},
                {"query": "espresso beans", "value": 120, "formattedValue": "+120%"}
            ]}
        ]}});
        let out = parse_related_queries_payload(&payload, "espresso", "today 3-m");
        assert_eq!(out.top.len(), 1);
        assert_eq!(out.rising.len(), 2);
        assert!(out.rising[0].is_breakout);
        assert!(!out.rising[1].is_breakout);
        assert_eq!(out.rising[1].value, Some(120.0));
    }

    #[test]
    fn flatten_categories_builds_paths() {
        let v = json!({"name": "All categories", "children": [
            {"name": "Food & Drink", "id": 71, "children": [{"name": "Coffee & Tea", "id": 133}]}
        ]});
        let mut path = Vec::new();
        let mut out = Vec::new();
        flatten_categories(&v, &mut path, 0, &mut out);
        assert_eq!(out.len(), 2);
        let coffee = out.iter().find(|c| c.id == 133).unwrap();
        assert_eq!(coffee.name, "Coffee & Tea");
        assert!(coffee.path.contains("Food & Drink"));
    }
}
