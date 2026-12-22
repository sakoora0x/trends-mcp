//! MCP server surface: 32 tools, 6 prompts and 5 resources on top of the
//! transport-agnostic [`Service`]. Tool handlers are thin wrappers around the
//! service; they create a per-call `CallCtx`, attach the envelope and map domain
//! errors to MCP tool errors.

use std::future::Future;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation, ListPromptsResult,
    ListResourcesResult, Prompt, PromptArgument, PromptMessage, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, Role, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData as McpError, Json, ServerHandler, tool, tool_handler, tool_router};
use serde_json::{Value, json};

use crate::config::{APP_VERSION, REPO_URL};
use crate::engine::CallCtx;
use crate::params::*;
use crate::service::{Service, finish};

const INSTRUCTIONS: &str = r#"trends-mcp is a keyless, local-first trend-intelligence and content-research server. It reads Google Trends, Google Autocomplete, Google News, Wikipedia, Hacker News, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv. Everything is read-only from the outside world; the local SQLite database stores a cache, an observation archive and your watchlist.

RECOMMENDED WORKFLOWS
1) Content ideation: discover_topics (1 seed) -> mine_questions on the strongest seed -> aeo_opportunities for answer-engine gaps -> compare_keywords for 2-5 finalists -> validate_topic on the one or two you would write.
2) One-shot research: research_brief(topic) returns trend, ranked angles, questions, news, cross-source pulse and an outline; use format="markdown" for a ready report. Then validate_topic the top angle.
3) Weekly monitoring: what_changed (first run records a baseline; rerun after rerun_date) -> interest_over_time for any review item before retiring it -> recurring_topics for durable pages -> compare_channels for format.
4) Validation: validate_topic returns write_now / schedule / update_existing / watch / skip with reasons. A null verdict means the required trend read was unavailable, not a no. Thin/noisy data never yields skip.

READING RESULTS
- Every tool result has schema_version, generated_at, server_version and _meta (requests_made, cache_hits, cache_misses, elapsed_ms, sources_touched, stale_hits when relevant, rate_limited when relevant, warnings for clamped inputs).
- Interest values are relative 0-100 within the request, never search volume. direction describes the whole window; direction_now is the recent slope (per 30 days) and is what matters for "publish now". growth_3m needs today 12-m; growth_12m needs today 5-y.
- Lifecycle stages: emerging, accelerating, peaking, declining, evergreen, dormant, volatile, unknown. A stage needs >= 6 months, so 3-month windows return unknown. Twelve months cannot distinguish a new topic from a seasonal one: check seasonality or validate_topic (uses 5 years).
- Score/score_breakdown are transparent ranking heuristics, not traffic or ranking probability. Breakout and rising values are growth, not size; validate finalists with interest_over_time.
- suspect marks spam-like queries (kept out of rankings, listed in filtered_out/suspect). off_topic marks candidates sharing no content word with a multi-word seed; verify before discarding adjacent topics.
- level_shift warns when a sustained step may distort growth; shared steps or known source shifts are flagged likely_artifact. Empty results carry a reason. Clamped inputs appear in _meta.warnings.
- Pass site_queries (queries the site already ranks for or page titles) to discover_topics, aeo_opportunities, validate_topic or research_brief to get coverage covered/partial/gap; exclude_covered drops fully covered candidates.

RATE LIMITS AND RELIABILITY
- Google Trends aggressively rate-limits undocumented endpoints. Each lane (trends, autocomplete, news, wikimedia, social, developer, research) has its own spacing and 429 cooldown, so a Trends 429 does not block Autocomplete, News, Wikipedia, HN, social, GitHub, Stack Exchange or arXiv. Cached results and expired-but-retained results (up to TRENDS_STALE_GRACE days, flagged with stale_hits) remain available during rate limiting. Check trends_status for cooldown timing.
- Start composites with one seed; discover_topics shares one explore bundle for trend + related queries (3 Google Trends HTTP calls per seed after the first; the first seed also opens a session), validate_topic uses up to 4 (12-month web + 5-year seasonality), aeo_opportunities adds prefix_budget quick Autocomplete calls + News + Wikipedia per seed. research_brief is the broadest; use depth="deep" only when the extra seasonality/channels/GitHub/Stack Exchange lookups are worth the latency.
- Every source is best-effort. Partial failures appear in errors[] while other evidence is still returned. Hacker News silence and social silence are never negative evidence.
- Tone/sentiment is a small lexicon heuristic, not a trained model. Wikipedia exact-title matches are confirmed; related hits are suggestions. News titles/publishers are for discovery; verify before quoting.

LOCAL MEMORY
- Fresh (uncached) interest, related-query, channel and breakout observations are archived locally; what_changed snapshots are stored at most every 6 hours per seed/geo/timeframe. trend_history and recurring_topics are archive-only (zero network). The archive only sees tool calls, so episode counts are lower bounds. TRENDS_ARCHIVE=0 opts out.
- Use watchlist_add / watchlist_list / watchlist_remove to curate topics and watchlist_digest to refresh and prioritise them.
"#;

const GUIDE_START: &str = include_str!("../docs/guide-start.md");
const GUIDE_METRICS: &str = include_str!("../docs/guide-metrics.md");
const GUIDE_SOURCES: &str = include_str!("../docs/guide-sources.md");
const SKILL_MD: &str = include_str!("../SKILL.md");

#[derive(Clone)]
pub struct TrendsServer {
    service: Service,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl TrendsServer {
    pub fn new(service: Service) -> Self {
        Self {
            service,
            tool_router: Self::tool_router(),
        }
    }

    pub fn service(&self) -> &Service {
        &self.service
    }

    async fn run<F, Fut>(&self, tool: &'static str, f: F) -> Result<Json<Value>, String>
    where
        F: FnOnce(CallCtx) -> Fut,
        Fut: Future<Output = crate::error::Result<Value>>,
    {
        let ctx = CallCtx::new(tool);
        match f(ctx.clone()).await {
            Ok(data) => Ok(Json(finish(&ctx, data))),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Search-interest time series (0-100) for 1-5 keywords with a rich summary per keyword: mean, latest, peak/trough, overall direction, direction_now (recent slope per 30 days), growth_3m/growth_12m, Mann-Kendall trend test, volatility, lifecycle stage + action, level-shift detection and a plain-English insight. Series is downsampled to about 60 points. Values are relative to the peak across the keywords in this request, not search volume. timeframe: now 1-H, now 4-H, now 1-d, now 7-d, today 1-m, today 3-m, today 12-m, today 5-y, all, or "YYYY-MM-DD YYYY-MM-DD". Use today 12-m for lifecycle stages. gprop: "" web, news, youtube, images, froogle (Shopping). Cached 15 min (TRENDS_EXPLORE_TTL).
    #[tool(
        name = "interest_over_time",
        description = "Search-interest time series (0-100) for 1-5 keywords with per-keyword summary: direction, direction_now, growth windows, Mann-Kendall test, lifecycle stage, level shift, warnings and insight. Use today 12-m for lifecycle; relative values, not search volume.",
        annotations(
            title = "Interest over time",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn interest_over_time(
        &self,
        Parameters(args): Parameters<InterestOverTimeArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("interest_over_time", |ctx| async move {
            svc.interest_over_time(&ctx, args).await
        })
        .await
    }

    /// Compare 2-5 keywords on one shared 0-100 scale: relative share, recent share, role (leader / rising_challenger / declining_leader / declining / niche / steady), lifecycle, winner and a recommended target with an explanation. One Google Trends request; cached 15 min.
    #[tool(
        name = "compare_keywords",
        description = "Compare 2-5 keywords on one shared 0-100 scale: relative/recent share, per-keyword role and lifecycle, winner, recommended target and SEO interpretation. Use to pick the strongest angle among finalists.",
        annotations(
            title = "Compare keywords",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn compare_keywords(
        &self,
        Parameters(args): Parameters<CompareKeywordsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("compare_keywords", |ctx| async move {
            svc.compare_keywords(&ctx, args).await
        })
        .await
    }

    /// Top and rising related searches for one keyword, with breakout flags, growth, content angle, title angle, evidence type, question extraction, suspect filtering and title ideas. Top values are relative 0-100 within the list; rising values are growth percentages or Breakout (>5000%, size hidden). Default window today 3-m.
    #[tool(
        name = "related_queries",
        description = "Top and rising Google Trends related searches with growth, breakout flags, angles, questions, suspect filtering and title ideas. Values are relative; validate finalists with interest_over_time.",
        annotations(
            title = "Related queries",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn related_queries(
        &self,
        Parameters(args): Parameters<RelatedQueriesArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("related_queries", |ctx| async move {
            svc.related_queries(&ctx, args).await
        })
        .await
    }

    /// Top and rising Knowledge-Graph topics related to a keyword, with entity mids, types and breakout flags. Google often returns nothing here; if available=false use related_queries instead.
    #[tool(
        name = "related_topics",
        description = "Top and rising Knowledge-Graph topics for a keyword with mids, types and breakout flags. Often empty; fall back to related_queries.",
        annotations(
            title = "Related topics",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn related_topics(
        &self,
        Parameters(args): Parameters<RelatedTopicsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("related_topics", |ctx| async move {
            svc.related_topics(&ctx, args).await
        })
        .await
    }

    /// Where a keyword is searched most. resolution: COUNTRY (geo='' only), REGION (states/provinces inside a non-empty geo), CITY or DMA (geo='US' or '' only). Returns ranked rows with value, share of returned total, and per-keyword values. One Google Trends request.
    #[tool(
        name = "interest_by_region",
        description = "Demand by country (geo=''), region/state (non-empty geo), city or US metro (geo='US' or ''). Ranked rows with share_pct and per-keyword values.",
        annotations(
            title = "Interest by region",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn interest_by_region(
        &self,
        Parameters(args): Parameters<InterestByRegionArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("interest_by_region", |ctx| async move {
            svc.interest_by_region(&ctx, args).await
        })
        .await
    }

    /// Google Trends entity suggestions (title, type, Knowledge-Graph mid) for disambiguating a phrase. A geo sets the lookup language.
    #[tool(
        name = "suggest_keywords",
        description = "Google Trends entity suggestions (title, type, mid) to disambiguate a phrase or find a canonical topic id.",
        annotations(
            title = "Suggest entities",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn suggest_keywords(
        &self,
        Parameters(args): Parameters<SuggestKeywordsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("suggest_keywords", |ctx| async move {
            svc.suggest_keywords(&ctx, args).await
        })
        .await
    }

    /// Real-time trending searches (last ~24h) for a country or US state, with approximate traffic and linked news headlines. topic_filter keeps trends whose title or headlines contain every word given. Feed membership changes hourly; high traffic is not commercial intent.
    #[tool(
        name = "trending_now",
        description = "Realtime Google Trends searches for a country or US state with approximate traffic, linked headlines, topic filtering and suspect flags. Good for newsjacking; verify before acting.",
        annotations(
            title = "Trending now",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn trending_now(
        &self,
        Parameters(args): Parameters<TrendingNowArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "trending_now",
            |ctx| async move { svc.trending_now(&ctx, args).await },
        )
        .await
    }

    /// Browse or search Google Trends category ids (for example "coffee" -> Food & Drink > Coffee & Tea). Pass an id as category to narrow other Trends queries; 0 means all categories.
    #[tool(
        name = "list_categories",
        description = "Browse/search Google Trends category ids and paths to pass as category to other Trends tools.",
        annotations(
            title = "List categories",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn list_categories(
        &self,
        Parameters(args): Parameters<ListCategoriesArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("list_categories", |ctx| async move {
            svc.list_categories(&ctx, args).await
        })
        .await
    }

    /// Five-year seasonality for a keyword: monthly index (average = 100), peak months, trough, seasonal strength (variance explained by month), label, next peak window and a publish-by date (6 weeks before the peak), with insight. Requires at least three full calendar years of non-zero data; otherwise seasonal=null with a reason.
    #[tool(
        name = "seasonality",
        description = "When demand peaks: monthly index from 5 years of weekly data, peak/trough months, seasonal strength, next peak window and publish-by date. One Google Trends request.",
        annotations(
            title = "Seasonality",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn seasonality(
        &self,
        Parameters(args): Parameters<SeasonalityArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "seasonality",
            |ctx| async move { svc.seasonality(&ctx, args).await },
        )
        .await
    }

    /// Compare momentum across Google properties: web, YouTube, News, Images and Shopping. Each channel is a separate 0-100 scale, so compare growth (slope_30d_pct, growth_3m) not means. Returns fastest_channel, momentum (growing / all_declining / no_data), format_hint and insight. Up to 5 Google Trends requests; remaining channels are skipped after a 429.
    #[tool(
        name = "compare_channels",
        description = "Which Google property a topic grows on: web, YouTube, News, Images, Shopping; growth, fastest channel, format hint and insight. Separate scales: compare growth, never means.",
        annotations(
            title = "Compare channels",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn compare_channels(
        &self,
        Parameters(args): Parameters<CompareChannelsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("compare_channels", |ctx| async move {
            svc.compare_channels(&ctx, args).await
        })
        .await
    }

    /// Forecast relative search interest ahead using a damped Holt linear trend with optional month-of-year factors (when at least ~2 years of data exist) and an 80% error band. Output points follow the series cadence; bounded 0-100. Returns recent history, history summary, forecast_direction and a caveat. Needs at least 5 dated points; use today 12-m or today 5-y history.
    #[tool(
        name = "forecast_interest",
        description = "Forecast relative 0-100 interest with damped Holt trend (+ month seasonality when available), 80% band, recent history and caveats. Not search volume.",
        annotations(
            title = "Forecast interest",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn forecast_interest(
        &self,
        Parameters(args): Parameters<ForecastInterestArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("forecast_interest", |ctx| async move {
            svc.forecast_interest(&ctx, args).await
        })
        .await
    }

    /// Long-tail questions people type about a seed, mined from Google Autocomplete with question prefixes localised to the market language (en, pt, es, fr, de, it, pl, nl, tr, id, ru; other locales fall back to English with a language_note). Returns angle, prefixes, realness_score + reasons, weak flag, angle counts and errors. Up to 16 quick Autocomplete calls on their own lane; cached 24h.
    #[tool(
        name = "mine_questions",
        description = "Mine long-tail questions from Google Autocomplete using localised question prefixes. Returns angle, realness score/reasons, weak flags, errors and insight; feeds FAQ/AEO headings.",
        annotations(
            title = "Mine questions",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn mine_questions(
        &self,
        Parameters(args): Parameters<MineQuestionsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("mine_questions", |ctx| async move {
            svc.mine_questions(&ctx, args).await
        })
        .await
    }

    /// One-shot topic discovery for 1-5 seeds. Pulls a trend summary plus top and rising related queries on the same window (default today 12-m), de-duplicates across seeds, filters spam, scores candidates transparently (signal, seed momentum, seed lifecycle, recurrence, intent, long-tail, off-topic penalty), and tags each with type (breakout/rising/evergreen), angle, title_angle, evidence_type and coverage (covered/partial/gap/unknown against optional site_queries). Returns ranked candidates, filtered_out, questions, per-seed reports, errors and insight. 3 Google Trends requests per seed after the first (shared explore bundle; the first seed also opens a session).
    #[tool(
        name = "discover_topics",
        description = "Ranked breakout/rising/evergreen topic candidates for 1-5 seeds with explainable scores, angles, title ideas, questions, site-coverage labels and partial-failure reporting. Start with 1-2 seeds.",
        annotations(
            title = "Discover topics",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn discover_topics(
        &self,
        Parameters(args): Parameters<DiscoverTopicsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("discover_topics", |ctx| async move {
            svc.discover_topics(&ctx, args).await
        })
        .await
    }

    /// AEO opportunity finder for 1-5 seeds. Combines question mining (related queries + localised Autocomplete prefixes), 12-month trend momentum, Google News freshness, Wikipedia authority, site coverage and citability; clusters questions by seed and content angle, scores every cluster 0-100 with a transparent breakdown, and drops fully covered clusters when exclude_covered=true. Up to 4 Google Trends HTTP calls (12-month trend + related queries) + prefix_budget quick Autocomplete calls + 1 News + 1 Wikipedia request per seed. Best with 1 seed; 2 at most.
    #[tool(
        name = "aeo_opportunities",
        description = "Answer-engine opportunity clusters by seed and angle, scored from demand, news freshness, Wikipedia authority, site gap and citability with explainable breakdowns. 1-2 seeds recommended.",
        annotations(
            title = "AEO opportunities",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn aeo_opportunities(
        &self,
        Parameters(args): Parameters<AeoOpportunitiesArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("aeo_opportunities", |ctx| async move {
            svc.aeo_opportunities(&ctx, args).await
        })
        .await
    }

    /// Go/no-go for writing about ONE topic. Evidence: 12-month lifecycle, 5-year seasonality, Google News coverage, Wikipedia attention, Hacker News discussion and optional Bluesky/Lemmy; verdict write_now, schedule (with publish_by), update_existing (site already covers it), watch or skip, plus confidence, headline, reasons, next_step, timing, coverage and an opportunity score with breakdown. A null verdict means the required trend read was unavailable (rate limit/no data) and is NOT a no. Thin data never yields skip. Up to 4 Google Trends HTTP calls (web 12m + seasonality 5y) plus independent best-effort source calls. Channel momentum lives in compare_channels; use validate_topic on finalists, not whole lists.
    #[tool(
        name = "validate_topic",
        description = "Go/no-go for one topic: write_now, schedule (publish_by), update_existing, watch or skip, with confidence, reasons, timing, coverage, opportunity score and multi-source evidence. Null verdict = required trend read unavailable, not a no.",
        annotations(
            title = "Validate a topic",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn validate_topic(
        &self,
        Parameters(args): Parameters<ValidateTopicArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("validate_topic", |ctx| async move {
            svc.validate_topic(&ctx, args).await
        })
        .await
    }

    /// Who is covering a topic in Google News: recent headlines, publisher frequency table, recency histogram and coverage label/insight (heavy/active/light/stale/none). One Google News request, cached 15 min.
    #[tool(
        name = "news_coverage",
        description = "Recent Google News headlines, publishers, coverage recency and a coverage label/insight. Use for who to quote or pitch and whether the angle is already saturated.",
        annotations(
            title = "News coverage",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn news_coverage(
        &self,
        Parameters(args): Parameters<NewsCoverageArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("news_coverage", |ctx| async move {
            svc.news_coverage(&ctx, args).await
        })
        .await
    }

    /// Wikipedia exact-title check plus daily Wikimedia pageviews (7-90 days, ending yesterday UTC) with trend summary, week-over-week change and insight. An exact article is confirmed; a related hit is only a suggestion to verify, not proof of a content gap.
    #[tool(
        name = "wiki_attention",
        description = "Exact-title Wikipedia match + daily pageviews (7-90 days), trend summary, WoW change and insight. Cite exact matches; verify related suggestions.",
        annotations(
            title = "Wikipedia attention",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn wiki_attention(
        &self,
        Parameters(args): Parameters<WikiAttentionArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("wiki_attention", |ctx| async move {
            svc.wiki_attention(&ctx, args).await
        })
        .await
    }

    /// Hacker News story search via Algolia: top stories with points, comments, links and discussion URLs, plus total engagement, discussion level and insight. days=0 searches all time (default 365). Silence on HN is neutral evidence, never negative. Disable with TRENDS_HN=0.
    #[tool(
        name = "hacker_news",
        description = "Hacker News story search via Algolia with points/comments/discussion links, engagement totals and discussion level. Silence is neutral evidence.",
        annotations(
            title = "Hacker News",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn hacker_news(
        &self,
        Parameters(args): Parameters<HackerNewsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "hacker_news",
            |ctx| async move { svc.hacker_news(&ctx, args).await },
        )
        .await
    }

    /// Keyless social listening across Bluesky public search, Lemmy public search (relevance-filtered) and Mastodon public hashtag timelines (Reddit optional via TRENDS_REDDIT=1). Returns per-source cards with top posts, engagement, lexicon tone, errors and a combined digest. Tone is a small heuristic, not a trained model; sources are not representative polls.
    #[tool(
        name = "social_pulse",
        description = "Social listening: Bluesky, Lemmy and Mastodon top posts, engagement, lexicon tone and combined digest, with per-source caveats and partial failures.",
        annotations(
            title = "Social pulse",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn social_pulse(
        &self,
        Parameters(args): Parameters<SocialPulseArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "social_pulse",
            |ctx| async move { svc.social_pulse(&ctx, args).await },
        )
        .await
    }

    /// Developer-ecosystem signals: GitHub repositories sorted by stars, GitHub issues/PRs sorted by reactions, and Stack Exchange questions sorted by votes for a chosen site slug. Returns top items, language/tag summaries, engagement totals, attention rating and insight. GitHub search is rate-limited (optional TRENDS_GITHUB_TOKEN raises it).
    #[tool(
        name = "developer_pulse",
        description = "Developer footprint: top GitHub repos, GitHub issue/PR discussion and Stack Exchange questions with tags, engagement and an attention rating.",
        annotations(
            title = "Developer pulse",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn developer_pulse(
        &self,
        Parameters(args): Parameters<DeveloperPulseArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("developer_pulse", |ctx| async move {
            svc.developer_pulse(&ctx, args).await
        })
        .await
    }

    /// Academic and definition attention: recent arXiv papers (title, authors, date, categories, abstract snippet, PDF link) plus Wikipedia exact-title check and pageviews. arXiv absence is not evidence of no research; attention moves slowly compared with search.
    #[tool(
        name = "research_pulse",
        description = "Recent arXiv papers plus Wikipedia pageviews with an attention rating and insight. Use for evidence-led topics; arXiv is slow-moving and field-specific.",
        annotations(
            title = "Research pulse",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn research_pulse(
        &self,
        Parameters(args): Parameters<ResearchPulseArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("research_pulse", |ctx| async move {
            svc.research_pulse(&ctx, args).await
        })
        .await
    }

    /// Broad cross-source pulse for one topic, in parallel: Google News, Wikipedia, Hacker News, Bluesky, Lemmy, Mastodon, GitHub, Stack Exchange and arXiv (choose any subset with sources). Returns comparable source cards, a summary table, breadth rating, per-source errors and insight. Measures breadth and conversation, not search demand; metrics are not comparable across platforms and are never summed. Follow with validate_topic.
    #[tool(
        name = "cross_source_pulse",
        description = "Parallel cross-source pulse across news, Wikipedia, HN, social, developer and research sources with source cards, summary table, attention ratings, errors and breadth insight.",
        annotations(
            title = "Cross-source pulse",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn cross_source_pulse(
        &self,
        Parameters(args): Parameters<CrossSourcePulseArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("cross_source_pulse", |ctx| async move {
            svc.cross_source_pulse(&ctx, args).await
        })
        .await
    }

    /// One-shot research brief for a topic: discover-style ranked angles, audience questions (related + Autocomplete), Google News, cross-source pulse, a deterministic playbook (working titles, outline, FAQ, evidence checklist) and an executive summary with a recommended move. depth="deep" adds 5-year seasonality, channel momentum and GitHub/Stack Exchange cards. format="markdown" adds a ready-to-read report_markdown field. This brief does not replace validate_topic.
    #[tool(
        name = "research_brief",
        description = "One-shot research brief: ranked angles, questions, news, cross-source pulse, playbook/outline and executive summary; optional markdown report. Deep mode adds seasonality, channels and developer sources.",
        annotations(
            title = "Research brief",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn research_brief(
        &self,
        Parameters(args): Parameters<ResearchBriefArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("research_brief", |ctx| async move {
            svc.research_brief(&ctx, args).await
        })
        .await
    }

    /// What changed for 1-5 seeds since a snapshot at least since_days old: new breakouts, new rising, promoted, cooled, dropped, rank moves, direction flips and lifecycle changes, each with an action. Refreshes current data first when refresh=true (up to 4 Google Trends HTTP calls per seed: related queries on today 3-m + a 12-month trend summary) and compares with a stored baseline; the first run records a baseline and returns first_seen plus a rerun_date. refresh=false is archive-only. Leaving a bounded list is not proof of falling demand.
    #[tool(
        name = "what_changed",
        description = "Week-over-week changes from local snapshots: new breakouts/rising, promoted, cooled, dropped, rank moves, direction flips, lifecycle changes, with actions. First run records a baseline. refresh=false is archive-only.",
        annotations(
            title = "What changed",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn what_changed(
        &self,
        Parameters(args): Parameters<WhatChangedArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "what_changed",
            |ctx| async move { svc.what_changed(&ctx, args).await },
        )
        .await
    }

    /// Local archive of what the tools have seen about a keyword (as a seed or as a related query/breakout under other seeds): first/last seen, observation kinds, breakout episodes (>=3 = recurring), direction timeline, lifecycle now, related evidence and seen-under seeds. Archive-only: zero network requests.
    #[tool(
        name = "trend_history",
        description = "Local archive history for a keyword: observations, breakout episodes, direction timeline, lifecycle now, seeds it appeared under. Zero network requests.",
        annotations(
            title = "Trend history",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn trend_history(
        &self,
        Parameters(args): Parameters<TrendHistoryArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "trend_history",
            |ctx| async move { svc.trend_history(&ctx, args) },
        )
        .await
    }

    /// Topics with repeated breakout episodes in the local archive within the last days: each with episode count, first/last breakout, seeds, episode list and action (one durable page refreshed at each spike). min_episodes 2-10 (default 3). Archive-only: zero network requests; counts are lower bounds.
    #[tool(
        name = "recurring_topics",
        description = "Topics that broke out repeatedly in the local archive, with episode counts, seeds, dates and a durable-page action. Zero network requests.",
        annotations(
            title = "Recurring topics",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn recurring_topics(
        &self,
        Parameters(args): Parameters<RecurringTopicsArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("recurring_topics", |ctx| async move {
            svc.recurring_topics(&ctx, args)
        })
        .await
    }

    /// Add a topic to the local watchlist (or update its geo/notes if already watched). Use watchlist_digest to refresh all watched topics and surface high/medium/low priority changes.
    #[tool(
        name = "watchlist_add",
        description = "Add or update a watched topic in the local SQLite watchlist. Local write only; pair with watchlist_digest.",
        annotations(
            title = "Add to watchlist",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn watchlist_add(
        &self,
        Parameters(args): Parameters<WatchlistAddArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "watchlist_add",
            |ctx| async move { svc.watchlist_add(&ctx, args) },
        )
        .await
    }

    /// Remove a watched topic from the local watchlist by topic (case/punctuation insensitive) or numeric id.
    #[tool(
        name = "watchlist_remove",
        description = "Remove one watched topic from the local watchlist by topic or id. Local write only.",
        annotations(
            title = "Remove from watchlist",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn watchlist_remove(
        &self,
        Parameters(args): Parameters<WatchlistRemoveArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("watchlist_remove", |ctx| async move {
            svc.watchlist_remove(&ctx, args)
        })
        .await
    }

    /// List all watched topics with geo, notes, id and creation time. Local read only.
    #[tool(
        name = "watchlist_list",
        description = "List watched topics with ids, geo and notes. Local read only.",
        annotations(
            title = "List watchlist",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn watchlist_list(
        &self,
        Parameters(_args): Parameters<EmptyArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("watchlist_list", |ctx| async move { svc.watchlist_list(&ctx) })
            .await
    }

    /// Refresh every watched topic (up to limit) and prioritise changes: high = new breakout/promotion or improving trend, medium = new rising or cooling signals to review, low = quiet/baseline. Each item uses what_changed's snapshot logic (up to 4 Google Trends HTTP calls when refresh=true; snapshots are gap-limited to once per 6 hours). Items are sorted high -> low with an explanation for each priority.
    #[tool(
        name = "watchlist_digest",
        description = "Refresh the watchlist and sort topics into high/medium/low priority changes with reasons, counts and full per-topic reports. Start with a small watchlist.",
        annotations(
            title = "Watchlist digest",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub async fn watchlist_digest(
        &self,
        Parameters(args): Parameters<WatchlistDigestArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("watchlist_digest", |ctx| async move {
            svc.watchlist_digest(&ctx, args).await
        })
        .await
    }

    /// Server status without network requests: version, per-source health (live/error/idle, last error, counters), per-lane rate spacing and 429 cooldowns, cache stats, archive stats, watchlist size, runtime counters, effective settings and known Google source shifts.
    #[tool(
        name = "trends_status",
        description = "Local status: source health, lane cooldowns, cache and archive stats, watchlist count, settings and known source shifts. Zero network requests.",
        annotations(
            title = "Trends status",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn trends_status(
        &self,
        Parameters(_args): Parameters<EmptyArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run(
            "trends_status",
            |ctx| async move { svc.trends_status(&ctx).await },
        )
        .await
    }

    /// Clear cached payloads (expired entries only by default; expired_only=false wipes all cached payloads). Never touches the observation archive, snapshots or watchlist.
    #[tool(
        name = "cache_clear",
        description = "Remove expired cache entries (default) or all cached payloads. Archive, snapshots and watchlist are preserved. Local write only.",
        annotations(
            title = "Clear cache",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn cache_clear(
        &self,
        Parameters(args): Parameters<CacheClearArgs>,
    ) -> Result<Json<Value>, String> {
        let svc = self.service.clone();
        self.run("cache_clear", |ctx| async move { svc.cache_clear(&ctx, args) })
            .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for TrendsServer {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .enable_prompts()
            .build();
        // Prompts and resources are static; list-changed is not advertised.
        capabilities.prompts = Some(Default::default());
        capabilities.resources = Some(Default::default());
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new("trends-mcp", APP_VERSION)
                    .with_title("trends-mcp")
                    .with_description(
                        "Keyless, local-first trend intelligence and content research across 11 sources",
                    )
                    .with_website_url(REPO_URL),
            )
            .with_instructions(INSTRUCTIONS)
    }

    fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListResourcesResult, McpError>> + Send + '_ {
        std::future::ready(Ok(ListResourcesResult::with_all_items(vec![
            Resource::new("trends://guide/start", "guide-start")
                .with_title("Start here: workflow and tool selection")
                .with_description("Which tool to call, in what order, and how to read the envelope.")
                .with_mime_type("text/markdown"),
            Resource::new("trends://guide/metrics", "guide-metrics")
                .with_title("Metrics, scoring and caveats")
                .with_description("Relative interest, direction vs direction_now, lifecycle, seasonality, forecast, scores and artifact flags.")
                .with_mime_type("text/markdown"),
            Resource::new("trends://guide/sources", "guide-sources")
                .with_title("Data sources and reliability")
                .with_description("What each of the 11 sources covers, rate limits, cooldowns and best-effort caveats.")
                .with_mime_type("text/markdown"),
            Resource::new("trends://guide/skill", "agent-skill")
                .with_title("Agent skill (SKILL.md)")
                .with_description("Ready-made operating playbook for coding/content agents.")
                .with_mime_type("text/markdown"),
            Resource::new("trends://status", "status")
                .with_title("Live server status")
                .with_description("Source health, lane cooldowns, cache and archive stats (no network requests).")
                .with_mime_type("application/json"),
        ])))
    }

    fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ReadResourceResponse, McpError>> + Send + '_ {
        let uri = request.uri.clone();
        async move {
            let (text, mime) = match uri.as_str() {
                "trends://guide/start" => (GUIDE_START.to_string(), "text/markdown"),
                "trends://guide/metrics" => (GUIDE_METRICS.to_string(), "text/markdown"),
                "trends://guide/sources" => (GUIDE_SOURCES.to_string(), "text/markdown"),
                "trends://guide/skill" => (SKILL_MD.to_string(), "text/markdown"),
                "trends://status" => {
                    let ctx = CallCtx::new("status_resource");
                    let value = self
                        .service
                        .trends_status(&ctx)
                        .await
                        .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                    (
                        serde_json::to_string_pretty(&finish(&ctx, value)).unwrap_or_default(),
                        "application/json",
                    )
                }
                other => {
                    return Err(McpError::invalid_params(
                        format!(
                            "unknown resource: {other}. Available: trends://guide/start, trends://guide/metrics, trends://guide/sources, trends://guide/skill, trends://status"
                        ),
                        None,
                    ));
                }
            };
            let result =
                ReadResourceResult::new(vec![ResourceContents::text(text, uri).with_mime_type(mime)]);
            Ok(result.into())
        }
    }

    fn list_prompts(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListPromptsResult, McpError>> + Send + '_ {
        let prompts = vec![
            Prompt::new(
                "blog_ideas_from_trends",
                Some("Guided workflow: turn trends into a prioritised set of blog post ideas."),
                Some(vec![
                    PromptArgument::new("topic")
                        .with_description("Topic or niche")
                        .with_required(true),
                    PromptArgument::new("audience")
                        .with_description("Who the posts are for (default: general readers)"),
                    PromptArgument::new("geo").with_description("Market geo, e.g. US, BR, DE"),
                    PromptArgument::new("site_queries")
                        .with_description("Optional comma-separated queries the site already ranks for"),
                ]),
            ),
            Prompt::new(
                "content_brief",
                Some(
                    "Full content brief: titles, H2 outline, FAQ, regions, evidence checklist and publishers.",
                ),
                Some(vec![
                    PromptArgument::new("topic")
                        .with_description("Topic to brief")
                        .with_required(true),
                    PromptArgument::new("audience").with_description("Target reader"),
                    PromptArgument::new("geo").with_description("Market geo"),
                    PromptArgument::new("site_queries")
                        .with_description("Optional comma-separated queries the site already covers"),
                ]),
            ),
            Prompt::new(
                "answer_brief",
                Some(
                    "Citable answer brief for one question: direct answer, statistic, quote, sources, FAQ and schema.",
                ),
                Some(vec![
                    PromptArgument::new("question")
                        .with_description("The question answer engines should cite")
                        .with_required(true),
                    PromptArgument::new("geo").with_description("Market geo"),
                ]),
            ),
            Prompt::new(
                "weekly_review",
                Some(
                    "Weekly content meeting: what changed, what is seasonal, which format, what to publish/refresh/retire.",
                ),
                Some(vec![
                    PromptArgument::new("seeds")
                        .with_description("Comma-separated seed keywords")
                        .with_required(true),
                    PromptArgument::new("geo").with_description("Market geo"),
                    PromptArgument::new("site_queries")
                        .with_description("Optional comma-separated queries the site covers"),
                ]),
            ),
            Prompt::new(
                "trend_jacking_brief",
                Some(
                    "Realtime newsjacking brief from trending_now: only the trends that fit your beat, with a 30-minute plan.",
                ),
                Some(vec![
                    PromptArgument::new("geo").with_description("Country or US state code (default US)"),
                    PromptArgument::new("topic_filter")
                        .with_description("Words every chosen trend/headline must contain"),
                    PromptArgument::new("beat").with_description("Your site's beat or audience"),
                ]),
            ),
            Prompt::new(
                "research_to_post",
                Some(
                    "End-to-end: research_brief -> pick one angle -> validate_topic -> draft brief with an evidence checklist.",
                ),
                Some(vec![
                    PromptArgument::new("topic")
                        .with_description("Topic to research")
                        .with_required(true),
                    PromptArgument::new("geo").with_description("Market geo"),
                    PromptArgument::new("audience").with_description("Target reader"),
                ]),
            ),
        ];
        std::future::ready(Ok(ListPromptsResult::with_all_items(prompts)))
    }

    fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<GetPromptResponse, McpError>> + Send + '_ {
        let args = request.arguments.unwrap_or_default();
        let name = request.name;
        async move {
            let get = |key: &str| -> Option<String> {
                args.get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            };
            let required = |key: &str| -> Result<String, McpError> {
                get(key).ok_or_else(|| {
                    McpError::invalid_params(format!("missing required prompt argument: {key}"), None)
                })
            };
            let (description, text) = match name.as_str() {
                "blog_ideas_from_trends" => {
                    let topic = required("topic")?;
                    let audience = get("audience").unwrap_or_else(|| "general readers".into());
                    let geo = get("geo").unwrap_or_default();
                    let site = get("site_queries");
                    let site_line = site.map(|s| format!("site_queries=[{}]", quote_list(&s))).unwrap_or_else(|| "site_queries=[] unless the user provides their Search Console queries or page titles".into());
                    let text = format!(
                        "You are a content strategist. Goal: propose 8-12 prioritised blog post ideas about \"{topic}\" for {audience} in market {}.\n\nSteps (few, targeted calls; cached results are free):\n1. Call discover_topics(seed_keywords=[1 natural seed from the topic], geo=\"{geo}\", timeframe=\"today 12-m\", {site_line}). Rising/breakout items have no size: inspect questions, filtered_out, errors and each candidate's score_breakdown.\n2. Call mine_questions(seed=<strongest seed>, geo=\"{geo}\", limit=20) for FAQ/AEO questions.\n3. Shortlist finalists with compare_keywords(keywords=[3-5 terms], timeframe=\"today 12-m\", geo=\"{geo}\") and quote its winner/rows.\n4. Call validate_topic on the one or two ideas you would write first (geo=\"{geo}\", plus site_queries if available). Follow its verdict: write_now, schedule (quote publish_by), update_existing, watch or skip. If verdict is null, report verdict_reason and do not guess.\n5. Optional: aeo_opportunities(seeds=[1-2], geo=\"{geo}\", {site_line}) for answer-engine gaps; news_coverage for publishers to quote; compare_channels for format.\n\nOutput for each idea: working title, angle, target keyword, 2-3 questions it must answer, the signal that earned it a place (quote numbers/insight), publish timing, and a one-line rationale. Rank by opportunity. State explicitly what data was unavailable. Never invent statistics.",
                        if geo.is_empty() { "worldwide" } else { &geo }
                    );
                    ("Blog ideas from trends", text)
                }
                "content_brief" => {
                    let topic = required("topic")?;
                    let audience = get("audience").unwrap_or_else(|| "general readers".into());
                    let geo = get("geo").unwrap_or_default();
                    let site = get("site_queries");
                    let site_line = site
                        .map(|s| format!("site_queries=[{}]", quote_list(&s)))
                        .unwrap_or_else(|| {
                            "site_queries=[] (ask for Search Console queries or page titles if available)"
                                .into()
                        });
                    let resolution = if geo.is_empty() { "COUNTRY" } else { "REGION" };
                    let text = format!(
                        "You are a content strategist preparing a full brief on \"{topic}\" for {audience} (market: {}).\n\nResearch, in this order:\n1. discover_topics(seed_keywords=[1-2 seeds from the topic], geo=\"{geo}\", timeframe=\"today 12-m\", {site_line}) -> H2 candidates and questions.\n2. mine_questions(seed=<strongest seed>, geo=\"{geo}\", limit=20) -> FAQ candidates.\n3. interest_by_region([<strongest seed>], geo=\"{geo}\", resolution=\"{resolution}\") -> where demand lives.\n4. news_coverage(topic=<strongest seed>, geo=\"{}\") -> publishers to quote/pitch, recency.\n5. wiki_attention(topic=<strongest seed>, lang=<market language>) -> exact article to cite or verified gap.\n6. compare_keywords for 2-3 headline terms, then validate_topic on the headline term. Use its verdict and publish_by date; if null, say why.\n7. Optional: cross_source_pulse(topic=<term>, geo=\"{geo}\") for breadth and social tone; compare_channels for format.\n\nOutput:\n- 3 title options (angle, target keyword).\n- H2 outline (6-10 sections) built from ranked topics, ordered breakout > rising > evergreen, each with the question it answers.\n- FAQ block: 5-8 mined questions with one-sentence draft answers.\n- Evidence checklist per angle (how-to: steps + tested numbers; comparison: table + hands-on verdict; definition: cited definition; news: dated primary sources).\n- Target regions and language.\n- Publishers/outlets to quote or pitch.\n- Publish timing from the verdict and what data was unavailable.",
                        if geo.is_empty() { "worldwide" } else { &geo },
                        if geo.is_empty() { "US" } else { &geo }
                    );
                    ("Full content brief", text)
                }
                "answer_brief" => {
                    let question = required("question")?;
                    let geo = get("geo").unwrap_or_default();
                    let text = format!(
                        "You are writing the answer that answer engines will cite for: \"{question}\" (market: {}).\n\nResearch (reuse results; do not repeat cached calls):\n1. mine_questions(seed=<2-3 word core topic>, geo=\"{geo}\", limit=15) -> confirm phrasing and 3 FAQ follow-ups.\n2. news_coverage(topic=<core topic>, geo=\"{}\") -> one dated headline + publisher to quote and who already covers it.\n3. wiki_attention(topic=<core topic>, lang=<market language>) -> cite an exact-title article as definition anchor; if only a related hit, verify it or treat as a possible gap.\n4. interest_over_time([<core topic>], timeframe=\"today 12-m\", geo=\"{geo}\") -> use summary.insight for a trend statement; use validate_topic if the user needs a publish decision.\n\nWrite, in this order:\n- Direct answer: 40-60 words; the first sentence answers the question outright.\n- Evidence block chosen for the detected angle (how-to: steps + result + time/cost; comparison: table + verdict; definition: cited definition + example; verdict: yes/no + conditions; news: dated primary sources).\n- One statistic with source and date.\n- One quotation with attribution (expert, publisher or paper author). Never invent quotes or numbers: if research returned none, say what to look up.\n- Sources to cite (3-5), linked.\n- FAQ: 3 follow-ups from mine_questions, each answered in 1-2 sentences.\n- Schema: FAQPage JSON-LD fields (and HowTo if there are steps).\n\nPlain, fluent language; no keyword stuffing. Include a last-updated line.",
                        if geo.is_empty() { "worldwide" } else { &geo },
                        if geo.is_empty() { "US" } else { &geo }
                    );
                    ("Answer-engine answer brief", text)
                }
                "weekly_review" => {
                    let seeds_raw = required("seeds")?;
                    let seeds = quote_list(&seeds_raw);
                    let geo = get("geo").unwrap_or_default();
                    let site = get("site_queries");
                    let site_line = site
                        .map(|s| format!("site_queries=[{}]", quote_list(&s)))
                        .unwrap_or_else(|| {
                            "site_queries=[] (ask for Search Console queries or page titles if available)"
                                .into()
                        });
                    let text = format!(
                        "You are running the weekly content review for seeds [{seeds}] (market: {}).\n\nResearch in this order; if a call is rate-limited, report it and continue with archive-only tools:\n1. what_changed(seeds=[{seeds}], geo=\"{geo}\", since_days=7, refresh=true). Read new_breakouts/promoted (high priority), new_rising (consider), cooled/dropped (review prompts, never proof of falling demand), direction_flip and lifecycle_change. If a seed has first_run=true, treat first_seen as current state, not as changes, and quote rerun_date. Quote baseline_note when the snapshot is older than a week.\n2. For every dropped/cooled item you intend to retire, call interest_over_time([item], timeframe=\"today 12-m\", geo=\"{geo}\") and retire only if direction_now is falling and no seasonal explanation applies; otherwise refresh. If level_shift is flagged likely_artifact, judge the curve after the step.\n3. seasonality(keyword=<item>, geo=\"{geo}\") for rising candidates that look evergreen or recurring; use publish_by from it.\n4. compare_channels(keyword=<top item>, geo=\"{geo}\") for up to 3 items; use format_hint only when momentum is growing; all_declining is a refresh signal.\n5. aeo_opportunities(seeds=[{seeds}], geo=\"{geo}\", {site_line}) for question clusters and gaps.\n6. recurring_topics(geo=\"{geo}\", days=90) (free) for durable pages; optional trend_history for familiar items. If the user has a watchlist, watchlist_digest(geo=\"...\") is the faster path.\n\nOutput four sections: PUBLISH NOW (new breakouts/rising inside their window), PLAN FOR <date> (seasonal with publish_by), REFRESH (covered/partial clusters, cooled links on topics the site already ranks for), RETIRE (only items confirmed falling in step 2). For each: working title, target keyword, format, evidence type, the signal (quote the tool's words/numbers), and date. Say what the archive could not answer yet instead of guessing.",
                        if geo.is_empty() { "worldwide" } else { &geo }
                    );
                    ("Weekly content review", text)
                }
                "trend_jacking_brief" => {
                    let geo = get("geo").unwrap_or_else(|| "US".into());
                    let topic_filter = get("topic_filter").unwrap_or_default();
                    let beat = get("beat").unwrap_or_else(|| "the site's audience".into());
                    let text = format!(
                        "You are a news editor producing a 30-minute newsjacking brief for {beat}.\n\nResearch:\n1. trending_now(geo=\"{geo}\", max_articles=3, limit=25, topic_filter=\"{topic_filter}\") -> realtime trends with linked headlines. Ignore suspect items; keep only trends where a credible headline exists and the angle fits the beat.\n2. For the best 1-2 fits, run news_coverage(topic=<trend>, geo=\"{geo}\") to see saturation and who to quote, and wiki_attention(topic=<core entity>, lang=<market language>) for definition anchors.\n3. If there is a durable topic underneath, run validate_topic(topic=<term>, geo=\"{geo}\") to separate a one-day spike from a real trend.\n\nOutput: a ranked shortlist (max 5) with trend title, approximate traffic label, why it fits the beat, the sharpest verified angle, primary sources/links, who to quote, what NOT to claim yet, and a 30-minute production plan (headline, 5 H2s, 3 FAQs, one original data point to add, distribution). Separate FADE (likely gone in 24h) from LASTING (worth a durable page). Never invent facts or quotes; if coverage is thin, say so.",
                    );
                    ("Trend-jacking brief from trending now", text)
                }
                "research_to_post" => {
                    let topic = required("topic")?;
                    let geo = get("geo").unwrap_or_default();
                    let audience = get("audience").unwrap_or_else(|| "general readers".into());
                    let text = format!(
                        "You are a research editor turning evidence into a publishable brief on \"{topic}\" for {audience} (market: {}).\n\nSteps:\n1. research_brief(topic=\"{topic}\", audience=\"{audience}\", geo=\"{geo}\", format=\"markdown\", depth=\"standard\"). Read executive_summary, recommendation, angles, questions, news, cross_source and errors. If the top angle is missing or the trend read failed, retry once after any rate-limit delay; if still unavailable, report what is missing and stop.\n2. Pick ONE angle you can make better than what exists (check cross_source and news saturation). Do not write ten thin posts.\n3. validate_topic(topic=<top angle>, geo=\"{geo}\") for the go/no-go. If verdict is publish-now (write_now) or schedule, follow timing. If update_existing, plan a refresh instead. If watch/skip/null, report why; do not force a post.\n4. Use research_brief(..., depth=\"deep\") only if seasonality/channel momentum or developer/research sources will change the decision; it costs extra Google Trends and source requests.\n\nDeliver: chosen angle + why, go/no-go verdict quoted, final title options, H2 outline, FAQ, evidence checklist with every statistic/quote that must be sourced, internal-link ideas, a refresh trigger/date, and what data was unavailable. Never invent statistics, sources or quotes; any claim not supported by the tool output must be marked [NEED SOURCE].",
                        if geo.is_empty() { "worldwide" } else { &geo }
                    );
                    ("Research-to-post workflow", text)
                }
                other => {
                    return Err(McpError::invalid_params(
                        format!(
                            "unknown prompt: {other}. Available: blog_ideas_from_trends, content_brief, answer_brief, weekly_review, trend_jacking_brief, research_to_post"
                        ),
                        None,
                    ));
                }
            };
            let result = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
                .with_description(description);
            Ok(result.into())
        }
    }
}

fn quote_list(raw: &str) -> String {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("\"{}\"", s.replace('"', "'")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Convenience JSON for tooling that wants to inspect the registered tools without a client.
pub fn tool_catalog(server: &TrendsServer) -> Vec<Value> {
    server
        .tool_router
        .list_all()
        .into_iter()
        .map(|t| {
            json!({
                "name": t.name.to_string(),
                "title": t.annotations.as_ref().and_then(|a| a.title.clone()),
                "description": t.description.clone().map(|d| d.to_string()),
                "read_only": t.annotations.as_ref().and_then(|a| a.read_only_hint),
                "open_world": t.annotations.as_ref().and_then(|a| a.open_world_hint),
                "input_schema": t.input_schema,
            })
        })
        .collect()
}
