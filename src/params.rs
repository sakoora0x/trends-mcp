//! Tool input schemas. These structs are shared by the MCP tool router and the
//! service layer, so validation and JSON Schema never drift apart.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub fn d_12m() -> String {
    "today 12-m".into()
}
pub fn d_3m() -> String {
    "today 3-m".into()
}
pub fn d_5y() -> String {
    "today 5-y".into()
}
pub fn d_geo_us() -> String {
    "US".into()
}
pub fn d_lang_en() -> String {
    "en".into()
}
pub fn d_limit_25() -> u32 {
    25
}
pub fn d_limit_20() -> u32 {
    20
}
pub fn d_limit_15() -> u32 {
    15
}
pub fn d_limit_10() -> u32 {
    10
}
pub fn d_limit_30() -> u32 {
    30
}
pub fn d_limit_50() -> u32 {
    50
}
pub fn d_limit_3() -> u32 {
    3
}
pub fn d_days_30() -> u32 {
    30
}
pub fn d_days_90() -> u32 {
    90
}
pub fn d_days_7() -> u32 {
    7
}
pub fn d_days_365() -> u32 {
    365
}
pub fn d_horizon() -> u32 {
    28
}
pub fn d_resolution() -> String {
    "COUNTRY".into()
}
pub fn d_stack() -> String {
    "stackoverflow".into()
}
pub fn d_window() -> String {
    "month".into()
}
pub fn d_audience() -> String {
    "general readers".into()
}
pub fn d_format() -> String {
    "json".into()
}
pub fn d_depth() -> String {
    "standard".into()
}
pub fn d_prefix_budget() -> u32 {
    6
}
pub fn d_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InterestOverTimeArgs {
    /// 1-5 search terms (plain text, not Google entity mids).
    pub keywords: Vec<String>,
    /// Trends window: now 1-H, now 4-H, now 1-d, now 7-d, today 1-m, today 3-m, today 12-m, today 5-y, all, or "YYYY-MM-DD YYYY-MM-DD".
    #[serde(default = "d_12m")]
    pub timeframe: String,
    /// "" = worldwide; ISO country ('US', 'BR') or region ('US-CA').
    #[serde(default)]
    pub geo: String,
    /// Google Trends category id; 0 = all. See list_categories.
    #[serde(default)]
    pub category: i64,
    /// Search property: "" web, news, youtube, images, froogle (Shopping).
    #[serde(default)]
    pub gprop: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CompareKeywordsArgs {
    /// 2-5 search terms to compare on one shared 0-100 scale.
    pub keywords: Vec<String>,
    #[serde(default = "d_12m")]
    pub timeframe: String,
    #[serde(default)]
    pub geo: String,
    #[serde(default)]
    pub category: i64,
    #[serde(default)]
    pub gprop: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RelatedQueriesArgs {
    /// Search phrase to expand.
    pub keyword: String,
    #[serde(default = "d_3m")]
    pub timeframe: String,
    #[serde(default)]
    pub geo: String,
    #[serde(default)]
    pub category: i64,
    #[serde(default)]
    pub gprop: String,
    /// Items returned per top/rising list (1-50).
    #[serde(default = "d_limit_25")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RelatedTopicsArgs {
    pub keyword: String,
    #[serde(default = "d_3m")]
    pub timeframe: String,
    #[serde(default)]
    pub geo: String,
    #[serde(default)]
    pub category: i64,
    #[serde(default)]
    pub gprop: String,
    #[serde(default = "d_limit_25")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InterestByRegionArgs {
    /// 1-5 search terms.
    pub keywords: Vec<String>,
    #[serde(default = "d_12m")]
    pub timeframe: String,
    /// "" = worldwide (COUNTRY only); otherwise country/region for REGION, or "US"/"" for CITY and DMA.
    #[serde(default)]
    pub geo: String,
    /// COUNTRY, REGION, CITY or DMA.
    #[serde(default = "d_resolution")]
    pub resolution: String,
    #[serde(default)]
    pub category: i64,
    #[serde(default)]
    pub gprop: String,
    #[serde(default = "d_limit_20")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SuggestKeywordsArgs {
    pub keyword: String,
    #[serde(default)]
    pub geo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TrendingNowArgs {
    /// Country code ('US', 'GB', 'BR') or US state ('US-CA'); default US.
    #[serde(default = "d_geo_us")]
    pub geo: String,
    /// Linked headlines returned per trend (0-10).
    #[serde(default = "d_limit_3")]
    pub max_articles: u32,
    /// Keep only trends whose title or headlines contain every word given.
    #[serde(default)]
    pub topic_filter: String,
    /// Maximum trends returned (1-100).
    #[serde(default = "d_limit_25")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ListCategoriesArgs {
    /// Case-insensitive substring filter, e.g. "coffee" or "software".
    #[serde(default)]
    pub search: String,
    #[serde(default = "d_limit_50")]
    pub limit: u32,
    /// Optional market geo; controls category language.
    #[serde(default)]
    pub geo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SeasonalityArgs {
    pub keyword: String,
    #[serde(default)]
    pub geo: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CompareChannelsArgs {
    pub keyword: String,
    #[serde(default)]
    pub geo: String,
    #[serde(default = "d_12m")]
    pub timeframe: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ForecastInterestArgs {
    pub keyword: String,
    #[serde(default)]
    pub geo: String,
    /// History window used to fit the model; "today 12-m" or "today 5-y" work best.
    #[serde(default = "d_12m")]
    pub timeframe: String,
    /// Days ahead to forecast (7-180). Output points follow the series cadence (daily/weekly).
    #[serde(default = "d_horizon")]
    pub horizon_days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MineQuestionsArgs {
    /// Seed topic; pass it in the market's language when geo is non-English.
    pub seed: String,
    #[serde(default)]
    pub geo: String,
    /// Questions returned (1-100).
    #[serde(default = "d_limit_30")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DiscoverTopicsArgs {
    /// 1-5 seed keywords.
    pub seed_keywords: Vec<String>,
    #[serde(default)]
    pub geo: String,
    /// Window for BOTH the trend summary and rising/top related queries (default today 12-m; use today 3-m for fresher, newsier queries; lifecycle needs >= 6 months).
    #[serde(default = "d_12m")]
    pub timeframe: String,
    #[serde(default)]
    pub category: i64,
    #[serde(default)]
    pub gprop: String,
    /// Maximum top and maximum rising related queries considered per seed (1-50).
    #[serde(default = "d_limit_15")]
    pub max_per_seed: u32,
    /// Queries the site already ranks for or has pages about; drives coverage labels.
    #[serde(default)]
    pub site_queries: Option<Vec<String>>,
    /// Drop candidates fully covered by site_queries.
    #[serde(default)]
    pub exclude_covered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AeoOpportunitiesArgs {
    /// 1-5 seed keywords; start with 1-2 to limit latency and rate-limit risk.
    pub seeds: Vec<String>,
    #[serde(default)]
    pub geo: String,
    #[serde(default = "d_3m")]
    pub timeframe: String,
    /// Clusters returned (1-25).
    #[serde(default = "d_limit_10")]
    pub limit: u32,
    #[serde(default)]
    pub site_queries: Option<Vec<String>>,
    #[serde(default)]
    pub exclude_covered: bool,
    /// Autocomplete question prefixes per seed (1-15). Default 6 keeps the call fast.
    #[serde(default = "d_prefix_budget")]
    pub prefix_budget: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ValidateTopicArgs {
    /// Plain-text search phrase to validate (not a Google entity mid).
    pub topic: String,
    #[serde(default)]
    pub geo: String,
    /// Optional queries the site already ranks for; full coverage turns the verdict into update_existing.
    #[serde(default)]
    pub site_queries: Option<Vec<String>>,
    /// Include Bluesky + Lemmy discussion as supporting evidence (best effort).
    #[serde(default = "d_true")]
    pub include_social: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NewsCoverageArgs {
    pub topic: String,
    #[serde(default = "d_geo_us")]
    pub geo: String,
    /// Headlines returned (1-50).
    #[serde(default = "d_limit_10")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WikiAttentionArgs {
    pub topic: String,
    /// Wikipedia edition code: en, pt, de, es, fr, ...
    #[serde(default = "d_lang_en")]
    pub lang: String,
    /// Days of daily pageviews (7-90); ends yesterday UTC.
    #[serde(default = "d_days_30")]
    pub days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HackerNewsArgs {
    pub query: String,
    /// Only stories from the last N days (1-365); 0 = all time. Default 365.
    #[serde(default = "d_days_365")]
    pub days: u32,
    /// Stories returned (1-50).
    #[serde(default = "d_limit_15")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SocialPulseArgs {
    pub topic: String,
    /// Lemmy/Reddit window: week, month, year or all.
    #[serde(default = "d_window")]
    pub window: String,
    /// Posts returned per source (1-50).
    #[serde(default = "d_limit_15")]
    pub limit: u32,
    /// Subset of ["bluesky", "lemmy", "mastodon"] (default: all three).
    #[serde(default)]
    pub sources: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DeveloperPulseArgs {
    pub topic: String,
    /// Stack Exchange site slug: stackoverflow, superuser, security, coffee, cooking, travel, ...
    #[serde(default = "d_stack")]
    pub stack_site: String,
    /// Items returned per source (1-50).
    #[serde(default = "d_limit_10")]
    pub limit: u32,
    /// Include GitHub issue/PR discussion search (uses another GitHub search request).
    #[serde(default = "d_true")]
    pub include_github_issues: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ResearchPulseArgs {
    pub topic: String,
    /// Papers returned (1-50).
    #[serde(default = "d_limit_10")]
    pub limit: u32,
    #[serde(default = "d_geo_us")]
    pub wiki_lang: String,
    #[serde(default = "d_days_30")]
    pub wiki_days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CrossSourcePulseArgs {
    pub topic: String,
    #[serde(default)]
    pub geo: String,
    /// Lemmy/Reddit window: week, month, year or all.
    #[serde(default = "d_window")]
    pub window: String,
    /// Items returned per source (1-50).
    #[serde(default = "d_limit_10")]
    pub limit: u32,
    /// Any subset of: google_news, wikipedia, hacker_news, bluesky, lemmy, mastodon, github, stack_exchange, arxiv.
    #[serde(default)]
    pub sources: Option<Vec<String>>,
    #[serde(default = "d_stack")]
    pub stack_site: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ResearchBriefArgs {
    /// Topic to research (one phrase works best).
    pub topic: String,
    #[serde(default = "d_audience")]
    pub audience: String,
    #[serde(default)]
    pub geo: String,
    #[serde(default)]
    pub site_queries: Option<Vec<String>>,
    /// "json" (default) or "markdown" (adds a report_markdown field).
    #[serde(default = "d_format")]
    pub format: String,
    /// "standard" (default: related + 4 question prefixes + pulse) or "deep" (more prefixes, channels, seasonality).
    #[serde(default = "d_depth")]
    pub depth: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WhatChangedArgs {
    /// 1-5 seed keywords.
    pub seeds: Vec<String>,
    #[serde(default)]
    pub geo: String,
    /// Compare against the newest snapshot at least this many days old (1-90).
    #[serde(default = "d_days_7")]
    pub since_days: u32,
    /// Refresh current data first (default true). False = archive only, zero network requests.
    #[serde(default = "d_true")]
    pub refresh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TrendHistoryArgs {
    pub keyword: String,
    #[serde(default)]
    pub geo: String,
    /// Days of local archive to inspect (1-365).
    #[serde(default = "d_days_90")]
    pub days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RecurringTopicsArgs {
    #[serde(default)]
    pub geo: String,
    #[serde(default = "d_days_90")]
    pub days: u32,
    /// Minimum separate breakout episodes (2-10).
    #[serde(default = "d_limit_3")]
    pub min_episodes: u32,
    #[serde(default)]
    pub seeds: Option<Vec<String>>,
    #[serde(default = "d_limit_20")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WatchlistAddArgs {
    /// Topic or query to monitor.
    pub topic: String,
    #[serde(default)]
    pub geo: String,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WatchlistRemoveArgs {
    /// Watched topic (case/punctuation insensitive) or numeric watch id.
    pub topic_or_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, Default)]
pub struct EmptyArgs {}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WatchlistDigestArgs {
    /// Restrict to this geo; omit to use each item's stored geo.
    #[serde(default)]
    pub geo: Option<String>,
    /// Snapshot baseline age in days (1-90).
    #[serde(default = "d_days_7")]
    pub since_days: u32,
    /// Refresh from the network before comparing (default true).
    #[serde(default = "d_true")]
    pub refresh: bool,
    /// Maximum watchlist items processed (1-50).
    #[serde(default = "d_limit_20")]
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CacheClearArgs {
    /// Only delete expired entries (default true); false wipes all cached payloads.
    #[serde(default = "d_true")]
    pub expired_only: bool,
}
