//! Integration tests against a local mock of Google's Trends, Autocomplete and
//! News endpoints. These exercise the full service stack (explore bundle caching,
//! parsing, analytics, composites, archiving) without touching the real network.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::{Path, Query};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Datelike, Duration as CDuration, Utc};
use serde_json::{Value, json};

use trends_mcp::config::Settings;
use trends_mcp::engine::{CallCtx, Engine};
use trends_mcp::params::*;
use trends_mcp::service::Service;

const START_TS: i64 = 1_640_563_200; // 2021-12-27T00:00:00Z (a Monday)
const POINTS: usize = 260; // five years of weekly points ending 2026-12-21

async fn mock_session() -> impl IntoResponse {
    ([(header::SET_COOKIE, "NID=mock-cookie; Path=/; HttpOnly")], "ok")
}

async fn mock_explore(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let req: Value = q
        .get("req")
        .and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or(Value::Null);
    let items = req
        .get("comparisonItem")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let n = items.len().max(1);
    let keyword = items
        .first()
        .and_then(|i| i.get("keyword"))
        .and_then(Value::as_str)
        .unwrap_or("espresso")
        .to_string();
    if keyword.to_lowercase().contains("ratelimit") {
        return (StatusCode::TOO_MANY_REQUESTS, "rate limited").into_response();
    }
    let widgets = json!([
        {"id": "TIMESERIES", "token": "tok-ts", "request": {"time": "2021-12-27 2026-12-21", "resolution": "WEEK", "comparisonCount": n, "keyword": keyword}},
        {"id": "GEO_MAP", "token": "tok-geo", "request": {"time": "2021-12-27 2026-12-21", "resolution": "COUNTRY"}},
        {"id": "RELATED_QUERIES", "token": "tok-rq", "request": {"restriction": {"originalTimeRangeForExploreUrl": "today 12-m", "complexKeywordsRestriction": {"keyword": [{"value": keyword}]}}, "keywordType": "QUERY"}},
        {"id": "RELATED_TOPICS", "token": "tok-rt", "request": {"restriction": {"originalTimeRangeForExploreUrl": "today 12-m", "complexKeywordsRestriction": {"keyword": [{"value": keyword}]}}, "keywordType": "ENTITY"}}
    ]);
    let body = format!(")]}}'\n{}", json!({"widgets": widgets}));
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], body).into_response()
}

async fn mock_multiline(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let req: Value = q
        .get("req")
        .and_then(|r| serde_json::from_str(r).ok())
        .unwrap_or(Value::Null);
    let n = req.get("comparisonCount").and_then(Value::as_u64).unwrap_or(1) as usize;
    let keyword = req
        .get("keyword")
        .and_then(Value::as_str)
        .unwrap_or("espresso")
        .to_lowercase();
    let mut points = Vec::new();
    if n == 1 && keyword.contains("thin") {
        // 30 weeks, mostly zero, a couple of low readings: thin/noisy data.
        let start = START_TS + (POINTS as i64 - 30) * 7 * 86_400;
        for i in 0..30i64 {
            let ts = start + i * 7 * 86_400;
            let value = match i {
                5 => 15.0,
                12 => 20.0,
                19 => 18.0,
                25 => 10.0,
                29 => 6.0,
                _ => 0.0,
            };
            points.push(json!({"time": ts.to_string(), "value": [value], "isPartial": i == 29}));
        }
    } else if n == 1 && (keyword.contains("trending") || keyword.contains("declining")) {
        // One-year series (no 3-year seasonality possible) with a sharp final 8-week move:
        // trending = accelerating, declining = declining.
        let start = START_TS + (POINTS as i64 - 52) * 7 * 86_400;
        let trending = keyword.contains("trending");
        for i in 0..52usize {
            let ts = start + i as i64 * 7 * 86_400;
            let value = if i < 44 {
                if trending {
                    30.0 + 30.0 * i as f64 / 43.0
                } else {
                    85.0 - 40.0 * i as f64 / 43.0
                }
            } else {
                let k = (i - 43) as f64;
                if trending {
                    62.0 + 33.0 * k / 8.0
                } else {
                    43.0 - 28.0 * k / 8.0
                }
            };
            points.push(json!({"time": ts.to_string(), "value": [value], "isPartial": i == 51}));
        }
    } else {
        for i in 0..POINTS {
            let ts = START_TS + i as i64 * 7 * 86_400;
            let date = chrono::DateTime::from_timestamp(ts, 0).expect("valid timestamp");
            let values: Vec<f64> = if n == 1 {
                if keyword.contains("schedule") {
                    // Seasonal peak three months from "now" so the peak is never "now".
                    let target = (Utc::now().month0() + 3) % 12;
                    let trough = (target + 11) % 12;
                    let m = date.month0();
                    let base = if m == target {
                        92.0 + (i % 3) as f64
                    } else if m == trough {
                        22.0 + (i % 2) as f64
                    } else {
                        50.0 + (i % 4) as f64
                    };
                    vec![base]
                } else {
                    // Default seasonal series: December peak, January trough, flat in between.
                    let base = match date.month() {
                        12 => 92.0 + (i % 3) as f64,
                        1 => 22.0 + (i % 2) as f64,
                        _ => 50.0 + (i % 4) as f64,
                    };
                    vec![base]
                }
            } else {
                let mut v = vec![50.0; n];
                // Two keywords: a steady climb/drop for most of the five years, then a sharp
                // acceleration in the last eight weeks so direction_now flips decisively.
                let tail_start = POINTS - 8;
                if i < tail_start {
                    v[0] = 10.0 + 60.0 * i as f64 / (tail_start - 1) as f64;
                    v[1] = 95.0 - 50.0 * i as f64 / (tail_start - 1) as f64;
                } else {
                    let k = (i - tail_start + 1) as f64;
                    v[0] = 70.0 + 25.0 * k / 8.0;
                    v[1] = 45.0 - 15.0 * k / 8.0;
                }
                v
            };
            points.push(json!({"time": ts.to_string(), "value": values, "isPartial": i == POINTS - 1}));
        }
    }
    let body = format!(")]}}'\n{}", json!({"default": {"timelineData": points}}));
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], body)
}

async fn mock_related(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let req = q.get("req").cloned().unwrap_or_default();
    if req.contains("\"ENTITY\"") {
        return Json(json!({"default": {"rankedList": []}}));
    }
    let top = json!([
        {"query": "espresso machine", "value": 100, "formattedValue": "100"},
        {"query": "espresso beans", "value": 80, "formattedValue": "80"},
        {"query": "espresso cups", "value": 60, "formattedValue": "60"},
        {"query": "espresso grinder", "value": 50, "formattedValue": "50"},
        {"query": "espresso martini", "value": 40, "formattedValue": "40"}
    ]);
    let rising = json!([
        {"query": "espresso martini recipe", "value": 5000, "formattedValue": "Breakout"},
        {"query": "espresso tonic", "value": 150, "formattedValue": "+150%"},
        {"query": "best espresso machine 2026", "value": 80, "formattedValue": "+80%"},
        {"query": "how to descale espresso machine", "value": 60, "formattedValue": "+60%"},
        {"query": "casino bonus espresso", "value": 5000, "formattedValue": "Breakout"},
        {"query": "football scores tonight", "value": 90, "formattedValue": "+90%"}
    ]);
    Json(json!({"default": {"rankedList": [{"rankedKeyword": top}, {"rankedKeyword": rising}]}}))
}

async fn mock_compare(Query(_q): Query<HashMap<String, String>>) -> impl IntoResponse {
    Json(json!({"default": {"geoMapData": [
        {"geoName": "California", "geoCode": "US-CA", "value": [100]},
        {"geoName": "New York", "geoCode": "US-NY", "value": [80]},
        {"geoName": "Texas", "geoCode": "US-TX", "value": [60]},
        {"geoName": "Washington", "geoCode": "US-WA", "value": [40]}
    ]}}))
}

async fn mock_suggest(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let query = q.get("q").cloned().unwrap_or_default();
    let lower = query.to_lowercase();
    let suggestions: Vec<String> = if lower.starts_with("how to") {
        vec![
            "how to descale espresso machine".into(),
            "how to clean an espresso machine".into(),
            format!("{query} at home"),
        ]
    } else if lower.starts_with("what is") {
        vec!["what is espresso crema".into(), "what is espresso roast".into()]
    } else if lower.starts_with("vs") || lower.contains(" vs ") {
        vec!["espresso vs pour over".into(), "espresso vs americano".into()]
    } else if lower == "espresso" {
        vec!["espresso machine".into(), "espresso beans".into()] // not question-shaped: should be dropped
    } else {
        vec![format!("{query} for beginners"), format!("{query} explained")]
    };
    Json(json!([query, suggestions]))
}

async fn mock_entities(Path(_kw): Path<String>) -> impl IntoResponse {
    let body = ")]}'\n".to_string()
        + &json!({"default": {"topics": [
            {"mid": "/m/0ctfk", "title": "Espresso", "type": "Coffee"},
            {"mid": "/m/01vk_m", "title": "Espresso machine", "type": "Topic"}
        ]}})
        .to_string();
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], body)
}

async fn mock_categories() -> impl IntoResponse {
    let body = ")]}'\n".to_string() + &json!({"name": "All categories", "children": [
        {"name": "Food & Drink", "id": 71, "children": [{"name": "Coffee & Tea", "id": 916}, {"name": "Alcoholic Beverages", "id": 915}]},
        {"name": "Computers & Electronics", "id": 5, "children": [{"name": "Software", "id": 21}]}
    ]}).to_string();
    ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], body)
}

async fn mock_trending() -> impl IntoResponse {
    let now = Utc::now();
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss xmlns:ht="https://trends.google.com/trending/rss" version="2.0"><channel><title>Daily trends</title>
<item><title>espresso martini</title><ht:approx_traffic>200,000+</ht:approx_traffic><ht:picture>https://img.example/x.jpg</ht:picture><link>https://trends.google.com/x</link><pubDate>{}</pubDate>
<ht:news_item><ht:news_item_title>Espresso martini is back</ht:news_item_title><ht:news_item_url>https://news.example/a</ht:news_item_url><ht:news_item_source>Wire</ht:news_item_source></ht:news_item></item>
<item><title>local election results</title><ht:approx_traffic>100,000+</ht:approx_traffic><link>https://trends.google.com/y</link><pubDate>{}</pubDate>
<ht:news_item><ht:news_item_title>Election results live</ht:news_item_title><ht:news_item_url>https://news.example/b</ht:news_item_url><ht:news_item_source>Paper</ht:news_item_source></ht:news_item></item>
</channel></rss>"#,
        now.format("%a, %d %b %Y %H:%M:%S +0000"),
        now.format("%a, %d %b %Y %H:%M:%S +0000"),
    );
    ([(header::CONTENT_TYPE, "application/rss+xml")], xml)
}

async fn mock_news(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let query = q.get("q").cloned().unwrap_or_else(|| "espresso".into());
    let lower = query.to_lowercase();
    let now = Utc::now();
    let mut items = String::new();
    // Weak/no recent coverage for declining, thin or rate-limited topics; rich coverage otherwise.
    let weak = lower.contains("declining") || lower.contains("thin") || lower.contains("ratelimit");
    let fixtures: Vec<(&str, i64)> = if weak {
        vec![("Old Post", 24 * 40)]
    } else {
        vec![
            ("Daily Grind", 2),
            ("Coffee Weekly", 20),
            ("Wire Report", 60),
            ("Old Post", 24 * 40),
        ]
    };
    for (i, (publisher, hours_ago)) in fixtures.iter().enumerate() {
        let dt = now - CDuration::hours(*hours_ago);
        items.push_str(&format!(
            "<item><title>{query} story {i} - {publisher}</title><link>https://news.example/{i}</link><pubDate>{}</pubDate><source url=\"https://example.com\">{publisher}</source></item>",
            dt.to_rfc2822()
        ));
    }
    let xml = format!(
        r#"<?xml version="1.0"?><rss version="2.0"><channel><title>News</title>{items}</channel></rss>"#
    );
    ([(header::CONTENT_TYPE, "application/rss+xml")], xml)
}

// ---------------------------------------------------------------- Wikipedia / Wikimedia

async fn mock_wiki(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let search = q.get("srsearch").cloned().unwrap_or_default().to_lowercase();
    let title = if search.contains("espresso")
        && !search.contains("declining")
        && !search.contains("thin")
        && !search.contains("ratelimit")
    {
        if search.contains("machine") || search.contains("best") {
            "Espresso machine"
        } else if search.contains("trending") {
            "Trending espresso"
        } else if search.contains("schedule") {
            "Schedule espresso"
        } else {
            "Espresso"
        }
    } else {
        ""
    };
    let hits = if title.is_empty() {
        json!([])
    } else {
        json!([{"title": title, "pageid": 1234, "wordcount": 5432, "snippet": "<span class=\"searchmatch\">Espresso</span> &amp; coffee"}])
    };
    Json(json!({"query": {"search": hits, "searchinfo": {}}}))
}

async fn mock_pageviews(Path(_rest): Path<String>) -> impl IntoResponse {
    let end = Utc::now().date_naive() - CDuration::days(1);
    let mut items = Vec::new();
    for age in (0..30i64).rev() {
        let date = end - CDuration::days(age);
        let views = 600u64 + ((30 - age) as u64) * 12;
        items.push(json!({"timestamp": format!("{}00", date.format("%Y%m%d")), "views": views}));
    }
    Json(json!({"items": items}))
}

// ---------------------------------------------------------------- HN / GitHub / Stack Exchange / arXiv

async fn mock_hn(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let query = q.get("query").cloned().unwrap_or_default().to_lowercase();
    if query.contains("declining") || query.contains("thin") || query.contains("ratelimit") {
        return Json(json!({"hits": []}));
    }
    let now = Utc::now().timestamp();
    Json(json!({"hits": [
        {"objectID": "1001", "title": format!("A technical deep dive into {query}"), "url": "https://example.com/hn1", "points": 232, "num_comments": 170, "author": "tech", "created_at_i": now - 30 * 86400, "created_at": "2026-11-22T00:00:00Z"},
        {"objectID": "1002", "title": format!("Show HN: open-source {query} tool"), "url": null, "points": 48, "num_comments": 12, "author": "builder", "created_at_i": now - 60 * 86400, "created_at": "2026-10-22T00:00:00Z"}
    ]}))
}

async fn mock_github_repos() -> impl IntoResponse {
    Json(json!({"total_count": 321, "incomplete_results": false, "items": [
        {"full_name": "Zer0-bit/gaggiuino", "html_url": "https://github.com/Zer0-bit/gaggiuino", "description": "A Gaggia Classic control project using microcontrollers.", "stargazers_count": 2724, "forks_count": 390, "open_issues_count": 3, "language": "C++", "pushed_at": "2026-12-01T08:28:41Z", "created_at": "2021-03-31T06:33:55Z", "topics": ["arduino", "espresso", "gaggia"]},
        {"full_name": "example/espresso-logger", "html_url": "https://github.com/example/espresso-logger", "description": "Log espresso shots", "stargazers_count": 120, "forks_count": 10, "open_issues_count": 1, "language": "Rust", "pushed_at": "2026-11-15T08:28:41Z", "created_at": "2024-03-31T06:33:55Z", "topics": ["espresso"]}
    ]}))
}

async fn mock_github_issues() -> impl IntoResponse {
    Json(json!({"total_count": 42, "incomplete_results": false, "items": [
        {"title": "Espresso tests fail on Android 11", "html_url": "https://github.com/android/android-test/issues/751", "repository_url": "https://api.github.com/repos/android/android-test", "state": "open", "comments": 15, "reactions": {"total_count": 45}, "user": {"login": "dev"}, "created_at": "2026-09-28T02:51:17Z", "labels": [{"name": "bug"}]}
    ]}))
}

async fn mock_stackexchange() -> impl IntoResponse {
    let now = Utc::now().timestamp();
    Json(json!({"quota_remaining": 290, "items": [
        {"title": "Why is my espresso shot sour?", "link": "https://coffee.stackexchange.com/questions/1", "score": 26, "answer_count": 7, "view_count": 13682, "is_answered": true, "accepted": true, "tags": ["espresso", "espresso-machine"], "owner": {"display_name": "Rollor"}, "creation_date": now - 90 * 86400},
        {"title": "How often should I descale an espresso machine?", "link": "https://coffee.stackexchange.com/questions/2", "score": 12, "answer_count": 3, "view_count": 4000, "is_answered": true, "tags": ["espresso", "maintenance"], "owner": {"display_name": "Barista"}, "creation_date": now - 30 * 86400}
    ]}))
}

async fn mock_arxiv() -> impl IntoResponse {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
<entry><id>http://arxiv.org/abs/2612.00001v1</id><title>Extraction Dynamics of Espresso Coffee</title><summary>We measure pressure and flow during espresso extraction. Results suggest finer grinding raises yield.</summary><published>2026-12-10T00:00:00Z</published><author><name>Ada Lovelace</name></author><author><name>Alan Turing</name></author><link href="http://arxiv.org/abs/2612.00001v1" rel="alternate"/><link title="pdf" href="http://arxiv.org/pdf/2612.00001v1"/><category term="physics.flu-dyn"/></entry>
<entry><id>http://arxiv.org/abs/2612.00002v1</id><title>A Review of Espresso Machine Temperature Control</title><summary>We review PID control for espresso machines.</summary><published>2026-12-08T00:00:00Z</published><author><name>Grace Hopper</name></author><link href="http://arxiv.org/abs/2612.00002v1" rel="alternate"/><link title="pdf" href="http://arxiv.org/pdf/2612.00002v1"/><category term="eess.SY"/></entry>
</feed>"#;
    ([(header::CONTENT_TYPE, "application/atom+xml")], xml)
}

// ---------------------------------------------------------------- Social

async fn mock_bluesky(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let query = q.get("q").cloned().unwrap_or_default().to_lowercase();
    if query.contains("declining") || query.contains("thin") || query.contains("ratelimit") {
        return Json(json!({"posts": []}));
    }
    let now = Utc::now().to_rfc3339();
    Json(json!({"posts": [
        {"uri": "at://did:plc:abc/app.bsky.feed.post/rkey1", "author": {"handle": "coffee.test", "displayName": "Coffee Tester"}, "record": {"text": format!("Great {query} guide, love the practical tips"), "createdAt": now}, "likeCount": 2000, "repostCount": 100, "replyCount": 12, "quoteCount": 3, "indexedAt": now},
        {"uri": "at://did:plc:def/app.bsky.feed.post/rkey2", "author": {"handle": "second.test"}, "record": {"text": format!("My {query} setup works well"), "createdAt": now}, "likeCount": 20, "repostCount": 2, "replyCount": 1, "quoteCount": 0, "indexedAt": now}
    ]}))
}

async fn mock_lemmy(Query(q): Query<HashMap<String, String>>) -> impl IntoResponse {
    let query = q.get("q").cloned().unwrap_or_default().to_lowercase();
    if query.contains("declining") || query.contains("thin") || query.contains("ratelimit") {
        return Json(json!({"posts": []}));
    }
    let now = Utc::now().to_rfc3339();
    Json(json!({"posts": [
        {"post": {"id": 501, "name": format!("Best {query} setup thread"), "url": "https://example.com/lemmy", "body": format!("Everything about {query} and how to dial it in")}, "creator": {"name": "lemmyfan"}, "community": {"name": "coffee"}, "counts": {"score": 118, "comments": 59, "published": now}}
    ]}))
}

async fn mock_mastodon(Path(tag): Path<String>) -> impl IntoResponse {
    let tag = tag.to_lowercase();
    if tag.contains("declining") || tag.contains("thin") || tag.contains("ratelimit") {
        return Json(json!([]));
    }
    let now = Utc::now().to_rfc3339();
    Json(json!([
        {"id": "1", "created_at": now, "url": "https://mastodon.example/@barista/1", "content": "<p>Great espresso thread &amp; tips for better shots</p>", "account": {"acct": "barista@mastodon.example"}, "favourites_count": 120, "reblogs_count": 30, "replies_count": 8}
    ]))
}

async fn spawn_mock() -> String {
    let app = Router::new()
        .route("/trends/", get(mock_session))
        .route("/trends/api/explore", post(mock_explore))
        .route("/trends/api/widgetdata/multiline", get(mock_multiline))
        .route("/trends/api/widgetdata/relatedsearches", get(mock_related))
        .route("/trends/api/widgetdata/comparedgeo", get(mock_compare))
        .route("/trends/api/autocomplete/{kw}", get(mock_entities))
        .route("/trends/api/explore/pickers/category", get(mock_categories))
        .route("/trending/rss", get(mock_trending))
        .route("/complete/search", get(mock_suggest))
        .route("/rss/search", get(mock_news))
        .route("/wikipedia/w/api.php", get(mock_wiki))
        .route(
            "/wikimedia/api/rest_v1/metrics/pageviews/per-article/{*rest}",
            get(mock_pageviews),
        )
        .route("/hn/api/v1/search", get(mock_hn))
        .route("/github/search/repositories", get(mock_github_repos))
        .route("/github/search/issues", get(mock_github_issues))
        .route("/stackexchange/2.3/search/advanced", get(mock_stackexchange))
        .route("/arxiv/api/query", get(mock_arxiv))
        .route("/bluesky/xrpc/app.bsky.feed.searchPosts", get(mock_bluesky))
        .route("/lemmy/api/v3/search", get(mock_lemmy))
        .route("/mastodon/api/v1/timelines/tag/{tag}", get(mock_mastodon));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

async fn service_with_mock() -> Service {
    let base = spawn_mock().await;
    let settings = Settings {
        disk_enabled: false,
        archive_enabled: true,
        google_min_interval: 0.0,
        suggest_min_interval: 0.0,
        news_min_interval: 0.0,
        jitter: 0.0,
        retries: 0,
        http_timeout: Duration::from_secs(5),
        trends_base: base.clone(),
        suggest_base: base.clone(),
        news_base: base.clone(),
        wikipedia_api_base: Some(format!("{base}/wikipedia")),
        wikimedia_base: format!("{base}/wikimedia"),
        hn_base: format!("{base}/hn"),
        github_base: format!("{base}/github"),
        stackexchange_base: format!("{base}/stackexchange"),
        arxiv_base: format!("{base}/arxiv"),
        bluesky_host: format!("{base}/bluesky"),
        lemmy_host: format!("{base}/lemmy"),
        mastodon_host: format!("{base}/mastodon"),
        ..Settings::default()
    };
    Service::new(Engine::new(settings).expect("engine"))
}

#[tokio::test]
async fn interest_over_time_parses_series_and_reuses_cache() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let args = InterestOverTimeArgs {
        keywords: vec!["espresso".into()],
        timeframe: "today 5-y".into(),
        geo: "US".into(),
        category: 0,
        gprop: String::new(),
    };
    let first = svc
        .interest_over_time(&ctx, args.clone())
        .await
        .expect("interest");
    assert_eq!(first["keywords"][0], "espresso");
    assert_eq!(first["points_total"], POINTS);
    assert!(first["points_returned"].as_u64().unwrap() <= 60);
    assert_eq!(
        first["series"].as_array().unwrap().len(),
        first["points_returned"].as_u64().unwrap() as usize
    );
    assert_eq!(first["partial_last"], true);
    assert_eq!(first["summary"]["espresso"]["points"], POINTS);
    assert!(first["summary"]["espresso"]["mean"].as_f64().unwrap() > 40.0);
    assert!(first["summary"]["espresso"]["lifecycle"]["stage"].is_string());
    assert!(
        first["insights"]["espresso"]
            .as_str()
            .unwrap()
            .contains("Average interest")
    );
    assert!(
        first["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap_or("").contains("partial"))
    );
    let misses_before = ctx.cache_misses();
    assert!(misses_before >= 1);
    let requests_before = ctx.requests();

    // Second identical call must be served from the persistent cache (no extra upstream call).
    let second = svc.interest_over_time(&ctx, args).await.expect("interest cached");
    assert_eq!(
        second["summary"]["espresso"]["mean"],
        first["summary"]["espresso"]["mean"]
    );
    assert_eq!(
        ctx.cache_misses(),
        misses_before,
        "second call should not fetch upstream"
    );
    assert_eq!(
        ctx.requests(),
        requests_before,
        "second call should make zero requests"
    );
    assert!(
        ctx.cache_hits() >= 2,
        "explore bundle + series should both hit cache"
    );
}

#[tokio::test]
async fn compare_keywords_picks_rising_challenger_and_uses_shared_scale() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let out = svc
        .compare_keywords(
            &ctx,
            CompareKeywordsArgs {
                keywords: vec!["espresso".into(), "coffee".into()],
                timeframe: "today 5-y".into(),
                geo: "US".into(),
                category: 0,
                gprop: String::new(),
            },
        )
        .await
        .expect("compare");
    let rows = out["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(out["winner"], "espresso");
    assert!(
        out["winner_reason"]
            .as_str()
            .unwrap()
            .contains("not the level leader")
    );
    let espresso = rows.iter().find(|r| r["keyword"] == "espresso").unwrap();
    let coffee = rows.iter().find(|r| r["keyword"] == "coffee").unwrap();
    assert_eq!(espresso["role"], "rising_challenger");
    assert_eq!(coffee["role"], "declining_leader");
    assert!(espresso["direction_now"] == "rising" && coffee["direction_now"] == "falling");
    let share_sum: f64 = rows.iter().map(|r| r["share_pct"].as_f64().unwrap()).sum();
    assert!(
        (share_sum - 100.0).abs() < 0.5,
        "shares should sum to about 100, got {share_sum}"
    );
    assert!(out["seo_interpretation"].as_str().unwrap().contains("espresso"));
}

#[tokio::test]
async fn related_queries_filters_suspects_and_extracts_questions() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let out = svc
        .related_queries(
            &ctx,
            RelatedQueriesArgs {
                keyword: "espresso".into(),
                timeframe: "today 12-m".into(),
                geo: "US".into(),
                category: 0,
                gprop: String::new(),
                limit: 25,
            },
        )
        .await
        .expect("related");
    let rising = out["rising"].as_array().unwrap();
    let rising_names: Vec<&str> = rising.iter().map(|r| r["query"].as_str().unwrap()).collect();
    assert!(rising_names.contains(&"espresso martini recipe"));
    assert!(
        !rising_names.contains(&"casino bonus espresso"),
        "spam must not be in rising"
    );
    assert!(
        out["suspect"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["query"] == "casino bonus espresso")
    );
    let breakout = rising
        .iter()
        .find(|r| r["query"] == "espresso martini recipe")
        .unwrap();
    assert_eq!(breakout["is_breakout"], true);
    assert!(
        breakout.get("growth_pct").is_none(),
        "breakouts have no size/growth percentage"
    );
    let tonic = rising.iter().find(|r| r["query"] == "espresso tonic").unwrap();
    assert_eq!(tonic["is_breakout"], false);
    assert_eq!(tonic["growth_pct"], 150.0);
    assert!(
        tonic["angle"].is_null(),
        "no content angle for a plain product+ingredient phrase"
    );
    let best = rising
        .iter()
        .find(|r| r["query"] == "best espresso machine 2026")
        .unwrap();
    assert_eq!(best["angle"], "listicle");
    let questions: Vec<&str> = out["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["question"].as_str().unwrap())
        .collect();
    assert!(questions.contains(&"how to descale espresso machine"));
    assert!(
        out["breakouts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["query"] == "espresso martini recipe")
    );
    assert!(!out["title_ideas"].as_array().unwrap().is_empty());
    assert!(out["insight"].as_str().unwrap().contains("Breakout"));
}

#[tokio::test]
async fn discover_topics_ranks_scores_filters_and_labels_coverage() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let site = Some(vec![
        "how to descale espresso machine".to_string(),
        "espresso beans".to_string(),
    ]);
    let out = svc
        .discover_topics(
            &ctx,
            DiscoverTopicsArgs {
                seed_keywords: vec!["espresso".into()],
                geo: "US".into(),
                timeframe: "today 12-m".into(),
                category: 0,
                gprop: String::new(),
                max_per_seed: 15,
                site_queries: site.clone(),
                exclude_covered: false,
            },
        )
        .await
        .expect("discover");
    assert_eq!(
        out["errors"].as_array().unwrap().len(),
        0,
        "no errors expected: {}",
        out["errors"]
    );
    assert_eq!(out["seed_reports"][0]["status"], "ok");
    assert!(out["seed_reports"][0]["trend"]["lifecycle"]["stage"].is_string());
    let ranked = out["ranked"].as_array().unwrap();
    assert!(!ranked.is_empty());
    let total = out["total_candidates"].as_u64().unwrap() as usize;
    assert!(ranked.len() <= 100);
    assert_eq!(
        total,
        ranked.len(),
        "one seed and 11 candidates fit under the cap"
    );

    // Every ranked candidate carries a transparent breakdown that sums to its score.
    for c in ranked {
        let parts = c["score_breakdown"].as_array().unwrap();
        let sum: f64 = parts.iter().map(|p| p["points"].as_f64().unwrap()).sum();
        assert!(
            (sum - c["score"].as_f64().unwrap()).abs() < 0.2,
            "score mismatch for {}: sum={sum}, score={}",
            c["query"],
            c["score"]
        );
        assert!(c["title_angle"].is_string() && c["evidence_type"].is_string());
        assert!(["breakout", "rising", "evergreen"].contains(&c["type"].as_str().unwrap()));
    }
    let mut scores: Vec<f64> = ranked.iter().map(|c| c["score"].as_f64().unwrap()).collect();
    let sorted = scores.clone();
    scores.sort_by(|a, b| b.partial_cmp(a).unwrap());
    assert_eq!(scores, sorted, "ranked must be sorted by score desc");

    // Spam is filtered out with a reason; suspects never get ranked.
    let filtered = out["filtered_out"].as_array().unwrap();
    assert!(
        filtered
            .iter()
            .any(|f| f["query"] == "casino bonus espresso"
                && f["reason"].as_str().unwrap().contains("gambling"))
    );
    assert!(ranked.iter().all(|c| c["query"] != "casino bonus espresso"));

    // Coverage labels: the question-shaped candidate is fully covered; the breakout is a gap.
    let descale = ranked
        .iter()
        .find(|c| c["query"] == "how to descale espresso machine")
        .unwrap();
    assert_eq!(descale["coverage"], "covered");
    assert_eq!(descale["coverage_matched"][0], "how to descale espresso machine");
    let breakout = ranked
        .iter()
        .find(|c| c["query"] == "espresso martini recipe")
        .unwrap();
    assert_eq!(breakout["type"], "breakout");
    assert_eq!(breakout["coverage"], "gap");
    // "football scores tonight" shares no content word with the single-word seed: not off-topic by rule.
    let football = ranked
        .iter()
        .find(|c| c["query"] == "football scores tonight")
        .unwrap();
    assert_eq!(football["off_topic"], false);
    // Questions are lifted from related queries.
    assert!(
        out["questions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q["question"] == "how to descale espresso machine")
    );

    // exclude_covered drops the fully covered items and counts them.
    let excluded = svc
        .discover_topics(
            &ctx,
            DiscoverTopicsArgs {
                seed_keywords: vec!["espresso".into()],
                geo: "US".into(),
                timeframe: "today 12-m".into(),
                category: 0,
                gprop: String::new(),
                max_per_seed: 15,
                site_queries: site,
                exclude_covered: true,
            },
        )
        .await
        .expect("discover excluded");
    let ex_ranked = excluded["ranked"].as_array().unwrap();
    assert!(excluded["excluded_covered"].as_u64().unwrap() >= 1);
    assert!(ex_ranked.iter().all(|c| c["coverage"] != "covered"));
    assert!(ex_ranked.len() < ranked.len());
}

#[tokio::test]
async fn discover_topics_flags_off_topic_for_multiword_seed() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let out = svc
        .discover_topics(
            &ctx,
            DiscoverTopicsArgs {
                seed_keywords: vec!["espresso machine".into()],
                geo: "US".into(),
                timeframe: "today 12-m".into(),
                category: 0,
                gprop: String::new(),
                max_per_seed: 15,
                site_queries: None,
                exclude_covered: false,
            },
        )
        .await
        .expect("discover");
    let ranked = out["ranked"].as_array().unwrap();
    let football = ranked
        .iter()
        .find(|c| c["query"] == "football scores tonight")
        .expect("football candidate");
    assert_eq!(
        football["off_topic"], true,
        "no content token shared with a multi-word seed"
    );
    let parts = football["score_breakdown"].as_array().unwrap();
    assert!(
        parts
            .iter()
            .any(|p| p["component"] == "off_topic_penalty" && p["points"] == -15.0)
    );
    let beans = ranked
        .iter()
        .find(|c| c["query"] == "espresso beans")
        .expect("beans candidate");
    assert_eq!(beans["off_topic"], false);
}

#[tokio::test]
async fn mine_questions_uses_localised_prefixes_and_scores_realness() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let out = svc
        .mine_questions(
            &ctx,
            MineQuestionsArgs {
                seed: "espresso".into(),
                geo: "US".into(),
                limit: 10,
            },
        )
        .await
        .expect("questions");
    assert_eq!(out["prefix_language"], "en");
    assert_eq!(out["prefixes_used"], 15);
    assert_eq!(
        out["_meta"],
        Value::Null,
        "service layer returns raw data; envelope is added by server"
    );
    let qs = out["questions"].as_array().unwrap();
    assert!(!qs.is_empty() && qs.len() <= 10);
    let descale = qs
        .iter()
        .find(|q| q["question"] == "how to descale espresso machine")
        .expect("descale question");
    assert_eq!(descale["angle"], "how-to");
    assert!(descale["realness_score"].as_f64().unwrap() > 2.0);
    assert!(
        descale["prefixes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "how to")
    );
    let vs = qs
        .iter()
        .find(|q| q["question"] == "espresso vs pour over")
        .expect("vs question");
    assert_eq!(vs["angle"], "comparison");
    assert!(out["errors"].as_array().unwrap().is_empty());
    assert!(ctx.requests() >= 16);

    // A market with a localised prefix table reports that language.
    let out_pt = svc
        .mine_questions(
            &ctx,
            MineQuestionsArgs {
                seed: "cafe".into(),
                geo: "BR".into(),
                limit: 10,
            },
        )
        .await
        .expect("pt questions");
    assert_eq!(out_pt["prefix_language"], "pt");
    assert_eq!(out_pt["localized_prefixes"], true);
    assert!(out_pt["language_note"].is_null());
    // An unsupported language falls back to English with a note.
    let out_ja = svc
        .mine_questions(
            &ctx,
            MineQuestionsArgs {
                seed: "coffee".into(),
                geo: "JP".into(),
                limit: 10,
            },
        )
        .await
        .expect("ja questions");
    assert_eq!(out_ja["prefix_language"], "en");
    assert!(
        out_ja["language_note"]
            .as_str()
            .unwrap()
            .contains("No localised question prefixes")
    );
}

#[tokio::test]
async fn seasonality_and_forecast_work_on_five_year_mock() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let season = svc
        .seasonality(
            &ctx,
            SeasonalityArgs {
                keyword: "espresso".into(),
                geo: "US".into(),
            },
        )
        .await
        .expect("seasonality");
    assert_eq!(season["seasonal"], true);
    assert_eq!(season["peak_month"], "December");
    assert!(
        season["peak_months"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "December")
    );
    assert!(season["seasonal_strength"].as_f64().unwrap() > 0.5);
    assert!(
        season["trough_months"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "January")
    );
    assert_eq!(season["next_peak"]["publish_by"].as_str().unwrap().len(), 10);
    assert!(season["monthly_index"].as_array().unwrap().len() == 12);
    assert!(season["insight"].as_str().unwrap().contains("December"));

    let fc = svc
        .forecast_interest(
            &ctx,
            ForecastInterestArgs {
                keyword: "espresso".into(),
                geo: "US".into(),
                timeframe: "today 5-y".into(),
                horizon_days: 28,
            },
        )
        .await
        .expect("forecast");
    let f = &fc["forecast"];
    assert!(f.is_object(), "forecast should be present: {}", fc);
    assert_eq!(f["step_days"], 7);
    assert_eq!(f["points"].as_array().unwrap().len(), 4);
    for p in f["points"].as_array().unwrap() {
        let v = p["value"].as_f64().unwrap();
        assert!((0.0..=100.0).contains(&v));
        assert!(p["lower"].as_f64().unwrap() <= v && v <= p["upper"].as_f64().unwrap());
    }
    assert!(f["method"].as_str().unwrap().contains("seasonal"));
    assert!(fc["recent_history"].as_array().unwrap().len() <= 30);
    assert!(fc["history_summary"]["lifecycle"]["stage"].is_string());

    // A short horizon error and a too-short series reason.
    let bad = svc
        .forecast_interest(
            &ctx,
            ForecastInterestArgs {
                keyword: "espresso".into(),
                geo: "US".into(),
                timeframe: "today 3-m".into(),
                horizon_days: 1,
            },
        )
        .await;
    // horizon is clamped (with a warning) rather than rejected; only the short intraday windows are rejected.
    assert!(bad.is_ok());
    let intraday = svc
        .forecast_interest(
            &ctx,
            ForecastInterestArgs {
                keyword: "espresso".into(),
                geo: "US".into(),
                timeframe: "now 1-d".into(),
                horizon_days: 28,
            },
        )
        .await;
    assert!(intraday.is_err());
}

#[tokio::test]
async fn regions_entities_categories_trending_and_news_parse() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");

    let regions = svc
        .interest_by_region(
            &ctx,
            InterestByRegionArgs {
                keywords: vec!["espresso".into()],
                timeframe: "today 12-m".into(),
                geo: "US".into(),
                resolution: "REGION".into(),
                category: 0,
                gprop: String::new(),
                limit: 3,
            },
        )
        .await
        .expect("regions");
    assert_eq!(regions["regions_returned"], 4);
    assert_eq!(regions["rows"].as_array().unwrap().len(), 3);
    assert_eq!(regions["rows"][0]["name"], "California");
    assert_eq!(regions["rows"][0]["share_pct"], 35.7);
    assert_eq!(regions["rows"][0]["code"], "US-CA");
    let bad = svc
        .interest_by_region(
            &ctx,
            InterestByRegionArgs {
                keywords: vec!["espresso".into()],
                timeframe: "today 12-m".into(),
                geo: "US".into(),
                resolution: "COUNTRY".into(),
                category: 0,
                gprop: String::new(),
                limit: 3,
            },
        )
        .await;
    assert!(bad.is_err(), "COUNTRY with a non-empty geo must be rejected");

    let entities = svc
        .suggest_keywords(
            &ctx,
            SuggestKeywordsArgs {
                keyword: "espresso".into(),
                geo: "US".into(),
            },
        )
        .await
        .expect("entities");
    assert_eq!(entities["count"], 2);
    assert_eq!(entities["entities"][0]["mid"], "/m/0ctfk");
    assert_eq!(entities["entities"][0]["type"], "Coffee");

    let cats = svc
        .list_categories(
            &ctx,
            ListCategoriesArgs {
                search: "coffee".into(),
                limit: 10,
                geo: String::new(),
            },
        )
        .await
        .expect("cats");
    assert_eq!(cats["total"], 1);
    assert_eq!(cats["categories"][0]["id"], 916);
    assert!(
        cats["categories"][0]["path"]
            .as_str()
            .unwrap()
            .contains("Food & Drink")
    );
    let cats_all = svc
        .list_categories(
            &ctx,
            ListCategoriesArgs {
                search: String::new(),
                limit: 2,
                geo: String::new(),
            },
        )
        .await
        .expect("cats all");
    assert_eq!(cats_all["returned"], 2);
    assert!(cats_all["total"].as_u64().unwrap() >= 4);

    let trending = svc
        .trending_now(
            &ctx,
            TrendingNowArgs {
                geo: "US".into(),
                max_articles: 1,
                topic_filter: "espresso".into(),
                limit: 10,
            },
        )
        .await
        .expect("trending");
    assert_eq!(trending["feed_items"], 2);
    assert_eq!(trending["matched"], 1);
    assert_eq!(trending["trends"][0]["title"], "espresso martini");
    assert_eq!(trending["trends"][0]["approx_traffic"], 200000);
    assert_eq!(trending["trends"][0]["articles"].as_array().unwrap().len(), 1);
    let none = svc
        .trending_now(
            &ctx,
            TrendingNowArgs {
                geo: "US".into(),
                max_articles: 1,
                topic_filter: "zzz".into(),
                limit: 10,
            },
        )
        .await
        .expect("trending none");
    assert_eq!(none["matched"], 0);
    assert!(none["reason"].as_str().unwrap().contains("topic_filter"));

    let news = svc
        .news_coverage(
            &ctx,
            NewsCoverageArgs {
                topic: "espresso".into(),
                geo: "US".into(),
                limit: 3,
            },
        )
        .await
        .expect("news");
    assert_eq!(news["articles_total"], 4);
    assert_eq!(news["articles_returned"], 3);
    assert_eq!(news["recency"]["last_24h"], 2);
    assert_eq!(news["recency"]["last_7d"], 1);
    assert_eq!(news["recency"]["older"], 1);
    assert_eq!(news["coverage_label"], "active");
    assert_eq!(news["top_publishers"][0]["articles"], 1);
    assert!(news["articles"][0]["title"].as_str().unwrap().contains("story"));
    assert!(
        !news["articles"][0]["title"]
            .as_str()
            .unwrap()
            .contains(" - Daily Grind"),
        "publisher suffix should be stripped"
    );
}

#[tokio::test]
async fn validate_topic_covers_write_schedule_update_skip_watch_and_null() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");

    // Non-seasonal accelerating series with corroborating news, exact Wikipedia, HN and social.
    let write = svc
        .validate_topic(
            &ctx,
            ValidateTopicArgs {
                topic: "trending espresso".into(),
                geo: "US".into(),
                site_queries: None,
                include_social: true,
            },
        )
        .await
        .expect("validate write");
    assert_eq!(write["verdict"], "write_now", "unexpected verdict: {write}");
    assert_eq!(write["confidence"], "high");
    assert_eq!(write["coverage"], "unknown", "no site_queries supplied");
    assert!(write["headline"].as_str().unwrap().starts_with("Write now"));
    assert_eq!(write["evidence"]["web_12m"]["lifecycle"]["stage"], "accelerating");
    assert_eq!(
        write["evidence"]["seasonality"]["seasonal"],
        Value::Null,
        "one-year mock has no seasonal signal"
    );
    assert_eq!(write["evidence"]["wikipedia"]["exact_title_match"], true);
    assert_eq!(write["evidence"]["wikipedia"]["has_article"], true);
    assert!(write["evidence"]["hacker_news"]["total_points"].as_u64().unwrap() >= 280);
    assert!(write["evidence"]["social"]["total_engagement"].as_u64().unwrap() > 1000);
    assert!(write["evidence"]["google_news"]["articles"].as_u64().unwrap() >= 3);
    assert!(
        write["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("Supporting signals"))
    );
    assert!(
        write["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("12-month lifecycle"))
    );
    assert!(write["next_step"].as_str().unwrap().contains("Publish now"));
    let breakdown = write["score_breakdown"].as_array().unwrap();
    let sum: f64 = breakdown.iter().map(|p| p["points"].as_f64().unwrap()).sum();
    assert!(
        (sum - write["opportunity_score"].as_f64().unwrap()).abs() < 0.2,
        "score breakdown must sum to opportunity_score"
    );

    // Full site coverage turns the verdict into update_existing.
    let covered = svc
        .validate_topic(
            &ctx,
            ValidateTopicArgs {
                topic: "trending espresso".into(),
                geo: "US".into(),
                site_queries: Some(vec!["trending espresso".into()]),
                include_social: false,
            },
        )
        .await
        .expect("validate covered");
    assert_eq!(covered["verdict"], "update_existing");
    assert_eq!(covered["coverage"], "covered");
    assert!(
        covered["headline"]
            .as_str()
            .unwrap()
            .starts_with("Update existing")
    );
    assert!(
        covered["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("already covers"))
    );
    assert!(covered["next_step"].as_str().unwrap().contains("Refresh"));

    // Strong seasonality outside its peak -> schedule with a publish-by date.
    let schedule = svc
        .validate_topic(
            &ctx,
            ValidateTopicArgs {
                topic: "schedule espresso".into(),
                geo: "US".into(),
                site_queries: None,
                include_social: false,
            },
        )
        .await
        .expect("validate schedule");
    assert_eq!(schedule["verdict"], "schedule", "unexpected: {schedule}");
    assert!(schedule["evidence"]["seasonality"]["seasonal"].as_bool().unwrap());
    let expected_month = ((Utc::now().month0() as usize + 3) % 12) + 1;
    let peak_start = schedule["timing"]["expected_peak_start"].as_str().unwrap();
    assert!(
        peak_start.ends_with(&format!("-{expected_month:02}-01")),
        "expected peak month {expected_month}, got {peak_start}"
    );
    assert_eq!(schedule["timing"]["in_peak_now"], false);
    assert_eq!(schedule["timing"]["publish_by"].as_str().unwrap().len(), 10);
    assert!(schedule["headline"].as_str().unwrap().starts_with("Schedule"));
    assert!(
        schedule["evidence"]["web_12m"]["lifecycle"]["stage"]
            .as_str()
            .is_some()
    );

    // Declining demand without strong supporting signals -> skip.
    let skip = svc
        .validate_topic(
            &ctx,
            ValidateTopicArgs {
                topic: "declining espresso".into(),
                geo: "US".into(),
                site_queries: None,
                include_social: true,
            },
        )
        .await
        .expect("validate skip");
    assert_eq!(skip["verdict"], "skip", "unexpected: {skip}");
    assert!(skip["headline"].as_str().unwrap().starts_with("Skip"));
    assert_eq!(skip["evidence"]["web_12m"]["direction_now"], "falling");
    assert_eq!(skip["evidence"]["seasonality"]["seasonal"], Value::Null);
    assert_eq!(skip["evidence"]["hacker_news"]["stories"], 0);
    assert_eq!(
        skip["evidence"]["google_news"]["articles"], 1,
        "only a stale article for the declining fixture"
    );
    assert_eq!(skip["evidence"]["social"]["total_engagement"], 0);

    // Thin/noisy series -> watch with low confidence, never skip.
    let thin = svc
        .validate_topic(
            &ctx,
            ValidateTopicArgs {
                topic: "thin espresso".into(),
                geo: "US".into(),
                site_queries: None,
                include_social: true,
            },
        )
        .await
        .expect("validate thin");
    assert_eq!(thin["verdict"], "watch", "unexpected: {thin}");
    assert_eq!(thin["confidence"], "low");
    assert_eq!(thin["evidence"]["web_12m"]["thin_data"], true);
    assert!(
        thin["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("thin/noisy"))
    );

    // Missing trend read (429) -> verdict null + reason; other evidence is still attached.
    let null = svc
        .validate_topic(
            &ctx,
            ValidateTopicArgs {
                topic: "ratelimit espresso".into(),
                geo: "US".into(),
                site_queries: None,
                include_social: true,
            },
        )
        .await
        .expect("validate null");
    assert!(
        null["verdict"].is_null(),
        "rate-limited validation must not issue a verdict: {null}"
    );
    assert!(null["verdict_reason"].as_str().unwrap().contains("rate-limited"));
    assert_eq!(null["confidence"], "low");
    assert!(null["evidence"]["google_news"].is_object());
    assert!(
        null["errors"]["google_trends"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["rate_limited"] == true)
    );
    assert!(null["headline"].as_str().unwrap().starts_with("No verdict"));
    // The 5-year seasonality request must have been skipped after the 429.
    assert_eq!(null["evidence"]["seasonality"], Value::Null);
}

#[tokio::test]
async fn aeo_opportunities_clusters_scores_and_gates_covered_angles() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let site = Some(vec![
        "what is espresso crema".to_string(),
        "what is espresso roast".to_string(),
        "how to descale espresso machine".to_string(),
    ]);
    let args = AeoOpportunitiesArgs {
        seeds: vec!["espresso".into()],
        geo: "US".into(),
        timeframe: "today 12-m".into(),
        limit: 10,
        site_queries: site.clone(),
        exclude_covered: false,
        prefix_budget: 6,
    };
    let out = svc.aeo_opportunities(&ctx, args.clone()).await.expect("aeo");
    assert!(
        out["errors"].as_array().unwrap().is_empty(),
        "errors: {}",
        out["errors"]
    );
    assert_eq!(out["seed_reports"][0]["status"], "ok");
    assert_eq!(out["seed_reports"][0]["autocomplete"]["succeeded"], 6);
    // 4 Trends HTTP calls (session, explore, multiline, related) + 6 Autocomplete + 1 News + 1 Wikipedia.
    assert_eq!(ctx.requests(), 12, "unexpected request budget: {:?}", ctx.meta());

    let clusters = out["clusters"].as_array().unwrap();
    assert!(!clusters.is_empty());
    for c in clusters {
        let parts = c["score_breakdown"].as_array().unwrap();
        let sum: f64 = parts.iter().map(|p| p["points"].as_f64().unwrap()).sum();
        assert!(
            (sum - c["score"].as_f64().unwrap()).abs() < 0.2,
            "score mismatch for {:?}",
            c["angle"]
        );
        assert!(c["questions"].as_array().unwrap().len() <= 8);
        assert!(c["trend"]["lifecycle"]["stage"].is_string());
        assert!(c["news"]["coverage_label"].is_string());
        assert_eq!(c["wikipedia"]["exact"], true);
    }
    let mut scores: Vec<f64> = clusters.iter().map(|c| c["score"].as_f64().unwrap()).collect();
    let sorted = scores.clone();
    scores.sort_by(|a, b| b.partial_cmp(a).unwrap());
    assert_eq!(scores, sorted);

    let howto = clusters
        .iter()
        .find(|c| c["angle"] == "how-to")
        .expect("how-to cluster");
    assert_eq!(
        howto["coverage"], "partial",
        "one covered question among gap questions is partial"
    );
    assert!(
        howto["questions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|q| q == "how to descale espresso machine")
    );
    let definition = clusters
        .iter()
        .find(|c| c["angle"] == "definition")
        .expect("definition cluster");
    assert_eq!(
        definition["coverage"], "covered",
        "definition cluster={definition}"
    );
    assert_eq!(
        definition["score_breakdown"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["component"] == "gap")
            .unwrap()["points"],
        0.0
    );
    let partial_count = out["coverage_counts"]["partial"].as_u64().unwrap_or(0);
    let covered_count = out["coverage_counts"]["covered"].as_u64().unwrap_or(0);
    assert!(partial_count >= 1 && covered_count >= 1);
    assert_eq!(out["excluded_covered"], 0);

    // exclude_covered drops the fully covered definition cluster but keeps the partial how-to one.
    let mut excluded_args = args;
    excluded_args.exclude_covered = true;
    let excluded = svc
        .aeo_opportunities(&ctx, excluded_args)
        .await
        .expect("aeo excluded");
    assert_eq!(excluded["excluded_covered"], 1);
    let ex_clusters = excluded["clusters"].as_array().unwrap();
    assert!(ex_clusters.iter().all(|c| c["coverage"] != "covered"));
    assert!(
        ex_clusters
            .iter()
            .any(|c| c["angle"] == "how-to" && c["coverage"] == "partial")
    );

    // A seed with no localised overlays: prefix budget is respected and capped by validation.
    let budget = svc
        .aeo_opportunities(
            &ctx,
            AeoOpportunitiesArgs {
                seeds: vec!["espresso".into()],
                geo: "US".into(),
                timeframe: "today 12-m".into(),
                limit: 5,
                site_queries: None,
                exclude_covered: false,
                prefix_budget: 2,
            },
        )
        .await
        .expect("aeo small budget");
    assert!(
        budget["seed_reports"][0]["autocomplete"]["prefixes_requested"]
            .as_u64()
            .unwrap()
            == 2
    );
    assert_eq!(
        budget["coverage_counts"]["unknown"].as_u64().unwrap() as usize,
        budget["total_clusters"].as_u64().unwrap() as usize
    );
}

#[tokio::test]
async fn cross_source_and_focused_source_tools_parse_mocked_sources() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");

    let pulse = svc
        .cross_source_pulse(
            &ctx,
            CrossSourcePulseArgs {
                topic: "espresso".into(),
                geo: "US".into(),
                window: "month".into(),
                limit: 5,
                sources: None,
                stack_site: "coffee".into(),
            },
        )
        .await
        .expect("pulse");
    assert_eq!(pulse["sources_requested"].as_array().unwrap().len(), 9);
    assert_eq!(pulse["sources_ok"].as_array().unwrap().len(), 9);
    assert!(pulse["sources_failed"].as_array().unwrap().is_empty());
    assert!(
        pulse["errors"].as_array().unwrap().is_empty(),
        "errors: {}",
        pulse["errors"]
    );
    assert_eq!(pulse["breadth"], "broad");
    assert_eq!(pulse["sources_with_data"], 9);
    assert_eq!(pulse["table"].as_array().unwrap().len(), 9);
    assert_eq!(pulse["sources"]["bluesky"]["attention"], "high");
    assert_eq!(pulse["sources"]["bluesky"]["volume"], 2);
    assert!(pulse["sources"]["bluesky"]["engagement"].as_u64().unwrap() >= 1500);
    assert_eq!(pulse["sources"]["wikipedia"]["exact"], true);
    assert!(pulse["sources"]["wikipedia"]["volume"].as_u64().unwrap() > 1000);
    assert_eq!(pulse["sources"]["hacker_news"]["attention"], "moderate");
    assert_eq!(pulse["sources"]["hacker_news"]["volume"], 2);
    assert_eq!(pulse["sources"]["google_news"]["attention"], "moderate");
    assert_eq!(pulse["sources"]["lemmy"]["status"], "ok");
    assert_eq!(pulse["sources"]["mastodon"]["status"], "ok");
    assert_eq!(
        pulse["sources"]["github"]["items"][0]["name"],
        "Zer0-bit/gaggiuino"
    );
    assert_eq!(pulse["sources"]["stack_exchange"]["items"][0]["answers"], 7);
    assert_eq!(pulse["sources"]["arxiv"]["volume"], 2);
    assert_eq!(
        pulse["sources"]["arxiv"]["items"][0]["title"],
        "Extraction Dynamics of Espresso Coffee"
    );
    assert!(
        pulse["insight"]
            .as_str()
            .unwrap()
            .contains("9 of 9 selected source(s) returned relevant data")
    );
    assert!(pulse["insight"].as_str().unwrap().contains("bluesky"));

    // Subset selection really limits calls and keeps the order deterministic.
    let subset = svc
        .cross_source_pulse(
            &ctx,
            CrossSourcePulseArgs {
                topic: "espresso".into(),
                geo: "US".into(),
                window: "month".into(),
                limit: 3,
                sources: Some(vec!["hacker_news".into(), "wikipedia".into()]),
                stack_site: "coffee".into(),
            },
        )
        .await
        .expect("pulse subset");
    assert_eq!(subset["sources_requested"], json!(["hacker_news", "wikipedia"]));
    assert_eq!(subset["sources_with_data"], 2);
    assert_eq!(subset["breadth"], "emerging");
    let bad = svc
        .cross_source_pulse(
            &ctx,
            CrossSourcePulseArgs {
                topic: "espresso".into(),
                geo: "US".into(),
                window: "month".into(),
                limit: 3,
                sources: Some(vec!["tiktok".into()]),
                stack_site: "coffee".into(),
            },
        )
        .await;
    assert!(bad.is_err(), "unknown source must be rejected");

    let dev = svc
        .developer_pulse(
            &ctx,
            DeveloperPulseArgs {
                topic: "espresso".into(),
                stack_site: "coffee".into(),
                limit: 5,
                include_github_issues: true,
            },
        )
        .await
        .expect("developer");
    assert!(dev["errors"].as_array().unwrap().is_empty());
    assert_eq!(dev["github"]["repos"]["total_count"], 321);
    assert_eq!(dev["github"]["repos"]["items"][0]["stars"], 2724);
    assert_eq!(dev["github"]["repos"]["items"][0]["language"], "C++");
    assert_eq!(dev["github"]["repos"]["top_languages"][0]["language"], "C++");
    assert_eq!(dev["github"]["issues"]["items"][0]["reactions"], 45);
    assert_eq!(
        dev["github"]["issues"]["items"][0]["repository"],
        "android/android-test"
    );
    assert_eq!(dev["stack_exchange"]["answered"], 2);
    assert_eq!(dev["stack_exchange"]["accepted_known"], 1);
    assert_eq!(dev["stack_exchange"]["top_tags"][0]["tag"], "espresso");
    assert_eq!(dev["attention"], "moderate");

    let no_issues = svc
        .developer_pulse(
            &ctx,
            DeveloperPulseArgs {
                topic: "espresso".into(),
                stack_site: "coffee".into(),
                limit: 5,
                include_github_issues: false,
            },
        )
        .await
        .expect("developer no issues");
    assert_eq!(no_issues["github"]["issues"]["enabled"], false);
    assert_eq!(no_issues["github"]["issues"]["returned"], 0);

    let research = svc
        .research_pulse(
            &ctx,
            ResearchPulseArgs {
                topic: "espresso".into(),
                limit: 5,
                wiki_lang: "en".into(),
                wiki_days: 30,
            },
        )
        .await
        .expect("research");
    assert!(research["errors"].as_array().unwrap().is_empty());
    assert_eq!(research["arxiv"]["returned"], 2);
    assert_eq!(
        research["arxiv"]["papers"][0]["authors"],
        json!(["Ada Lovelace", "Alan Turing"])
    );
    assert!(
        research["arxiv"]["papers"][0]["pdf_url"]
            .as_str()
            .unwrap()
            .contains("/pdf/")
    );
    assert_eq!(research["arxiv"]["categories"]["physics.flu-dyn"], 1);
    assert_eq!(research["wikipedia"]["exact_title_match"], true);
    assert_eq!(research["attention"], "high");

    let hn = svc
        .hacker_news(
            &ctx,
            HackerNewsArgs {
                query: "espresso".into(),
                days: 365,
                limit: 5,
            },
        )
        .await
        .expect("hn");
    assert_eq!(hn["stories"].as_array().unwrap().len(), 2);
    assert_eq!(hn["discussion_level"], "moderate");
    assert_eq!(hn["total_points"], 280);
    assert_eq!(hn["total_comments"], 182);
    assert_eq!(
        hn["stories"][0]["discussion_url"],
        "https://news.ycombinator.com/item?id=1001"
    );
    let hn_all = svc
        .hacker_news(
            &ctx,
            HackerNewsArgs {
                query: "espresso".into(),
                days: 0,
                limit: 5,
            },
        )
        .await
        .expect("hn all time");
    assert!(hn_all["days"].is_null());

    let wiki = svc
        .wiki_attention(
            &ctx,
            WikiAttentionArgs {
                topic: "espresso".into(),
                lang: "en".into(),
                days: 30,
            },
        )
        .await
        .expect("wiki");
    assert_eq!(wiki["has_article"], true);
    assert_eq!(wiki["exact_title_match"], true);
    assert_eq!(wiki["title"], "Espresso");
    assert_eq!(wiki["pageviews"]["days"], 30);
    assert!(wiki["pageviews"]["total"].as_u64().unwrap() > 20_000);
    assert_eq!(
        wiki["pageviews"]["trend"]["direction"], "rising",
        "series={}",
        wiki["pageviews"]["series"]
    );
    assert!(
        wiki["pageviews"]["trend"]["insight"]
            .as_str()
            .unwrap()
            .contains("Average")
    );
    assert!(
        !wiki["pageviews"]["trend"]["insight"]
            .as_str()
            .unwrap()
            .contains("/100"),
        "pageview insight must not reuse Trends 0-100 wording"
    );
    assert!(wiki["insight"].as_str().unwrap().contains("Exact-title article"));

    let social = svc
        .social_pulse(
            &ctx,
            SocialPulseArgs {
                topic: "espresso".into(),
                window: "month".into(),
                limit: 5,
                sources: None,
            },
        )
        .await
        .expect("social");
    assert_eq!(social["total_posts"], 4);
    assert_eq!(social["status_counts"]["ok"], 3);
    assert_eq!(social["sources"]["bluesky"]["status"], "ok");
    assert_eq!(social["sources"]["bluesky"]["tone"], "positive");
    assert_eq!(social["sources"]["lemmy"]["top_posts"][0]["community"], "coffee");
    assert_eq!(social["sources"]["mastodon"]["posts"], 1);
    assert!(social["combined_top_posts"].as_array().unwrap().len() <= 5);
    assert!(
        social["insight"]
            .as_str()
            .unwrap()
            .contains("4 posts from 3 source(s)")
    );
    let empty = svc
        .social_pulse(
            &ctx,
            SocialPulseArgs {
                topic: "declining espresso".into(),
                window: "month".into(),
                limit: 5,
                sources: None,
            },
        )
        .await
        .expect("social empty");
    assert_eq!(empty["total_posts"], 0);
    assert_eq!(empty["status_counts"]["ok"], 3);

    let bad_social = svc
        .social_pulse(
            &ctx,
            SocialPulseArgs {
                topic: "espresso".into(),
                window: "month".into(),
                limit: 5,
                sources: Some(vec!["tiktok".into()]),
            },
        )
        .await;
    assert!(bad_social.is_err());
}

#[tokio::test]
async fn research_brief_standard_and_deep_are_complete_and_offline() {
    let svc = service_with_mock().await;
    let ctx = CallCtx::new("test");
    let standard = svc
        .research_brief(
            &ctx,
            ResearchBriefArgs {
                topic: "trending espresso".into(),
                audience: "home baristas".into(),
                geo: "US".into(),
                site_queries: None,
                format: "markdown".into(),
                depth: "standard".into(),
            },
        )
        .await
        .expect("brief standard");
    assert!(
        standard["errors"].as_array().unwrap().is_empty(),
        "errors: {}",
        standard["errors"]
    );
    assert_eq!(standard["depth"], "standard");
    assert_eq!(standard["audience"], "home baristas");
    let summary = standard["executive_summary"].as_str().unwrap();
    assert!(summary.contains("accelerating"), "summary: {summary}");
    assert!(summary.contains("publish_now"), "summary: {summary}");
    assert_eq!(standard["recommendation"]["move"], "publish_now");
    assert_eq!(standard["recommendation"]["confidence"], "medium_high");
    assert_eq!(standard["trend"]["lifecycle"]["stage"], "accelerating");
    assert!(
        standard["seasonality"].is_null(),
        "standard depth should skip seasonality/channels"
    );
    assert!(standard["channels"].is_null());
    let angles = standard["angles"].as_array().unwrap();
    assert!(!angles.is_empty() && angles.len() <= 8);
    assert!(angles[0]["query"].is_string() && angles[0]["score"].is_number());
    let questions = standard["questions"].as_array().unwrap();
    assert!(!questions.is_empty() && questions.len() <= 12);
    assert!(
        questions
            .iter()
            .any(|q| q["question"] == "how to descale espresso machine")
    );
    assert!(questions.iter().any(|q| q["source"] == "autocomplete"));
    assert_eq!(standard["cross_source"]["breadth"], "broad");
    assert_eq!(standard["cross_source"]["sources"].as_object().unwrap().len(), 7);
    assert_eq!(standard["news"]["articles"].as_array().unwrap().len(), 4);
    assert_eq!(standard["playbook"]["audience"], "home baristas");
    assert!(
        !standard["playbook"]["working_titles"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(standard["playbook"]["outline"].as_array().unwrap().len() >= 5);
    assert!(!standard["playbook"]["faq"].as_array().unwrap().is_empty());
    assert!(
        !standard["playbook"]["working_titles"][0]
            .as_str()
            .unwrap()
            .contains("  "),
        "working titles should be clean"
    );
    let md = standard["report_markdown"].as_str().expect("markdown report");
    assert!(
        md.starts_with("# Research brief: trending espresso"),
        "markdown head: {}",
        &md[..md.len().min(80)]
    );
    for heading in [
        "## Executive summary",
        "## Trend (Google Trends, relative 0-100)",
        "## Ranked angles",
        "## Audience questions",
        "## Cross-source pulse",
        "## News",
        "## Suggested outline",
        "## Working titles",
        "## Evidence checklist",
        "## Next step",
    ] {
        assert!(md.contains(heading), "missing markdown heading: {heading}");
    }
    assert!(md.contains("accelerating"));
    assert_eq!(standard["format"], "markdown");

    // Standard brief request budget: 4 Trends (session/explore/multiline/related) + 4 Autocomplete + 1 News + 7 pulse sources.
    let reqs = ctx.requests();
    assert_eq!(reqs, 16, "unexpected standard brief request budget: {reqs}");

    // Deep mode on a fresh call: adds seasonality, channel momentum and GitHub/Stack Exchange cards.
    let ctx_deep = CallCtx::new("test_deep");
    let deep = svc
        .research_brief(
            &ctx_deep,
            ResearchBriefArgs {
                topic: "trending espresso".into(),
                audience: "home baristas".into(),
                geo: "US".into(),
                site_queries: None,
                format: "json".into(),
                depth: "deep".into(),
            },
        )
        .await
        .expect("brief deep");
    assert!(
        deep["errors"].as_array().unwrap().is_empty(),
        "deep errors: {}",
        deep["errors"]
    );
    assert_eq!(deep["depth"], "deep");
    assert!(
        deep.get("report_markdown").is_none(),
        "json format must not include report_markdown"
    );
    assert!(deep["seasonality"].is_object());
    assert!(deep["channels"].is_object());
    assert_eq!(deep["channels"]["fastest_channel"], "web");
    assert_eq!(deep["channels"]["momentum"], "growing");
    assert!(
        deep["channels"]["format_hint"]
            .as_str()
            .unwrap()
            .contains("long-form")
    );
    assert_eq!(deep["cross_source"]["sources"].as_object().unwrap().len(), 9);
    assert_eq!(deep["cross_source"]["sources"]["github"]["status"], "ok");
    assert_eq!(deep["cross_source"]["sources"]["stack_exchange"]["status"], "ok");
    assert_eq!(deep["recommendation"]["move"], "publish_now");
    // Standard-depth calls are cached, so deep only pays for the extra Autocomplete prefixes,
    // 5-year seasonality and the four non-web channel bundles.
    let budget = ctx_deep.requests();
    assert!(
        budget >= 12,
        "deep brief should show its extra work, got {budget} requests"
    );
    let touched = ctx_deep.meta()["sources_touched"].as_object().unwrap().clone();
    assert!(touched.contains_key("github"));
    assert!(touched.contains_key("google_trends"));
    assert!(touched.contains_key("google_autocomplete"));

    // Invalid enum-ish arguments are rejected.
    let bad_format = svc
        .research_brief(
            &ctx_deep,
            ResearchBriefArgs {
                topic: "espresso".into(),
                audience: "all".into(),
                geo: "US".into(),
                site_queries: None,
                format: "pdf".into(),
                depth: "standard".into(),
            },
        )
        .await;
    assert!(bad_format.is_err());
    let bad_depth = svc
        .research_brief(
            &ctx_deep,
            ResearchBriefArgs {
                topic: "espresso".into(),
                audience: "all".into(),
                geo: "US".into(),
                site_queries: None,
                format: "json".into(),
                depth: "max".into(),
            },
        )
        .await;
    assert!(bad_depth.is_err());
}
