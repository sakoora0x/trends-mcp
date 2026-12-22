//! Runtime configuration. Everything is overridable by environment variable so a
//! single static binary works in Claude Desktop, Cursor, CI and containers alike.

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use directories::ProjectDirs;

use crate::error::{AppError, Result};

pub const APP_NAME: &str = "trends-mcp";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/sakoora0x/trends-mcp";
pub const SCHEMA_VERSION: u32 = 1;

/// User-facing default browser UA for the undocumented Google web endpoints.
/// API sources (Wikimedia, GitHub, …) use a descriptive `trends-mcp/…` UA instead.
/// Weeks in which multiple unrelated keywords showed the same sustained step,
/// suggesting a Google sampling/source change rather than a real demand change.
pub const KNOWN_SOURCE_SHIFTS: &[(&str, &str)] = &[(
    "2026-07-12",
    "Shared step-down observed across unrelated keywords; treat growth spanning this week as a probable sampling artifact, not a demand change.",
)];

pub const BROWSER_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct Settings {
    pub data_dir: PathBuf,
    /// `false` keeps everything in an in-memory SQLite database (no persistence).
    pub disk_enabled: bool,
    pub archive_enabled: bool,
    pub archive_days: i64,
    /// Pin the Trends / Autocomplete language (`en-US`). `None` follows `geo`.
    pub hl_pin: Option<String>,
    /// Google Trends timezone offset in minutes (UTC by default).
    pub tz: i32,
    pub explore_ttl: i64,
    pub news_ttl: i64,
    pub rss_ttl: i64,
    pub static_ttl: i64,
    pub social_ttl: i64,
    pub wikipedia_min_interval: f64,
    pub google_min_interval: f64,
    pub suggest_min_interval: f64,
    pub news_min_interval: f64,
    pub web_min_interval: f64,
    pub social_min_interval: f64,
    pub developer_min_interval: f64,
    pub research_min_interval: f64,
    pub jitter: f64,
    pub retries: u32,
    pub backoff: f64,
    pub http_timeout: Duration,
    pub cooldown: f64,
    pub cooldown_max: f64,
    pub stale_fallback: bool,
    pub stale_grace: i64,
    pub max_series_points: usize,
    pub max_cache_entries: usize,
    /// Optional proxy URLs. When set, Google traffic rotates across them.
    pub proxies: Vec<String>,
    pub user_agent: Option<String>,
    /// Optional GitHub token to raise the search rate limit (10 → 30 req/min).
    pub github_token: Option<String>,
    pub hn_enabled: bool,
    pub reddit_enabled: bool,
    pub bluesky_host: String,
    pub lemmy_host: String,
    pub mastodon_host: String,
    pub default_geo: String,
    pub http_host: String,
    pub http_port: u16,
    pub log_level: String,
    /// Override upstream hostnames (used by integration tests and self-hosted mirrors).
    pub trends_base: String,
    pub suggest_base: String,
    pub news_base: String,
    /// Optional base URL for Wikipedia's API root (requests go to `{base}/w/api.php`).
    pub wikipedia_api_base: Option<String>,
    pub wikimedia_base: String,
    pub hn_base: String,
    pub github_base: String,
    pub stackexchange_base: String,
    pub arxiv_base: String,
}

impl Default for Settings {
    fn default() -> Self {
        let data_dir = default_data_dir();
        Self {
            data_dir,
            disk_enabled: true,
            archive_enabled: true,
            archive_days: 365,
            hl_pin: None,
            tz: 0,
            explore_ttl: 900,
            news_ttl: 900,
            rss_ttl: 300,
            static_ttl: 86_400,
            social_ttl: 900,
            wikipedia_min_interval: 0.5,
            google_min_interval: 3.0,
            suggest_min_interval: 0.35,
            news_min_interval: 0.5,
            web_min_interval: 1.0,
            social_min_interval: 0.6,
            developer_min_interval: 1.0,
            research_min_interval: 1.0,
            jitter: 0.5,
            retries: 3,
            backoff: 1.5,
            http_timeout: Duration::from_secs(20),
            cooldown: 60.0,
            cooldown_max: 600.0,
            stale_fallback: true,
            stale_grace: 7 * 86_400,
            max_series_points: 60,
            max_cache_entries: 5_000,
            proxies: Vec::new(),
            user_agent: None,
            github_token: None,
            hn_enabled: true,
            reddit_enabled: false,
            bluesky_host: "https://api.bsky.app".into(),
            lemmy_host: "https://lemmy.world".into(),
            mastodon_host: "https://mastodon.social".into(),
            default_geo: String::new(),
            http_host: "127.0.0.1".into(),
            http_port: 8787,
            log_level: "warn".into(),
            trends_base: "https://trends.google.com".into(),
            suggest_base: "https://suggestqueries.google.com".into(),
            news_base: "https://news.google.com".into(),
            wikipedia_api_base: None,
            wikimedia_base: "https://wikimedia.org".into(),
            hn_base: "https://hn.algolia.com".into(),
            github_base: "https://api.github.com".into(),
            stackexchange_base: "https://api.stackexchange.com".into(),
            arxiv_base: "https://export.arxiv.org".into(),
        }
    }
}

impl Settings {
    pub fn from_env() -> Result<Self> {
        let mut s = Self::default();
        if let Some(raw) = env_nonempty("TRENDS_DATA_DIR") {
            s.data_dir = PathBuf::from(expand_tilde(&raw));
        }
        if let Some(raw) = env_nonempty("TRENDS_CACHE_DIR") {
            // Backwards-compatible alias.
            s.data_dir = PathBuf::from(expand_tilde(&raw));
        }
        if let Some(raw) = env_nonempty("TRENDS_CACHE") {
            s.disk_enabled = parse_bool("TRENDS_CACHE", &raw)?;
        }
        if let Some(raw) = env_nonempty("TRENDS_ARCHIVE") {
            s.archive_enabled = parse_bool("TRENDS_ARCHIVE", &raw)?;
        }
        s.archive_days = env_i64("TRENDS_ARCHIVE_DAYS", s.archive_days, 1, 3650)?;
        s.hl_pin = env_nonempty("TRENDS_HL").map(|v| v.trim().to_string());
        s.tz = env_i64("TRENDS_TZ", s.tz as i64, -720, 840)? as i32;
        s.explore_ttl = env_i64("TRENDS_EXPLORE_TTL", s.explore_ttl, 0, 86_400 * 30)?;
        s.news_ttl = env_i64("TRENDS_NEWS_TTL", s.news_ttl, 0, 86_400 * 30)?;
        s.rss_ttl = env_i64("TRENDS_RSS_TTL", s.rss_ttl, 0, 86_400 * 30)?;
        s.static_ttl = env_i64("TRENDS_STATIC_TTL", s.static_ttl, 0, 86_400 * 365)?;
        s.social_ttl = env_i64("TRENDS_SOCIAL_TTL", s.social_ttl, 0, 86_400 * 30)?;
        s.jitter = env_f64("TRENDS_JITTER", s.jitter, 0.0, 5.0)?;
        s.google_min_interval = env_f64("TRENDS_GOOGLE_MIN_INTERVAL", s.google_min_interval, 0.0, 120.0)?;
        s.suggest_min_interval = env_f64("TRENDS_SUGGEST_MIN_INTERVAL", s.suggest_min_interval, 0.0, 120.0)?;
        s.news_min_interval = env_f64("TRENDS_NEWS_MIN_INTERVAL", s.news_min_interval, 0.0, 120.0)?;
        s.wikipedia_min_interval = env_f64("TRENDS_WIKI_MIN_INTERVAL", s.wikipedia_min_interval, 0.0, 120.0)?;
        s.web_min_interval = env_f64("TRENDS_WEB_MIN_INTERVAL", s.web_min_interval, 0.0, 120.0)?;
        s.social_min_interval = env_f64("TRENDS_SOCIAL_MIN_INTERVAL", s.social_min_interval, 0.0, 120.0)?;
        s.developer_min_interval = env_f64(
            "TRENDS_DEVELOPER_MIN_INTERVAL",
            s.developer_min_interval,
            0.0,
            120.0,
        )?;
        s.research_min_interval = env_f64(
            "TRENDS_RESEARCH_MIN_INTERVAL",
            s.research_min_interval,
            0.0,
            120.0,
        )?;
        s.retries = env_i64("TRENDS_RETRIES", s.retries as i64, 0, 10)? as u32;
        s.backoff = env_f64("TRENDS_BACKOFF", s.backoff, 0.0, 30.0)?;
        s.http_timeout =
            Duration::from_secs(
                env_i64("TRENDS_HTTP_TIMEOUT", s.http_timeout.as_secs() as i64, 1, 120)? as u64,
            );
        s.cooldown = env_f64("TRENDS_COOLDOWN", s.cooldown, 0.0, 3600.0)?;
        s.cooldown_max = env_f64("TRENDS_COOLDOWN_MAX", s.cooldown_max, 1.0, 86_400.0)?;
        if let Some(raw) = env_nonempty("TRENDS_STALE_FALLBACK") {
            s.stale_fallback = parse_bool("TRENDS_STALE_FALLBACK", &raw)?;
        }
        s.stale_grace = env_i64("TRENDS_STALE_GRACE", s.stale_grace, 0, 90 * 86_400)?;
        s.max_series_points =
            env_i64("TRENDS_MAX_SERIES_POINTS", s.max_series_points as i64, 10, 2000)? as usize;
        s.max_cache_entries = env_i64(
            "TRENDS_MAX_CACHE_ENTRIES",
            s.max_cache_entries as i64,
            50,
            1_000_000,
        )? as usize;
        if let Some(raw) = env_nonempty("TRENDS_PROXIES").or_else(|| env_nonempty("TRENDS_PROXY")) {
            s.proxies = raw
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect();
            for p in &s.proxies {
                url::Url::parse(p).map_err(|e| AppError::Config(format!("invalid proxy URL {p:?}: {e}")))?;
            }
        }
        s.user_agent = env_nonempty("TRENDS_USER_AGENT");
        s.github_token = env_nonempty("TRENDS_GITHUB_TOKEN");
        if let Some(raw) = env_nonempty("TRENDS_HN") {
            s.hn_enabled = parse_bool("TRENDS_HN", &raw)?;
        }
        if let Some(raw) = env_nonempty("TRENDS_REDDIT") {
            s.reddit_enabled = parse_bool("TRENDS_REDDIT", &raw)?;
        }
        if let Some(v) = env_nonempty("TRENDS_BLUESKY_HOST") {
            s.bluesky_host = v.trim_end_matches('/').into();
        }
        if let Some(v) = env_nonempty("TRENDS_LEMMY_HOST") {
            s.lemmy_host = v.trim_end_matches('/').into();
        }
        if let Some(v) = env_nonempty("TRENDS_MASTODON_HOST") {
            s.mastodon_host = v.trim_end_matches('/').into();
        }
        if let Some(v) = env_nonempty("TRENDS_DEFAULT_GEO") {
            s.default_geo = v.trim().to_uppercase();
        }
        if let Some(v) = env_nonempty("TRENDS_HTTP_HOST") {
            s.http_host = v;
        }
        s.http_port = env_i64("TRENDS_HTTP_PORT", s.http_port as i64, 1, 65535)? as u16;
        if let Some(v) = env_nonempty("TRENDS_LOG_LEVEL").or_else(|| env_nonempty("RUST_LOG")) {
            s.log_level = v;
        }
        if let Some(v) = env_nonempty("TRENDS_TRENDS_BASE") {
            s.trends_base = v.trim_end_matches('/').into();
        }
        if let Some(v) = env_nonempty("TRENDS_SUGGEST_BASE") {
            s.suggest_base = v.trim_end_matches('/').into();
        }
        if let Some(v) = env_nonempty("TRENDS_NEWS_BASE") {
            s.news_base = v.trim_end_matches('/').into();
        }
        Ok(s)
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("trends.db")
    }

    /// Language used for Trends / Autocomplete / question prefixes in this market.
    pub fn hl_for(&self, geo: &str) -> String {
        if let Some(pin) = &self.hl_pin {
            return pin.clone();
        }
        hl_for_geo(geo).to_string()
    }

    pub fn google_ua(&self) -> &str {
        self.user_agent.as_deref().unwrap_or(BROWSER_UA)
    }

    pub fn app_ua(&self) -> String {
        match &self.user_agent {
            Some(ua) => ua.clone(),
            None => format!("{APP_NAME}/{APP_VERSION} (+{REPO_URL})"),
        }
    }

    pub fn public_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "data_dir": if self.disk_enabled { Some(self.data_dir.display().to_string()) } else { None },
            "disk_cache": self.disk_enabled,
            "archive": self.archive_enabled,
            "archive_days": self.archive_days,
            "hl": self.hl_pin.clone().unwrap_or_else(|| "auto (follows geo)".into()),
            "tz": self.tz,
            "timeouts_s": self.http_timeout.as_secs(),
            "retries": self.retries,
            "cooldown_s": self.cooldown,
            "stale_fallback": self.stale_fallback,
            "max_series_points": self.max_series_points,
            "proxies": self.proxies.len(),
            "hn_enabled": self.hn_enabled,
            "reddit_enabled": self.reddit_enabled,
            "google_min_interval_s": self.google_min_interval,
            "suggest_min_interval_s": self.suggest_min_interval,
            "news_min_interval_s": self.news_min_interval,
            "wikipedia_min_interval_s": self.wikipedia_min_interval,
            "web_min_interval_s": self.web_min_interval,
            "social_min_interval_s": self.social_min_interval,
            "developer_min_interval_s": self.developer_min_interval,
            "research_min_interval_s": self.research_min_interval,
            "bluesky_host": self.bluesky_host,
            "lemmy_host": self.lemmy_host,
            "mastodon_host": self.mastodon_host,
        })
    }
}

fn default_data_dir() -> PathBuf {
    ProjectDirs::from("com", "sakoora0x", APP_NAME)
        .map(|p| p.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".trends-mcp"))
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn parse_bool(name: &str, raw: &str) -> Result<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(AppError::Config(format!(
            "{name} must be a boolean (got {raw:?})"
        ))),
    }
}

fn env_i64(name: &str, default: i64, min: i64, max: i64) -> Result<i64> {
    match env_nonempty(name) {
        None => Ok(default),
        Some(raw) => {
            let value: i64 = raw
                .parse()
                .map_err(|_| AppError::Config(format!("{name} must be an integer (got {raw:?})")))?;
            if value < min || value > max {
                return Err(AppError::Config(format!(
                    "{name} must be between {min} and {max} (got {value})"
                )));
            }
            Ok(value)
        }
    }
}

fn env_f64(name: &str, default: f64, min: f64, max: f64) -> Result<f64> {
    match env_nonempty(name) {
        None => Ok(default),
        Some(raw) => {
            let value: f64 = raw
                .parse()
                .map_err(|_| AppError::Config(format!("{name} must be a number (got {raw:?})")))?;
            if !value.is_finite() || value < min || value > max {
                return Err(AppError::Config(format!(
                    "{name} must be between {min} and {max} (got {value})"
                )));
            }
            Ok(value)
        }
    }
}

fn expand_tilde(raw: &str) -> String {
    if (raw == "~" || raw.starts_with("~/"))
        && let Some(home) = env::var_os("HOME")
    {
        let rest = raw.strip_prefix('~').unwrap_or("");
        return format!("{}{}", PathBuf::from(home).display(), rest);
    }
    raw.to_string()
}

/// Map a geo code (country or region) to a Google UI language. Covers the markets
/// where translated question prefixes exist plus all commonly requested locales.
pub fn hl_for_geo(geo: &str) -> &'static str {
    let country = geo.split('-').next().unwrap_or("").to_ascii_uppercase();
    match country.as_str() {
        "AR" => "es-AR",
        "AT" => "de-AT",
        "AU" => "en-AU",
        "BE" => "nl-BE",
        "BR" => "pt-BR",
        "CA" => "en-CA",
        "CH" => "de-CH",
        "CL" => "es-CL",
        "CN" => "zh-CN",
        "CO" => "es-CO",
        "CZ" => "cs-CZ",
        "DE" => "de-DE",
        "DK" => "da-DK",
        "EG" => "ar-EG",
        "ES" => "es-ES",
        "FI" => "fi-FI",
        "FR" => "fr-FR",
        "GB" => "en-GB",
        "GR" => "el-GR",
        "HK" => "zh-HK",
        "HU" => "hu-HU",
        "ID" => "id-ID",
        "IE" => "en-IE",
        "IL" => "he-IL",
        "IN" => "en-IN",
        "IT" => "it-IT",
        "JP" => "ja-JP",
        "KR" => "ko-KR",
        "MX" => "es-MX",
        "MY" => "ms-MY",
        "NG" => "en-NG",
        "NL" => "nl-NL",
        "NO" => "no-NO",
        "NZ" => "en-NZ",
        "PE" => "es-PE",
        "PH" => "en-PH",
        "PL" => "pl-PL",
        "PT" => "pt-PT",
        "RO" => "ro-RO",
        "RU" => "ru-RU",
        "SA" => "ar-SA",
        "SE" => "sv-SE",
        "SG" => "en-SG",
        "TH" => "th-TH",
        "TR" => "tr-TR",
        "TW" => "zh-TW",
        "UA" => "uk-UA",
        "US" => "en-US",
        "VN" => "vi-VN",
        "ZA" => "en-ZA",
        _ => "en-US",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geo_language_mapping() {
        assert_eq!(hl_for_geo("BR"), "pt-BR");
        assert_eq!(hl_for_geo("BR-SP"), "pt-BR");
        assert_eq!(hl_for_geo(""), "en-US");
        assert_eq!(hl_for_geo("xx"), "en-US");
    }

    #[test]
    fn defaults_are_sane() {
        let s = Settings::default();
        assert_eq!(s.google_min_interval, 3.0);
        assert!(s.stale_grace > 0);
        assert!(s.max_series_points >= 10);
    }
}
