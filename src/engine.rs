//! Shared runtime: HTTP client pool, per-endpoint rate-limit lanes with 429
//! cooldowns, retries, a persistent TTL cache with request coalescing and
//! stale-if-error fallback, source health, and per-tool-call counters.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::Rng;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::config::Settings;
use crate::db::{CacheRow, Db};
use crate::error::{AppError, Result};
use crate::util::{iso_from_unix, now_unix};

const LOGIN_TTL_SECS: i64 = 3_600;
const CACHE_SHARDS: usize = 256;
const MAX_CACHE_VALUE_BYTES: usize = 8 * 1024 * 1024;

pub const KNOWN_SOURCES: &[&str] = &[
    "google_trends",
    "google_autocomplete",
    "google_news",
    "wikipedia",
    "hacker_news",
    "bluesky",
    "lemmy",
    "mastodon",
    "github",
    "stack_exchange",
    "arxiv",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    Fresh,
    Cached,
    Stale,
}

#[derive(Debug, Clone)]
pub struct Fetched<T> {
    pub value: T,
    pub freshness: Freshness,
    pub age_s: i64,
}

impl<T> Fetched<T> {
    pub fn is_fresh(&self) -> bool {
        self.freshness == Freshness::Fresh
    }
}

/// Per-tool-call instrumentation. Shared by concurrent sub-fetches.
#[derive(Clone)]
pub struct CallCtx {
    inner: Arc<CallInner>,
}

struct CallInner {
    tool: String,
    started: Instant,
    requests: AtomicU64,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    stale_hits: AtomicU64,
    stale_age_max: AtomicI64,
    sources: Mutex<BTreeMap<String, u64>>,
    rate_limited: Mutex<Vec<Value>>,
    warnings: Mutex<Vec<String>>,
}

impl CallCtx {
    pub fn new(tool: &str) -> Self {
        Self {
            inner: Arc::new(CallInner {
                tool: tool.to_string(),
                started: Instant::now(),
                requests: AtomicU64::new(0),
                cache_hits: AtomicU64::new(0),
                cache_misses: AtomicU64::new(0),
                stale_hits: AtomicU64::new(0),
                stale_age_max: AtomicI64::new(0),
                sources: Mutex::new(BTreeMap::new()),
                rate_limited: Mutex::new(Vec::new()),
                warnings: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn tool(&self) -> &str {
        &self.inner.tool
    }

    pub fn request(&self, source: &str) {
        self.inner.requests.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut map) = self.inner.sources.lock() {
            *map.entry(source.to_string()).or_insert(0) += 1;
        }
    }

    pub fn cache_hit(&self) {
        self.inner.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn cache_miss(&self) {
        self.inner.cache_misses.fetch_add(1, Ordering::Relaxed);
    }

    pub fn stale(&self, age_s: i64) {
        self.inner.stale_hits.fetch_add(1, Ordering::Relaxed);
        self.inner.stale_age_max.fetch_max(age_s, Ordering::Relaxed);
    }

    pub fn rate_limited(&self, source: &str, retry_after_s: Option<u64>, detail: &str) {
        if let Ok(mut list) = self.inner.rate_limited.lock() {
            list.push(json!({"source": source, "retry_after_s": retry_after_s, "detail": detail}));
        }
    }

    pub fn warn(&self, message: impl Into<String>) {
        if let Ok(mut list) = self.inner.warnings.lock() {
            let message = message.into();
            if !list.contains(&message) {
                list.push(message);
            }
        }
    }

    pub fn requests(&self) -> u64 {
        self.inner.requests.load(Ordering::Relaxed)
    }

    pub fn cache_misses(&self) -> u64 {
        self.inner.cache_misses.load(Ordering::Relaxed)
    }

    pub fn stale_hits(&self) -> u64 {
        self.inner.stale_hits.load(Ordering::Relaxed)
    }

    pub fn cache_hits(&self) -> u64 {
        self.inner.cache_hits.load(Ordering::Relaxed)
    }

    pub fn remaining_budget_ok(&self, max_requests: u64) -> bool {
        self.requests() < max_requests
    }

    /// Attach `_meta` to a tool result object. Also returns a flattened copy of key counters.
    pub fn meta(&self) -> Value {
        let requests = self.inner.requests.load(Ordering::Relaxed);
        let hits = self.inner.cache_hits.load(Ordering::Relaxed);
        let misses = self.inner.cache_misses.load(Ordering::Relaxed);
        let stale = self.inner.stale_hits.load(Ordering::Relaxed);
        let stale_age = self.inner.stale_age_max.load(Ordering::Relaxed);
        let mut meta = json!({
            "tool": self.inner.tool,
            "elapsed_ms": self.inner.started.elapsed().as_millis() as u64,
            "requests_made": requests,
            "cache_hit": hits > 0 && misses == 0,
            "cache_hits": hits,
            "cache_misses": misses,
        });
        if stale > 0 {
            meta["stale_hits"] = json!(stale);
            meta["stale_age_s"] = json!(stale_age);
        }
        if let Ok(map) = self.inner.sources.lock()
            && !map.is_empty()
        {
            let snapshot = map.clone();
            meta["sources_touched"] = json!(snapshot);
        }
        if let Ok(list) = self.inner.rate_limited.lock()
            && !list.is_empty()
        {
            meta["rate_limited"] = json!(*list);
        }
        if let Ok(list) = self.inner.warnings.lock()
            && !list.is_empty()
        {
            meta["warnings"] = json!(*list);
        }
        meta
    }
}

struct LaneState {
    last: Option<Instant>,
    cooldown_until: Option<Instant>,
    cooldown_source: Option<String>,
    cooldown_detail: Option<String>,
}

struct Lane {
    name: &'static str,
    min_interval: f64,
    state: tokio::sync::Mutex<LaneState>,
}

impl Lane {
    fn new(name: &'static str, min_interval: f64) -> Self {
        Self {
            name,
            min_interval: min_interval.max(0.0),
            state: tokio::sync::Mutex::new(LaneState {
                last: None,
                cooldown_until: None,
                cooldown_source: None,
                cooldown_detail: None,
            }),
        }
    }
}

#[derive(Default, Clone)]
struct HealthState {
    last_success: Option<i64>,
    last_error: Option<String>,
    last_error_at: Option<i64>,
    last_ok: Option<bool>,
    consecutive_failures: u32,
    requests: u64,
    errors: u64,
}

struct Inner {
    settings: Settings,
    db: Db,
    clients: Vec<Client>,
    next_client: AtomicUsize,
    lanes: BTreeMap<&'static str, Arc<Lane>>,
    health: Mutex<BTreeMap<String, HealthState>>,
    shards: Vec<tokio::sync::Mutex<()>>,
    session_locks: Vec<tokio::sync::Mutex<()>>,
    session_epoch: Vec<AtomicI64>,
    started_at: i64,
    global_requests: AtomicU64,
    global_rate_limits: AtomicU64,
}

/// Cheap-to-clone engine handle.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

impl Engine {
    pub fn new(settings: Settings) -> Result<Self> {
        let db = Db::open(&settings)?;
        let mut clients = Vec::new();
        let app_ua = settings.app_ua();
        let proxies: Vec<Option<String>> = if settings.proxies.is_empty() {
            vec![None]
        } else {
            settings.proxies.iter().cloned().map(Some).collect()
        };
        for proxy in proxies {
            let mut builder = Client::builder()
                .timeout(settings.http_timeout)
                .connect_timeout(Duration::from_secs(10).min(settings.http_timeout))
                .user_agent(app_ua.clone())
                .cookie_store(true)
                .pool_idle_timeout(Duration::from_secs(90));
            if let Some(p) = proxy {
                let rp = reqwest::Proxy::all(&p)
                    .map_err(|e| AppError::Config(format!("invalid proxy URL: {e}")))?;
                builder = builder.proxy(rp);
            }
            let client = builder
                .build()
                .map_err(|e| AppError::Internal(format!("HTTP client: {e}")))?;
            clients.push(client);
        }
        let n_clients = clients.len();
        let s = &settings;
        let mut lanes: BTreeMap<&'static str, Arc<Lane>> = BTreeMap::new();
        for (name, interval) in [
            ("trends", s.google_min_interval),
            ("google_suggest", s.suggest_min_interval),
            ("google_news", s.news_min_interval),
            ("wikimedia", s.wikipedia_min_interval),
            ("hn", s.web_min_interval),
            ("github", s.developer_min_interval),
            ("stackexchange", s.developer_min_interval),
            ("arxiv", s.research_min_interval),
            ("bluesky", s.social_min_interval),
            ("lemmy", s.social_min_interval),
            ("mastodon", s.social_min_interval),
            ("reddit", s.social_min_interval),
        ] {
            lanes.insert(name, Arc::new(Lane::new(name, interval)));
        }
        let mut health = BTreeMap::new();
        for name in KNOWN_SOURCES {
            health.insert((*name).to_string(), HealthState::default());
        }
        if settings.reddit_enabled {
            health.insert("reddit".to_string(), HealthState::default());
        }
        let inner = Inner {
            settings,
            db,
            clients,
            next_client: AtomicUsize::new(0),
            lanes,
            health: Mutex::new(health),
            shards: (0..CACHE_SHARDS).map(|_| tokio::sync::Mutex::new(())).collect(),
            session_locks: (0..n_clients).map(|_| tokio::sync::Mutex::new(())).collect(),
            session_epoch: (0..n_clients).map(|_| AtomicI64::new(0)).collect(),
            started_at: now_unix(),
            global_requests: AtomicU64::new(0),
            global_rate_limits: AtomicU64::new(0),
        };
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    #[cfg(test)]
    pub fn in_memory(settings: Settings) -> Result<Self> {
        let mut s = settings;
        s.disk_enabled = false;
        Self::new(s)
    }

    pub fn settings(&self) -> &Settings {
        &self.inner.settings
    }

    pub fn db(&self) -> &Db {
        &self.inner.db
    }

    // ------------------------------------------------------------------ cache

    fn fresh_row(&self, key: &str) -> Option<CacheRow> {
        match self.inner.db.cache_get(key) {
            Ok(Some(row)) if row.expires_at >= now_unix() => Some(row),
            _ => None,
        }
    }

    fn stale_row(&self, key: &str) -> Option<CacheRow> {
        match self.inner.db.cache_get(key) {
            Ok(Some(row)) => {
                let now = now_unix();
                if now - row.stored_at <= self.inner.settings.stale_grace {
                    Some(row)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Fetch through the persistent cache with single-flight coalescing and
    /// stale-if-error fallback. `fetch` should perform the network call(s) and
    /// return a deserialisable value.
    pub async fn cached<T, F, Fut>(
        &self,
        ctx: &CallCtx,
        source: &'static str,
        cache_key: &str,
        ttl_secs: i64,
        fetch: F,
    ) -> Result<Fetched<T>>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(row) = self.fresh_row(cache_key)
            && let Ok(value) = serde_json::from_str::<T>(&row.value)
        {
            ctx.cache_hit();
            return Ok(Fetched {
                value,
                freshness: Freshness::Cached,
                age_s: (now_unix() - row.stored_at).max(0),
            });
        }
        let shard_idx = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            cache_key.hash(&mut h);
            (h.finish() as usize) % CACHE_SHARDS
        };
        let _guard = self.inner.shards[shard_idx].lock().await;
        // Another request may have filled the cache while we waited for the shard.
        if let Some(row) = self.fresh_row(cache_key)
            && let Ok(value) = serde_json::from_str::<T>(&row.value)
        {
            ctx.cache_hit();
            return Ok(Fetched {
                value,
                freshness: Freshness::Cached,
                age_s: (now_unix() - row.stored_at).max(0),
            });
        }
        let stale_candidate = self.stale_row(cache_key);
        ctx.cache_miss();
        match fetch().await {
            Ok(value) => {
                if ttl_secs > 0
                    && let Ok(text) = serde_json::to_string(&value)
                    && text.len() <= MAX_CACHE_VALUE_BYTES
                {
                    let _ = self.inner.db.cache_put(cache_key, source, &text, ttl_secs);
                }
                Ok(Fetched {
                    value,
                    freshness: Freshness::Fresh,
                    age_s: 0,
                })
            }
            Err(err) => {
                let can_serve_stale = self.inner.settings.stale_fallback
                    && stale_candidate.is_some()
                    && stale_fallback_allowed(&err);
                if can_serve_stale {
                    let row = stale_candidate.expect("checked");
                    if let Ok(value) = serde_json::from_str::<T>(&row.value) {
                        let age = (now_unix() - row.stored_at).max(0);
                        ctx.stale(age);
                        ctx.warn(format!(
                            "Served a cached copy {:.1} days old for {source} because the live request failed ({}).",
                            age as f64 / 86_400.0,
                            err
                        ));
                        return Ok(Fetched {
                            value,
                            freshness: Freshness::Stale,
                            age_s: age,
                        });
                    }
                }
                Err(err)
            }
        }
    }

    fn lane(&self, name: &'static str) -> &Arc<Lane> {
        self.inner.lanes.get(name).expect("lane must be registered")
    }

    fn pick_client(&self, lane: &'static str) -> usize {
        if self.inner.clients.len() == 1 {
            return 0;
        }
        match lane {
            "trends" | "google_suggest" | "google_news" => {
                self.inner.next_client.fetch_add(1, Ordering::Relaxed) % self.inner.clients.len()
            }
            _ => 0,
        }
    }

    /// Wait for the lane's spacing (with jitter) and reject while it is cooling down.
    /// Counts a request on the call context once the request may actually be sent.
    pub async fn throttle(&self, ctx: &CallCtx, source: &str, lane: &'static str) -> Result<()> {
        let lane = self.lane(lane);
        let mut state = lane.state.lock().await;
        let now = Instant::now();
        if let Some(until) = state.cooldown_until {
            if until > now {
                let left = (until - now).as_secs_f64();
                let secs = left.ceil() as u64;
                let detail = state.cooldown_detail.clone().unwrap_or_else(|| "HTTP 429".into());
                ctx.rate_limited(source, Some(secs), "cooldown active");
                return Err(AppError::RateLimited {
                    service: pretty_source(source),
                    detail,
                    advice: format!(
                        "Cooling down for {secs} s (lane '{}'); cached and stale results remain available, uncached requests fail fast.",
                        lane.name
                    ),
                    retry_after: Some(Duration::from_secs_f64(left)),
                });
            }
            state.cooldown_until = None;
        }
        let jitter = if self.inner.settings.jitter > 0.0 {
            1.0 + rand::thread_rng().gen_range(0.0..=self.inner.settings.jitter)
        } else {
            1.0
        };
        let spacing = lane.min_interval * jitter;
        if spacing > 0.0
            && let Some(last) = state.last
        {
            let elapsed = now.saturating_duration_since(last).as_secs_f64();
            if elapsed < spacing {
                tokio::time::sleep(Duration::from_secs_f64(spacing - elapsed)).await;
            }
        }
        state.last = Some(Instant::now());
        drop(state);
        ctx.request(source);
        self.inner.global_requests.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn enter_cooldown(
        &self,
        ctx: &CallCtx,
        lane_name: &'static str,
        source: &str,
        header_secs: Option<f64>,
        detail: &str,
    ) -> AppError {
        let settings = &self.inner.settings;
        let mut seconds = match header_secs {
            Some(v) => v,
            None => settings.cooldown,
        };
        if seconds > 0.0 {
            seconds = seconds.clamp(1.0, settings.cooldown_max);
        } else {
            seconds = 0.0;
        }
        let until = Instant::now() + Duration::from_secs_f64(seconds);
        if seconds > 0.0 {
            let lane = self.lane(lane_name);
            let mut state = lane.state.lock().await;
            if state.cooldown_until.map(|u| u < until).unwrap_or(true) {
                state.cooldown_until = Some(until);
                state.cooldown_source = Some(source.to_string());
                state.cooldown_detail = Some(detail.to_string());
            }
            let left = state
                .cooldown_until
                .map(|u| u.saturating_duration_since(Instant::now()).as_secs_f64())
                .unwrap_or(0.0);
            drop(state);
            self.inner.global_rate_limits.fetch_add(1, Ordering::Relaxed);
            let secs = left.ceil() as u64;
            ctx.rate_limited(source, Some(secs), detail);
            if settings.cooldown > 0.0 || header_secs.is_some() {
                return AppError::RateLimited {
                    service: pretty_source(source),
                    detail: detail.to_string(),
                    advice: format!(
                        "Cooling down for {secs} s; uncached {} requests fail fast until then, while cached and stale results remain available.",
                        pretty_source(source)
                    ),
                    retry_after: Some(Duration::from_secs_f64(left)),
                };
            }
        }
        AppError::RateLimited {
            service: pretty_source(source),
            detail: detail.to_string(),
            advice: "Wait a minute before retrying; cached results remain available.".into(),
            retry_after: None,
        }
    }

    fn retry_after_secs(headers: &HeaderMap) -> Option<f64> {
        let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim().to_string();
        if let Ok(secs) = raw.parse::<f64>() {
            return Some(secs.max(0.0));
        }
        chrono::DateTime::parse_from_rfc2822(&raw)
            .ok()
            .map(|dt| (dt.timestamp() - now_unix()).max(0) as f64)
    }

    async fn ensure_google_session(&self, ctx: &CallCtx, client_idx: usize) -> Result<()> {
        let now = now_unix();
        if now - self.inner.session_epoch[client_idx].load(Ordering::Relaxed) < LOGIN_TTL_SECS {
            return Ok(());
        }
        let _guard = self.inner.session_locks[client_idx].lock().await;
        if now - self.inner.session_epoch[client_idx].load(Ordering::Relaxed) < LOGIN_TTL_SECS {
            return Ok(());
        }
        self.throttle(ctx, "google_trends", "trends").await?;
        let url = format!("{}/trends/?geo=US", self.inner.settings.trends_base);
        let response = self.inner.clients[client_idx]
            .get(&url)
            .header(reqwest::header::USER_AGENT, self.inner.settings.google_ua())
            .header(
                reqwest::header::ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            )
            .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .send()
            .await
            .map_err(|e| AppError::upstream("google_trends", AppError::safe_message(&e)))?;
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let header = Self::retry_after_secs(response.headers());
            let err = self
                .enter_cooldown(
                    ctx,
                    "trends",
                    "google_trends",
                    header,
                    "HTTP 429 while opening a session",
                )
                .await;
            self.record_error("google_trends", &err.to_string());
            return Err(err);
        }
        if !status.is_success() {
            let msg = format!("HTTP {}", status.as_u16());
            self.record_error("google_trends", &msg);
            return Err(AppError::upstream("google_trends", msg));
        }
        let _ = response.bytes().await;
        self.inner.session_epoch[client_idx].store(now_unix(), Ordering::Relaxed);
        self.record_success("google_trends");
        Ok(())
    }

    /// Perform an HTTP request with lane throttling, retries for transient errors,
    /// 429 cooldown handling and health tracking. HTTP error statuses outside
    /// `allow` are mapped to compact `AppError`s; query strings never leak.
    #[allow(clippy::too_many_arguments)]
    pub async fn http_text(
        &self,
        ctx: &CallCtx,
        source: &str,
        lane_name: &'static str,
        method: Method,
        url: &str,
        headers: &[(&str, &str)],
        query: Option<&[(&str, &str)]>,
        form: Option<&[(&str, &str)]>,
        allow: &[u16],
    ) -> Result<HttpResponse> {
        let max_attempts = self.inner.settings.retries.saturating_add(1);
        let client_idx = self.pick_client(lane_name);
        let client = &self.inner.clients[client_idx];
        let mut last_err: Option<AppError> = None;
        for attempt in 0..max_attempts {
            if lane_name == "trends"
                && let Err(e) = self.ensure_google_session(ctx, client_idx).await
            {
                if is_retryable(&e) && attempt + 1 < max_attempts {
                    last_err = Some(e);
                    continue;
                }
                return Err(e);
            }
            self.throttle(ctx, source, lane_name).await?;
            let mut req = client.request(method.clone(), url);
            // Undocumented Google web endpoints expect a browser User-Agent; the client's
            // default UA is the descriptive app UA used for APIs such as Wikimedia/GitHub.
            if lane_name == "trends" {
                req = req.header(reqwest::header::USER_AGENT, self.inner.settings.google_ua());
            }
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            if let Some(q) = query {
                req = req.query(q);
            }
            if let Some(f) = form {
                req = req.form(f);
            }
            let send_result = req.send().await;
            let response = match send_result {
                Ok(r) => r,
                Err(e) => {
                    let msg = AppError::safe_message(&e);
                    self.record_error(source, &msg);
                    let retryable = e.is_timeout() || e.is_connect() || e.is_request() || e.is_body();
                    let err = AppError::upstream(source, msg);
                    if retryable && attempt + 1 < max_attempts {
                        last_err = Some(err);
                        self.backoff_sleep(attempt).await;
                        continue;
                    }
                    return Err(err);
                }
            };
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let header = Self::retry_after_secs(response.headers());
                let _ = response.bytes().await;
                let err = self
                    .enter_cooldown(ctx, lane_name, source, header, "HTTP 429")
                    .await;
                self.record_error(source, &err.to_string());
                return Err(err);
            }
            if status.is_success() || allow.contains(&status.as_u16()) {
                let body = match response.text().await {
                    Ok(b) => b,
                    Err(e) => {
                        let msg = AppError::safe_message(&e);
                        self.record_error(source, &msg);
                        let err = AppError::upstream(source, msg);
                        if attempt + 1 < max_attempts {
                            last_err = Some(err);
                            self.backoff_sleep(attempt).await;
                            continue;
                        }
                        return Err(err);
                    }
                };
                self.record_success(source);
                return Ok(HttpResponse {
                    status: status.as_u16(),
                    body,
                });
            }
            let msg = format!("HTTP {}", status.as_u16());
            self.record_error(source, &msg);
            let _ = response.bytes().await;
            let err = AppError::upstream(source, msg);
            let transient = status.is_server_error() || status.as_u16() == 408;
            if transient && attempt + 1 < max_attempts {
                last_err = Some(err);
                self.backoff_sleep(attempt).await;
                continue;
            }
            return Err(err);
        }
        Err(last_err.unwrap_or_else(|| AppError::upstream(source, "request failed after retries")))
    }

    async fn backoff_sleep(&self, attempt: u32) {
        let factor = self.inner.settings.backoff.max(0.05);
        let base = 0.4 * factor.powi(attempt as i32);
        let jitter = rand::thread_rng().gen_range(0.0..=0.25);
        let delay = (base + jitter).min(20.0);
        if delay > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
        }
    }

    // ------------------------------------------------------------------ health

    fn record_success(&self, source: &str) {
        if let Ok(mut health) = self.inner.health.lock() {
            let entry = health.entry(source.to_string()).or_default();
            entry.last_ok = Some(true);
            entry.last_success = Some(now_unix());
            entry.consecutive_failures = 0;
            entry.requests += 1;
        }
    }

    fn record_error(&self, source: &str, message: &str) {
        if let Ok(mut health) = self.inner.health.lock() {
            let entry = health.entry(source.to_string()).or_default();
            entry.last_ok = Some(false);
            entry.last_error = Some(message.chars().take(240).collect());
            entry.last_error_at = Some(now_unix());
            entry.consecutive_failures += 1;
            entry.requests += 1;
            entry.errors += 1;
        }
    }

    /// Record a non-HTTP failure (e.g. a decode error after a 200) against a source.
    pub fn note_source_error(&self, source: &str, message: &str) {
        self.record_error(source, message);
    }

    /// Mark a successful parse when the HTTP helper was not used (e.g. mocked).
    pub fn note_source_success(&self, source: &str) {
        self.record_success(source);
    }

    pub fn source_statuses(&self) -> Vec<Value> {
        let health = self.inner.health.lock().map(|h| h.clone()).unwrap_or_default();
        let mut out = Vec::new();
        for (name, h) in health {
            let state = match h.last_ok {
                None => "idle",
                Some(true) => "live",
                Some(false) => "error",
            };
            out.push(json!({
                "name": name,
                "label": pretty_source(&name),
                "state": state,
                "last_success": h.last_success.map(iso_from_unix),
                "last_error": h.last_error,
                "last_error_at": h.last_error_at.map(iso_from_unix),
                "consecutive_failures": h.consecutive_failures,
                "requests": h.requests,
                "errors": h.errors,
            }));
        }
        out
    }

    pub async fn lane_statuses(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for lane in self.inner.lanes.values() {
            let state = lane.state.lock().await;
            let now = Instant::now();
            let cooldown = state
                .cooldown_until
                .and_then(|u| if u > now { Some(u - now) } else { None });
            out.push(json!({
                "lane": lane.name,
                "min_interval_s": lane.min_interval,
                "cooling_down": cooldown.is_some(),
                "retry_after_s": cooldown.map(|d| d.as_secs_f64().ceil() as u64),
                "cooldown_source": if cooldown.is_some() { state.cooldown_source.clone() } else { None },
                "cooldown_detail": if cooldown.is_some() { state.cooldown_detail.clone() } else { None },
            }));
        }
        out
    }

    pub fn global_stats(&self) -> Value {
        json!({
            "uptime_s": (now_unix() - self.inner.started_at).max(0),
            "started_at": iso_from_unix(self.inner.started_at),
            "requests_made": self.inner.global_requests.load(Ordering::Relaxed),
            "rate_limit_hits": self.inner.global_rate_limits.load(Ordering::Relaxed),
            "proxy_pool_size": self.inner.clients.len(),
        })
    }

    pub fn db_stats(&self) -> Value {
        let cache = self
            .inner
            .db
            .cache_stats(self.inner.settings.stale_grace)
            .unwrap_or_else(|e| json!({"error": e.to_string()}));
        let archive = self
            .inner
            .db
            .archive_stats()
            .unwrap_or_else(|e| json!({"error": e.to_string()}));
        json!({"cache": cache, "archive": archive})
    }

    pub fn sweep_cache(&self) -> usize {
        self.inner
            .db
            .cache_sweep(self.inner.settings.stale_grace)
            .unwrap_or(0)
    }
}

fn stale_fallback_allowed(err: &AppError) -> bool {
    matches!(
        err,
        AppError::RateLimited { .. } | AppError::Upstream { .. } | AppError::Decode { .. }
    )
}

fn is_retryable(err: &AppError) -> bool {
    matches!(err, AppError::Upstream { .. })
}

pub fn pretty_source(source: &str) -> String {
    match source {
        "google_trends" => "Google Trends",
        "google_autocomplete" => "Google Autocomplete",
        "google_news" => "Google News",
        "wikipedia" => "Wikipedia",
        "hacker_news" => "Hacker News",
        "bluesky" => "Bluesky",
        "lemmy" => "Lemmy",
        "mastodon" => "Mastodon",
        "github" => "GitHub",
        "stack_exchange" => "Stack Exchange",
        "arxiv" => "arXiv",
        "reddit" => "Reddit",
        other => other,
    }
    .to_string()
}

/// Build a namespaced cache key. The hash keeps keys bounded and avoids escaping issues.
pub fn cache_key(namespace: &str, parts: &[&str]) -> String {
    format!("v1:{namespace}:{}", crate::util::hash_key(parts))
}

/// Collect unique strings while preserving order (case-insensitive on normalized form).
pub fn dedupe_names(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let norm = crate::text::normalize_query(&item);
        if !norm.is_empty() && seen.insert(norm) {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn test_engine() -> Engine {
        let s = Settings {
            disk_enabled: false,
            archive_enabled: true,
            google_min_interval: 0.0,
            jitter: 0.0,
            retries: 0,
            ..Settings::default()
        };
        Engine::in_memory(s).unwrap()
    }

    #[tokio::test]
    async fn cache_coalesces_and_serves_fresh_then_stale() {
        let engine = test_engine();
        let ctx = CallCtx::new("test");
        let calls = Arc::new(AtomicUsize::new(0));
        let key = cache_key("unit", &["a"]);
        for _ in 0..2 {
            let calls = calls.clone();
            let got: Fetched<Value> = engine
                .cached(&ctx, "unit_source", &key, 60, || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"v": 1}))
                })
                .await
                .unwrap();
            assert_eq!(got.value["v"], 1);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(ctx.meta()["cache_hits"], 1);
        assert_eq!(ctx.meta()["cache_misses"], 1);
    }

    #[tokio::test]
    async fn stale_fallback_on_rate_limit() {
        let engine = test_engine();
        let ctx = CallCtx::new("test");
        let key = cache_key("unit", &["stale"]);
        // Seed an expired-but-retained cache row.
        engine
            .db()
            .cache_put(&key, "unit_source", "{\"v\":7}", -10)
            .unwrap();
        let got: Fetched<Value> = engine
            .cached(&ctx, "unit_source", &key, 60, || async {
                Err(AppError::RateLimited {
                    service: "Unit".into(),
                    detail: "HTTP 429".into(),
                    advice: "wait".into(),
                    retry_after: Some(Duration::from_secs(30)),
                })
            })
            .await
            .unwrap();
        assert_eq!(got.freshness, Freshness::Stale);
        assert_eq!(got.value["v"], 7);
        assert_eq!(ctx.meta()["stale_hits"], 1);
    }

    #[tokio::test]
    async fn validation_errors_do_not_get_stale_fallback() {
        let engine = test_engine();
        let ctx = CallCtx::new("test");
        let key = cache_key("unit", &["validation"]);
        engine
            .db()
            .cache_put(&key, "unit_source", "{\"v\":7}", -10)
            .unwrap();
        let err = engine
            .cached::<Value, _, _>(&ctx, "unit_source", &key, 60, || async {
                Err(AppError::validation("bad input"))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(_)));
    }

    #[test]
    fn rate_limit_cooldown_blocks_lane() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let engine = test_engine();
            let ctx = CallCtx::new("test");
            engine.throttle(&ctx, "google_trends", "trends").await.unwrap();
            let err = engine
                .enter_cooldown(&ctx, "trends", "google_trends", Some(30.0), "HTTP 429")
                .await;
            assert!(matches!(err, AppError::RateLimited { .. }));
            let blocked = engine.throttle(&ctx, "google_trends", "trends").await;
            assert!(matches!(blocked, Err(AppError::RateLimited { .. })));
            let statuses = engine.lane_statuses().await;
            let trends = statuses.iter().find(|s| s["lane"] == "trends").unwrap();
            assert_eq!(trends["cooling_down"], true);
            // Another lane is not blocked.
            engine.throttle(&ctx, "hacker_news", "hn").await.unwrap();
        });
    }
}
