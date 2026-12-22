//! Cross-source tools: Google News, Wikipedia, Hacker News, social listening,
//! developer and research ecosystems, a combined pulse and the one-shot brief.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::{
    Service, clean_geo, clean_keyword, clean_limit, clean_site_queries, error_json, hn_digest,
    is_rate_limited, news_digest, social_digest, stage_error, wiki_digest,
};
use crate::engine::CallCtx;
use crate::error::{AppError, Result};
use crate::params::*;
use crate::sources::social::{SocialPost, SocialWindow};
use crate::sources::wikipedia;
use crate::sources::{autocomplete, developer, google_news, hackernews, research};
use crate::text::{classify_angle_localized, fold, is_question, normalize_query, title_case, truncate_chars};
use crate::util::now_unix;

const SOCIAL_NOTE: &str = "Social sources are best-effort and keyless. Bluesky uses public top-sorted search; Lemmy results are relevance-filtered locally; Mastodon reads a public hashtag timeline (multi-word topics use the first content word as the tag). Engagement weights are source-specific heuristics, not comparable across platforms.";

fn source_note(source: &str) -> &'static str {
    match source {
        "bluesky" => {
            "Bluesky public search sorted by top; engagement = likes + 2×reposts + 2×replies + quotes."
        }
        "lemmy" => {
            "Lemmy public post search sorted by top for the window, relevance-filtered; engagement = score + 2×comments."
        }
        "mastodon" => "Mastodon public hashtag timeline; engagement = favourites + 3×reblogs + 2×replies.",
        "reddit" => {
            "Optional Reddit public search (TRENDS_REDDIT=1); Reddit blocks many unauthenticated IPs."
        }
        "github" => {
            "GitHub REST search: repositories sorted by stars, issues sorted by reactions. Unauthenticated limit is 10 searches/min (30 with TRENDS_GITHUB_TOKEN)."
        }
        "stack_exchange" => "Stack Exchange advanced search sorted by votes; engagement = score + 3×answers.",
        "arxiv" => "arXiv Atom API, newest matching submissions; no citation counts.",
        "hacker_news" => "Hacker News via Algolia; engagement = points + 2×comments.",
        "google_news" => "Google News RSS edition search; recency buckets are computed from pubDate.",
        "wikipedia" => "Wikipedia search + Wikimedia daily pageviews (ends yesterday UTC).",
        _ => "",
    }
}

impl Service {
    // ------------------------------------------------------------ Google News

    pub async fn news_coverage(&self, ctx: &CallCtx, args: NewsCoverageArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let geo = clean_geo(&args.geo)?;
        let geo = if geo.is_empty() { "US".to_string() } else { geo };
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit") as usize;
        let articles = google_news::search(&self.engine, ctx, &topic, &geo).await?;
        let digest = news_digest(&articles, now_unix());
        let total = digest["articles"].as_u64().unwrap_or(0);
        let listed: Vec<Value> = articles
            .iter()
            .take(limit)
            .map(|a| {
                json!({
                    "title": a.title, "publisher": a.publisher, "url": a.url, "published": a.published,
                })
            })
            .collect();
        let coverage_insight = digest["coverage_insight"].clone();
        let mut out = digest;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("topic".into(), json!(topic));
            obj.insert("geo".into(), json!(geo));
            obj.insert("articles_total".into(), json!(total));
            obj.insert("articles_returned".into(), json!(listed.len()));
            obj.insert("articles".into(), json!(listed));
            obj.insert("needs_limit_more".into(), json!(total > limit as u64));
            obj.insert("insight".into(), coverage_insight);
            obj.insert("reason".into(), json!(if total == 0 { Some(format!("No Google News articles matched \"{topic}\" in the {geo} edition. Try a shorter query or a different geo.")) } else { None }));
            obj.insert("source_note".into(), json!(source_note("google_news")));
        }
        Ok(out)
    }

    // ------------------------------------------------------------ Wikipedia

    pub async fn wiki_attention(&self, ctx: &CallCtx, args: WikiAttentionArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let lang = args.lang.trim().to_ascii_lowercase();
        if lang.is_empty() {
            return Err(AppError::validation(
                "lang must be a Wikipedia edition code such as 'en' or 'pt'",
            ));
        }
        let days = clean_limit(ctx, args.days, 7, 90, "days");
        let (search, views) = wikipedia::attention(&self.engine, ctx, &topic, &lang, days).await?;
        let mut digest = wiki_digest(&search, &views);
        let trend_insight = digest
            .pointer("/pageviews/trend/insight")
            .and_then(Value::as_str)
            .unwrap_or("no trend summary")
            .to_string();
        let insight = if !search.found {
            format!(
                "No {lang}.wikipedia article matched \"{topic}\". That is a possible content gap, but verify with the exact search term before claiming it; a related suggestion is not proof."
            )
        } else if search.exact {
            match views.total_views {
                0 => format!(
                    "Exact-title article \"{}\" exists but has no pageview data for this window; cite it as a definition anchor.",
                    search.title.clone().unwrap_or_default()
                ),
                _ => format!(
                    "Exact-title article \"{}\" exists ({} views in the last {} days; {}). Cite it as a definition anchor.",
                    search.title.clone().unwrap_or_default(),
                    views.total_views,
                    days,
                    trend_insight
                ),
            }
        } else {
            format!(
                "No exact-title article. The closest hit is \"{}\" ({} views in {} days): treat it as a related suggestion to verify, not confirmed coverage.",
                search.title.clone().unwrap_or_default(),
                views.total_views,
                days
            )
        };
        if let Some(obj) = digest.as_object_mut() {
            obj.insert("topic".into(), json!(topic));
            obj.insert("requested_lang".into(), json!(lang));
            obj.insert("days".into(), json!(days));
            obj.insert("insight".into(), json!(insight));
            obj.insert("source_note".into(), json!(source_note("wikipedia")));
        }
        Ok(digest)
    }

    // ------------------------------------------------------------ Hacker News

    pub async fn hacker_news(&self, ctx: &CallCtx, args: HackerNewsArgs) -> Result<Value> {
        let query = clean_keyword(&args.query, "query")?;
        if !self.settings().hn_enabled {
            return Err(AppError::validation(
                "Hacker News lookups are disabled (TRENDS_HN=0)",
            ));
        }
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit") as usize;
        let days = if args.days == 0 {
            None
        } else {
            Some(clean_limit(ctx, args.days, 1, 365, "days"))
        };
        let stories = hackernews::stories(&self.engine, ctx, &query, days, limit as u32).await?;
        let digest = hn_digest(&stories);
        let list: Vec<Value> = stories.iter().map(|s| json!({
            "title": s.title, "url": s.url, "discussion_url": s.discussion_url, "points": s.points,
            "comments": s.comments, "author": s.author, "created_at": s.created_at, "engagement": s.engagement,
        })).collect();
        let mut out = digest;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("query".into(), json!(query));
            obj.insert(
                "days".into(),
                json!(if args.days == 0 { Value::Null } else { json!(days) }),
            );
            obj.insert("returned".into(), json!(list.len()));
            obj.insert("stories".into(), json!(list));
            obj.insert("reason".into(), json!(if stories.is_empty() { Some("No matching Hacker News stories in this window; silence is a neutral signal, not a negative one.") } else { None }));
            obj.insert("source_note".into(), json!(source_note("hacker_news")));
        }
        Ok(out)
    }

    // ------------------------------------------------------------ Social pulse

    pub async fn social_pulse(&self, ctx: &CallCtx, args: SocialPulseArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let window = SocialWindow::parse(&args.window)?;
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit");
        let allowed = ["bluesky", "lemmy", "mastodon", "reddit"];
        let selected: Vec<String> = match &args.sources {
            Some(list) if !list.is_empty() => {
                let mut out = Vec::new();
                for s in list {
                    let l = s.trim().to_ascii_lowercase();
                    if !allowed.contains(&l.as_str()) {
                        return Err(AppError::validation(format!(
                            "unknown social source {s:?}; allowed: bluesky, lemmy, mastodon, reddit"
                        )));
                    }
                    if !out.contains(&l) {
                        out.push(l);
                    }
                }
                out
            }
            _ => vec!["bluesky".into(), "lemmy".into(), "mastodon".into()],
        };
        let mut cards = serde_json::Map::new();
        let mut all_posts: Vec<SocialPost> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut handles = Vec::new();
        for source in selected {
            let engine = self.engine.clone();
            let c = ctx.clone();
            let t = topic.clone();
            let h = tokio::spawn(async move {
                let res = match source.as_str() {
                    "bluesky" => crate::sources::social::bluesky(&engine, &c, &t, limit).await,
                    "lemmy" => crate::sources::social::lemmy(&engine, &c, &t, window, limit).await,
                    "mastodon" => crate::sources::social::mastodon(&engine, &c, &t, limit).await,
                    "reddit" => crate::sources::social::reddit(&engine, &c, &t, window, limit).await,
                    _ => Err(AppError::validation("unknown source")),
                };
                (source, res)
            });
            handles.push(h);
        }
        let mut active_sources = 0usize;
        for h in handles {
            match h.await {
                Ok((source, Ok(posts))) => {
                    active_sources += 1;
                    let digest = social_digest(&posts);
                    let mut card = digest.clone();
                    if let Some(obj) = card.as_object_mut() {
                        obj.insert("status".into(), json!("ok"));
                        obj.insert("source".into(), json!(source));
                        obj.insert("source_note".into(), json!(source_note(&source)));
                        if let Some(arr) = obj.get_mut("top_posts").and_then(Value::as_array_mut) {
                            arr.truncate(limit as usize);
                        }
                    }
                    cards.insert(source.clone(), card);
                    all_posts.extend(posts);
                }
                Ok((source, Err(e))) => {
                    let err = stage_error(&source, None, &e);
                    errors.push(err.clone());
                    cards.insert(
                        source.clone(),
                        json!({"status": "error", "source": source, "error": err, "posts": 0}),
                    );
                }
                Err(join_err) => {
                    errors.push(json!({"stage": "task", "error": join_err.to_string()}));
                }
            }
        }
        all_posts.sort_by_key(|b| std::cmp::Reverse(b.engagement));
        let combined = social_digest(&all_posts);
        let status_counts = crate::service::count_by(
            &cards
                .iter()
                .map(|(name, card)| {
                    (
                        name.clone(),
                        card["status"].as_str().unwrap_or("unknown").to_string(),
                    )
                })
                .collect::<Vec<_>>(),
            |(_, st)| Some(st.clone()),
        );
        let insight = if all_posts.is_empty() && errors.is_empty() {
            format!(
                "No posts were found for \"{topic}\" across {} social source(s). That can mean a niche topic, a small instance, or hashtag mismatch; it is not proof of low interest.",
                cards.len()
            )
        } else if all_posts.is_empty() {
            format!(
                "No social posts were returned; {} source(s) errored. Check errors before drawing conclusions.",
                errors.len()
            )
        } else {
            format!(
                "{} posts from {} source(s); combined engagement {} with {} tone. Use top posts as voice-of-customer language and quote leads, not as a representative poll.",
                all_posts.len(),
                active_sources,
                combined["total_engagement"],
                combined["tone"].as_str().unwrap_or("mixed/neutral")
            )
        };
        Ok(json!({
            "topic": topic, "window": window_key(window), "requested_sources": cards.keys().cloned().collect::<Vec<_>>(),
            "sources": cards, "status_counts": status_counts,
            "total_posts": all_posts.len(), "total_engagement": combined["total_engagement"],
            "combined_tone": combined["tone"], "combined_tone_score": combined["tone_score"],
            "combined_top_posts": combined["top_posts"],
            "errors": errors, "insight": insight, "source_note": SOCIAL_NOTE,
        }))
    }

    // ------------------------------------------------------------ Developer pulse

    pub async fn developer_pulse(&self, ctx: &CallCtx, args: DeveloperPulseArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let stack_site = args.stack_site.trim().to_ascii_lowercase();
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit");
        let include_issues = args.include_github_issues;
        let (repos_res, issues_res, stack_res) = tokio::join!(
            developer::github_repos(&self.engine, ctx, &topic, limit),
            async {
                if include_issues {
                    developer::github_issues(&self.engine, ctx, &topic, limit).await
                } else {
                    Ok(developer::IssueSearch {
                        total_count: 0,
                        incomplete_results: false,
                        items: Vec::new(),
                    })
                }
            },
            developer::stackexchange(&self.engine, ctx, &topic, &stack_site, limit),
        );
        let mut errors: Vec<Value> = Vec::new();
        let mut succeeded = 0usize;

        let repos = match repos_res {
            Ok(r) => {
                succeeded += 1;
                let total_stars: u64 = r.items.iter().map(|x| x.stars).sum();
                let mut langs: HashMap<String, usize> = HashMap::new();
                for x in &r.items {
                    if let Some(l) = &x.language {
                        *langs.entry(l.clone()).or_insert(0) += 1;
                    }
                }
                let mut lang_vec: Vec<(String, usize)> = langs.into_iter().collect();
                lang_vec.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                let recent = r
                    .items
                    .iter()
                    .filter(|x| x.pushed_at.as_deref().map(|d| d >= "2026-09-01").unwrap_or(false))
                    .count();
                let top_stars = r.items.first().map(|x| x.stars).unwrap_or(0);
                let insight = if r.items.is_empty() {
                    "No GitHub repositories matched; try adding a language or framework name.".to_string()
                } else {
                    format!(
                        "{} repositories matched ({} total); top {} hold {} stars combined and {recent} were pushed in the last ~4 months. Highest-starred: {} ({} stars).",
                        r.items.len(),
                        commas(r.total_count),
                        r.items.len(),
                        commas(total_stars),
                        r.items[0].name,
                        commas(top_stars)
                    )
                };
                json!({
                    "status": "ok", "total_count": r.total_count, "returned": r.items.len(), "incomplete_results": r.incomplete_results,
                    "total_stars_top": total_stars, "top_languages": lang_vec.iter().take(5).map(|(l, c)| json!({"language": l, "repos": c})).collect::<Vec<_>>(),
                    "recently_pushed_top": recent, "items": r.items, "insight": insight, "source_note": source_note("github"),
                })
            }
            Err(e) => {
                errors.push(stage_error("github_repos", None, &e));
                json!({"status": "error", "error": error_json(&e)})
            }
        };
        let issues = match issues_res {
            Ok(s) => {
                if include_issues {
                    succeeded += 1;
                }
                let reactions: u64 = s.items.iter().map(|i| i.reactions).sum();
                let comments: u64 = s.items.iter().map(|i| i.comments).sum();
                json!({
                    "status": "ok", "enabled": include_issues, "total_count": s.total_count, "returned": s.items.len(),
                    "total_reactions_top": reactions, "total_comments_top": comments, "items": s.items,
                    "insight": if !include_issues { "Issue search was disabled for this call.".to_string() }
                        else if s.items.is_empty() { "No GitHub issues or PRs matched in titles.".to_string() }
                        else { format!("{} matching issues/PRs; top {} have {reactions} reactions and {comments} comments. The busiest thread: \"{}\".", s.total_count, s.items.len(), truncate_chars(&s.items[0].title, 90)) },
                    "source_note": source_note("github"),
                })
            }
            Err(e) => {
                errors.push(stage_error("github_issues", None, &e));
                json!({"status": "error", "error": error_json(&e)})
            }
        };
        let stack = match stack_res {
            Ok(s) => {
                succeeded += 1;
                let answered = s.items.iter().filter(|q| q.is_answered).count();
                let accept_known: Vec<bool> = s.items.iter().filter_map(|q| q.accepted).collect();
                let accepted = accept_known.iter().filter(|b| **b).count();
                let mut tag_counts: HashMap<String, usize> = HashMap::new();
                for q in &s.items {
                    for t in &q.tags {
                        *tag_counts.entry(t.clone()).or_insert(0) += 1;
                    }
                }
                let mut tags_sorted: Vec<(String, usize)> = tag_counts.into_iter().collect();
                tags_sorted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                let total_views: u64 = s.items.iter().map(|q| q.views).sum();
                let total_engagement: u64 = s.items.iter().map(|q| q.engagement).sum();
                let insight = if s.items.is_empty() {
                    format!(
                        "No questions matched on {}. If the topic is not software-related, pass a domain site slug such as coffee, cooking, travel or security.",
                        s.site
                    )
                } else {
                    format!(
                        "{} questions on {} ({answered} answered, {accepted} with a known accepted answer); top {} have {} views and engagement score {total_engagement}. Recurring tags: {}.",
                        s.items.len(),
                        s.site,
                        s.items.len(),
                        commas(total_views),
                        tags_sorted
                            .iter()
                            .take(5)
                            .map(|(t, c)| format!("{t} ({c})"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                json!({
                    "status": "ok", "site": s.site, "quota_remaining": s.quota_remaining, "returned": s.items.len(),
                    "answered": answered, "accepted_known": accepted, "answered_share": if s.items.is_empty() { 0.0 } else { crate::analytics::round2(answered as f64 / s.items.len() as f64) },
                    "total_views_top": total_views, "total_engagement_top": total_engagement,
                    "top_tags": tags_sorted.iter().take(8).map(|(t, c)| json!({"tag": t, "questions": c})).collect::<Vec<_>>(),
                    "items": s.items, "insight": insight, "source_note": source_note("stack_exchange"),
                })
            }
            Err(e) => {
                errors.push(stage_error("stack_exchange", None, &e));
                json!({"status": "error", "error": error_json(&e)})
            }
        };
        if succeeded == 0 {
            let first = errors
                .first()
                .and_then(|e| e.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("all developer sources failed");
            return Err(AppError::upstream("Developer sources", first.to_string()));
        }
        let attention = if repos["total_stars_top"].as_u64().unwrap_or(0) >= 5000
            || stack["total_engagement_top"].as_u64().unwrap_or(0) >= 300
        {
            "high"
        } else if repos["total_stars_top"].as_u64().unwrap_or(0) >= 500
            || stack["total_engagement_top"].as_u64().unwrap_or(0) >= 50
        {
            "moderate"
        } else if repos["returned"].as_u64().unwrap_or(0) + stack["returned"].as_u64().unwrap_or(0) > 0 {
            "low"
        } else {
            "none"
        };
        Ok(json!({
            "topic": topic, "stack_site": stack_site, "attention": attention,
            "github": {"repos": repos, "issues": issues}, "stack_exchange": stack,
            "errors": errors,
            "note": "Developer attention is a leading indicator for technical topics only. Stars and votes accumulate over years and are not momentum; pair with trend data before drawing conclusions.",
            "insight": match attention {
                "high" => "Strong developer footprint: there are established projects and/or highly voted questions. An implementation guide, comparison or migration tutorial can win technical search.",
                "moderate" => "Moderate developer footprint: a focused tutorial or troubleshooting piece has room to stand out.",
                "low" => "Small developer footprint: useful for niche credibility, but do not expect developer search volume to carry the topic.",
                _ => "No developer footprint found; this topic may not be technical or may use different vocabulary.",
            },
        }))
    }

    // ------------------------------------------------------------ Research pulse

    pub async fn research_pulse(&self, ctx: &CallCtx, args: ResearchPulseArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit");
        let wiki_lang = args.wiki_lang.trim().to_ascii_lowercase();
        let wiki_days = clean_limit(ctx, args.wiki_days, 7, 90, "wiki_days");
        let (arxiv_res, wiki_res) = tokio::join!(
            research::arxiv(&self.engine, ctx, &topic, limit),
            wikipedia::attention(&self.engine, ctx, &topic, &wiki_lang, wiki_days),
        );
        let mut errors: Vec<Value> = Vec::new();
        let arxiv = match arxiv_res {
            Ok(papers) => {
                let newest = papers.first().and_then(|p| p.published.clone());
                let mut categories: BTreeMap<String, usize> = BTreeMap::new();
                for p in &papers {
                    for c in &p.categories {
                        *categories.entry(c.clone()).or_insert(0) += 1;
                    }
                }
                let listed: Vec<Value> = papers.iter().map(|p| json!({
                    "title": p.title, "url": p.url, "pdf_url": p.pdf_url, "published": p.published,
                    "authors": p.authors, "categories": p.categories, "summary": truncate_chars(&p.summary, 320),
                })).collect();
                json!({
                    "status": "ok", "returned": listed.len(), "newest_published": newest, "categories": categories,
                    "papers": listed,
                    "insight": if listed.is_empty() { "No arXiv papers matched; try broader academic wording or the English field term.".to_string() }
                        else { format!("{} recent papers matched; newest submitted {}. Titles and abstracts are a citation shortlist to verify, not proof of consensus.", listed.len(), newest.clone().unwrap_or_else(|| "unknown".into())) },
                    "source_note": source_note("arxiv"),
                })
            }
            Err(e) => {
                errors.push(stage_error("arxiv", None, &e));
                json!({"status": "error", "error": error_json(&e)})
            }
        };
        let wiki = match wiki_res {
            Ok((search, views)) => {
                let mut d = wiki_digest(&search, &views);
                if let Some(obj) = d.as_object_mut() {
                    obj.insert("status".into(), json!("ok"));
                }
                d
            }
            Err(e) => {
                errors.push(stage_error("wikipedia", None, &e));
                json!({"status": "error", "error": error_json(&e)})
            }
        };
        if arxiv["status"] == "error" && wiki["status"] == "error" {
            return Err(AppError::upstream(
                "Research sources",
                "both arXiv and Wikipedia failed",
            ));
        }
        let has_papers = arxiv["returned"].as_u64().unwrap_or(0) > 0;
        let wiki_exact = wiki["exact_title_match"].as_bool().unwrap_or(false);
        Ok(json!({
            "topic": topic, "arxiv": arxiv, "wikipedia": wiki, "errors": errors,
            "attention": if has_papers && wiki_exact { "high" } else if has_papers || wiki["has_article"].as_bool().unwrap_or(false) { "moderate" } else { "low" },
            "insight": match (has_papers, wiki_exact) {
                (true, true) => "Both recent papers and an exact Wikipedia article exist: a research-backed explainer can cite primary literature and define terms clearly.",
                (true, false) => "Recent papers exist but no exact Wikipedia article: an evidence-led explainer can fill the definition gap (verify the gap yourself).",
                (false, true) => "Wikipedia covers the topic but arXiv returned no recent papers: likely an established or non-academic topic; cite the encyclopedia and industry data.",
                _ => "Neither recent papers nor an exact Wikipedia article were found: research depth is thin, or the vocabulary differs; try the field's technical term.",
            },
            "note": "arXiv covers physics, computer science, math, statistics, quantitative biology/finance and related fields; absence is not evidence of no research. Academic attention is slow-moving compared with search trends.",
        }))
    }

    // ------------------------------------------------------------ Cross-source pulse

    pub async fn cross_source_pulse(&self, ctx: &CallCtx, args: CrossSourcePulseArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let geo = clean_geo(&args.geo)?;
        let window = SocialWindow::parse(&args.window)?;
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit");
        let stack_site = args.stack_site.trim().to_ascii_lowercase();
        let all = [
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
        let selected: Vec<String> = match &args.sources {
            Some(list) if !list.is_empty() => {
                let mut out = Vec::new();
                for s in list {
                    let l = s.trim().to_ascii_lowercase();
                    if !all.contains(&l.as_str()) {
                        return Err(AppError::validation(format!(
                            "unknown source {s:?}; allowed: {}",
                            all.join(", ")
                        )));
                    }
                    if !out.contains(&l) {
                        out.push(l);
                    }
                }
                out
            }
            _ => all.iter().map(|s| s.to_string()).collect(),
        };
        let mut handles = Vec::new();
        for source in &selected {
            let engine = self.engine.clone();
            let c = ctx.clone();
            let t = topic.clone();
            let g = geo.clone();
            let s = source.clone();
            let ss = stack_site.clone();
            handles.push(tokio::spawn(async move {
                let card = fetch_source_card(&s, &engine, &c, &t, &g, window, limit, &ss).await;
                (s, card)
            }));
        }
        let mut cards = serde_json::Map::new();
        let mut table: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut ok_sources: Vec<String> = Vec::new();
        let mut no_data_sources: Vec<String> = Vec::new();
        let mut failed_sources: Vec<String> = Vec::new();
        for handle in handles {
            match handle.await {
                Ok((source, card)) => {
                    let status = card["status"].as_str().unwrap_or("error").to_string();
                    if status == "ok" {
                        ok_sources.push(source.clone());
                        if card["attention"].as_str() == Some("none") {
                            no_data_sources.push(source.clone());
                        }
                    } else {
                        failed_sources.push(source.clone());
                        if let Some(err) = card.get("error") {
                            errors.push(json!({"stage": source, "detail": err}));
                        }
                    }
                    table.push(json!({
                        "source": source, "status": status, "attention": card["attention"],
                        "volume": card["volume"], "engagement": card["engagement"], "recency": card["recency"],
                        "note": card["summary"],
                    }));
                    cards.insert(source, card);
                }
                Err(e) => errors.push(json!({"stage": "task", "error": e.to_string()})),
            }
        }
        let with_data = ok_sources.iter().filter(|s| !no_data_sources.contains(s)).count();
        let level = if with_data >= 6 {
            "broad"
        } else if with_data >= 4 {
            "multi-source"
        } else if with_data >= 2 {
            "emerging"
        } else if with_data == 1 {
            "single-source"
        } else {
            "quiet"
        };
        let strong: Vec<String> = table
            .iter()
            .filter(|t| t["attention"] == "high")
            .filter_map(|t| t["source"].as_str().map(String::from))
            .collect();
        let insight = format!(
            "{with_data} of {} selected source(s) returned relevant data ({level}); strongest signals: {}. No data: {}. Failed: {}. Breadth cannot tell you whether demand is rising — confirm with validate_topic or interest_over_time, and read each source's caveat.",
            selected.len(),
            if strong.is_empty() {
                "none rated high".to_string()
            } else {
                strong.join(", ")
            },
            if no_data_sources.is_empty() {
                "none".to_string()
            } else {
                no_data_sources.join(", ")
            },
            if failed_sources.is_empty() {
                "none".to_string()
            } else {
                failed_sources.join(", ")
            },
        );
        Ok(json!({
            "topic": topic, "geo": if geo.is_empty() { "US".to_string() } else { geo }, "window": window_key(window),
            "sources_requested": selected, "sources_ok": ok_sources, "sources_no_data": no_data_sources, "sources_failed": failed_sources,
            "breadth": level, "sources_with_data": with_data,
            "table": table, "sources": cards, "errors": errors,
            "insight": insight,
            "note": "Cross-source pulse measures breadth and conversation, not search demand. Metrics differ by platform and are not summed. Sentiment/tone is a small lexicon heuristic, not a trained model.",
        }))
    }

    // ------------------------------------------------------------ Research brief

    pub async fn research_brief(&self, ctx: &CallCtx, args: ResearchBriefArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        let audience = clean_keyword(&args.audience, "audience")?;
        let geo = clean_geo(&args.geo)?;
        let site_queries = clean_site_queries(&args.site_queries)?;
        let format = args.format.trim().to_ascii_lowercase();
        if !matches!(format.as_str(), "json" | "markdown") {
            return Err(AppError::validation("format must be 'json' or 'markdown'"));
        }
        let depth = args.depth.trim().to_ascii_lowercase();
        if !matches!(depth.as_str(), "standard" | "deep") {
            return Err(AppError::validation("depth must be 'standard' or 'deep'"));
        }
        let deep = depth == "deep";
        let hl = self.settings().hl_for(&geo);
        let locale_geo = if geo.is_empty() {
            "US".to_string()
        } else {
            geo.clone()
        };
        let mut errors: Vec<Value> = Vec::new();

        // 1) Trend + ranked angles (shared cache with the steps below).
        let discover = match self
            .discover_topics(
                ctx,
                DiscoverTopicsArgs {
                    seed_keywords: vec![topic.clone()],
                    geo: geo.clone(),
                    timeframe: "today 12-m".into(),
                    category: 0,
                    gprop: String::new(),
                    max_per_seed: 15,
                    site_queries: site_queries.clone(),
                    exclude_covered: false,
                },
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                errors.push(stage_error("discover_topics", None, &e));
                json!({"ranked": [], "questions": [], "seed_reports": [], "errors": [error_json(&e)]})
            }
        };
        for err in discover["errors"].as_array().cloned().unwrap_or_default() {
            errors.push(err);
        }
        let seed_report = discover["seed_reports"]
            .as_array()
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or(Value::Null);
        let trend = seed_report.get("trend").cloned().filter(|v| !v.is_null());
        let angles: Vec<Value> = discover["ranked"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(8)
            .map(|a| {
                json!({
                    "query": a["query"], "type": a["type"], "score": a["score"], "angle": a["angle"],
                    "title_angle": a["title_angle"], "evidence_type": a["evidence_type"],
                    "coverage": a["coverage"], "off_topic": a["off_topic"],
                    "value": a["value"], "formatted_value": a["formatted_value"],
                })
            })
            .collect();

        // 2) Audience questions: related questions + a small Autocomplete pass.
        let mut seen_q: HashSet<String> = HashSet::new();
        let mut questions: Vec<Value> = Vec::new();
        for q in discover["questions"].as_array().cloned().unwrap_or_default() {
            let text = q["question"].as_str().unwrap_or("").to_string();
            let key = fold(&normalize_query(&text));
            if !key.is_empty() && seen_q.insert(key) && questions.len() < 20 {
                questions.push(q);
            }
        }
        let budget = if deep { 8 } else { 4 };
        let mut autocomplete_ok = 0usize;
        for (prefix, angle_hint) in crate::text::composite_prefixes(&hl, budget) {
            let q = format!("{prefix} {topic}");
            match autocomplete::suggest(&self.engine, ctx, &q, &geo).await {
                Ok(res) => {
                    autocomplete_ok += 1;
                    for s in res.suggestions {
                        let text = s.trim().to_string();
                        if text.is_empty() || text.chars().count() > 160 {
                            continue;
                        }
                        let looks_q = is_question(&text, &hl) || angle_hint == "comparison";
                        if !looks_q {
                            continue;
                        }
                        let key = fold(&normalize_query(&text));
                        if key.is_empty() || !seen_q.insert(key) {
                            continue;
                        }
                        questions.push(json!({
                            "question": text, "angle": classify_angle_localized(&text, &hl).unwrap_or(angle_hint),
                            "source": "autocomplete", "prefix": prefix,
                        }));
                        if questions.len() >= 20 {
                            break;
                        }
                    }
                }
                Err(e) => {
                    errors.push(stage_error("autocomplete", None, &e));
                    if is_rate_limited(&e) {
                        break;
                    }
                }
            }
            if questions.len() >= 20 {
                break;
            }
        }
        questions.truncate(12);

        // 3) Google News + independent cross-source pulse.
        let (news_res, pulse_res) = tokio::join!(
            google_news::search(&self.engine, ctx, &topic, &locale_geo),
            self.cross_source_pulse(
                ctx,
                CrossSourcePulseArgs {
                    topic: topic.clone(),
                    geo: geo.clone(),
                    window: "month".into(),
                    limit: 5,
                    sources: Some(if deep {
                        vec![
                            "google_news".into(),
                            "wikipedia".into(),
                            "hacker_news".into(),
                            "bluesky".into(),
                            "lemmy".into(),
                            "mastodon".into(),
                            "github".into(),
                            "stack_exchange".into(),
                            "arxiv".into(),
                        ]
                    } else {
                        vec![
                            "google_news".into(),
                            "wikipedia".into(),
                            "hacker_news".into(),
                            "bluesky".into(),
                            "lemmy".into(),
                            "mastodon".into(),
                            "arxiv".into(),
                        ]
                    }),
                    stack_site: "stackoverflow".into(),
                }
            ),
        );
        let news = match news_res {
            Ok(articles) => {
                let digest = news_digest(&articles, now_unix());
                let top: Vec<Value> = articles.iter().take(5).map(|a| json!({"title": a.title, "publisher": a.publisher, "url": a.url, "published": a.published})).collect();
                json!({"coverage_label": digest["coverage_label"], "recency": digest["recency"], "top_publishers": digest["top_publishers"], "articles": top, "insight": digest["coverage_insight"]})
            }
            Err(e) => {
                errors.push(stage_error("google_news", None, &e));
                json!({"articles": [], "error": error_json(&e)})
            }
        };
        let pulse = match pulse_res {
            Ok(p) => p,
            Err(e) => {
                errors.push(stage_error("cross_source_pulse", None, &e));
                json!({"sources": {}, "table": [], "error": error_json(&e)})
            }
        };

        // 4) Deep extras.
        let mut seasonality_val: Option<Value> = None;
        let mut channels_val: Option<Value> = None;
        if deep {
            match self
                .seasonality(
                    ctx,
                    SeasonalityArgs {
                        keyword: topic.clone(),
                        geo: geo.clone(),
                    },
                )
                .await
            {
                Ok(v) => seasonality_val = Some(v),
                Err(e) => errors.push(stage_error("seasonality", None, &e)),
            }
            match self
                .compare_channels(
                    ctx,
                    CompareChannelsArgs {
                        keyword: topic.clone(),
                        geo: geo.clone(),
                        timeframe: "today 12-m".into(),
                    },
                )
                .await
            {
                Ok(v) => {
                    channels_val = Some(
                        json!({"fastest_channel": v["fastest_channel"], "momentum": v["momentum"], "format_hint": v["format_hint"], "insight": v["insight"], "channels": v["channels"].as_object().map(|m| m.iter().map(|(k, ch)| (k.clone(), json!({"direction_now": ch["direction_now"], "slope_30d_pct": ch["slope_30d_pct"], "growth_3m": ch["growth_3m"], "lifecycle": ch["lifecycle"], "mean": ch["mean"], "error": ch["error"], "skipped": ch["skipped"]}))).collect::<serde_json::Map<String, Value>>())}),
                    )
                }
                Err(e) => errors.push(stage_error("compare_channels", None, &e)),
            }
        }

        // 5) Executive summary and playbook.
        let lifecycle = trend
            .as_ref()
            .and_then(|t| t.pointer("/lifecycle/stage"))
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let direction_now = trend
            .as_ref()
            .and_then(|t| t["direction_now"].as_str())
            .unwrap_or("unknown");
        let slope = trend
            .as_ref()
            .and_then(|t| t["slope_30d_pct"].as_f64())
            .unwrap_or(0.0);
        let mean = trend.as_ref().and_then(|t| t["mean"].as_f64()).unwrap_or(0.0);
        let thin = trend
            .as_ref()
            .and_then(|t| t["thin_data"].as_bool())
            .unwrap_or(true);
        let with_data = pulse["sources_with_data"].as_u64().unwrap_or(0);
        let breadth = pulse["breadth"].as_str().unwrap_or("quiet");
        let top_angle = angles.first().cloned().unwrap_or(Value::Null);
        let recommended_move = if trend.is_none() {
            "insufficient_trend_data".to_string()
        } else if thin {
            "watch_and_broaden".to_string()
        } else {
            match lifecycle {
                "accelerating" | "emerging" => "publish_now".to_string(),
                "evergreen" => "publish_durable_resource".to_string(),
                "peaking" => {
                    if direction_now == "falling" {
                        "refresh_or_wait".to_string()
                    } else {
                        "publish_now".to_string()
                    }
                }
                "declining" | "dormant" => "deprioritise_or_refresh".to_string(),
                "volatile" => "narrow_the_question".to_string(),
                _ => "validate_one_more_time".to_string(),
            }
        };
        let confidence = if trend.is_none() || thin {
            "low"
        } else if with_data >= 4 && matches!(lifecycle, "accelerating" | "emerging" | "evergreen") {
            "medium_high"
        } else {
            "medium"
        };
        let executive_summary = if trend.is_none() {
            format!(
                "\"{topic}\": the 12-month Google Trends read was unavailable ({}). {} cross-source source(s) returned data ({breadth}). This brief is a research starting point, not a go/no-go; check the errors, retry, and run validate_topic once Trends responds.",
                discover["errors"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|e| e.get("error"))
                    .and_then(Value::as_str)
                    .unwrap_or("rate limit or no data"),
                with_data
            )
        } else {
            format!(
                "\"{topic}\": {} lifecycle, {} now ({:+.1}% per 30 days), mean {:.0}/100; {} of {} cross-source sources have data ({breadth}) and {} angle(s) were ranked. Recommended move: {}. Top angle: {} ({}). Treat this as a research brief: run validate_topic on the top angle before committing to a publish date.",
                lifecycle,
                direction_now,
                slope,
                mean,
                with_data,
                pulse["sources_requested"]
                    .as_array()
                    .map(|a| a.len())
                    .unwrap_or(0),
                angles.len(),
                recommended_move,
                top_angle["query"].as_str().unwrap_or("none"),
                top_angle["angle"].as_str().unwrap_or("unclassified")
            )
        };

        // Playbook: working titles and outline derived deterministically from ranked angles.
        let working_titles: Vec<String> = angles
            .iter()
            .take(4)
            .map(|a| {
                let q = a["query"].as_str().unwrap_or("");
                let angle = a["angle"].as_str().unwrap_or("");
                let title = match angle {
                    "how-to" => format!("How to {}", q),
                    "comparison" => title_case(q),
                    "definition" => format!("What Is {}? A Plain-Language Guide", title_case(q)),
                    "verdict" => title_case(q),
                    "listicle" => title_case(q),
                    _ => title_case(q),
                };
                format!(
                    "{title} — {}",
                    a["title_angle"].as_str().unwrap_or("practical explainer")
                )
            })
            .collect();
        let mut outline: Vec<Value> = Vec::new();
        for (i, a) in angles.iter().take(7).enumerate() {
            outline.push(json!({"heading": format!("H2 {}: {}", i + 1, title_case(a["query"].as_str().unwrap_or(""))), "purpose": format!("Answer the {} intent with {}; evidence: {}.", a["angle"].as_str().unwrap_or("unclassified"), a["evidence_type"].as_str().unwrap_or("examples + sources"), a["title_angle"].as_str().unwrap_or("practical"))}));
        }
        if !questions.is_empty() {
            outline.push(json!({"heading": "FAQ / People Also Ask", "purpose": format!("Answer {} mined questions directly; lead each answer with a 40-60 word response.", questions.len())}));
        }
        let faq: Vec<Value> = questions.iter().take(8).map(|q| json!({"question": q["question"], "angle": q["angle"], "draft_answer_hint": q.get("source").and_then(Value::as_str).unwrap_or("related")})).collect();
        let playbook = json!({
            "audience": audience,
            "working_titles": working_titles,
            "outline": outline,
            "faq": faq,
            "evidence_checklist": [
                "One dated statistic with its source and date (news or Wikipedia pageviews).",
                "One expert or primary-source quote with attribution (news publisher or paper author); never invent quotes.",
                "A clear primary answer in the first 40-60 words, then the evidence.",
                "Questions from this brief used as H2/H3 or FAQ headings in the audience's wording.",
                "A visible last-updated date and a refresh trigger from the trend evidence."
            ],
            "format_hint": channels_val.as_ref().and_then(|c| c["format_hint"].as_str()).unwrap_or("long-form guide with a direct answer, cited sources and an FAQ block; add original data or screenshots to differentiate"),
            "angle_questions": faq.len(),
        });

        let source_list: Vec<&str> = vec![
            "google_trends",
            "google_autocomplete",
            "google_news",
            "wikipedia",
            "hacker_news",
            "bluesky",
            "lemmy",
            "mastodon",
            "arxiv",
        ]
        .into_iter()
        .chain(if deep { Some("github") } else { None })
        .chain(if deep { Some("stack_exchange") } else { None })
        .collect();

        let mut brief = json!({
            "topic": topic, "audience": audience, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo.clone() },
            "hl": hl, "depth": depth, "format": format, "generated_at": crate::util::now_iso(),
            "executive_summary": executive_summary,
            "recommendation": {"move": recommended_move, "confidence": confidence, "top_angle": top_angle, "next_step": "Run validate_topic on the top angle (and optionally compare_keywords for 2-3 alternatives) before committing."},
            "trend": trend,
            "seasonality": seasonality_val,
            "channels": channels_val,
            "angles": angles,
            "questions": questions,
            "news": news,
            "cross_source": {"breadth": pulse["breadth"], "sources_with_data": pulse["sources_with_data"], "sources_requested": pulse["sources_requested"], "table": pulse["table"], "insight": pulse["insight"], "sources": pulse["sources"]},
            "playbook": playbook,
            "site_queries_used": site_queries.map(|s| s.len()).unwrap_or(0),
            "autocomplete_prefixes_ok": autocomplete_ok,
            "sources_consulted": source_list,
            "errors": errors,
            "caveats": [
                "Google Trends values are relative 0-100 and can be rate-limited; other sources are keyless best-effort.",
                "Social tone is a small lexicon heuristic; news coverage and platform counts are not representative polls.",
                "Working titles, outline and FAQ are generated deterministically from the data; edit them for voice and verify every fact before publishing.",
                "This brief does not replace validate_topic's go/no-go verdict."
            ],
        });
        if format == "markdown" {
            let md = render_brief_markdown(&brief);
            if let Some(obj) = brief.as_object_mut() {
                obj.insert("report_markdown".into(), json!(md));
            }
        }
        Ok(brief)
    }
}

fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn window_key(w: SocialWindow) -> &'static str {
    match w {
        SocialWindow::Week => "week",
        SocialWindow::Month => "month",
        SocialWindow::Year => "year",
        SocialWindow::All => "all",
    }
}

/// Fetch one source and normalize it into a compact card with a comparable
/// attention rating. Network errors become a card with status=error, never panic.
async fn fetch_source_card(
    source: &str,
    engine: &crate::engine::Engine,
    ctx: &CallCtx,
    topic: &str,
    geo: &str,
    window: SocialWindow,
    limit: u32,
    stack_site: &str,
) -> Value {
    match source {
        "google_news" => {
            let geo = if geo.is_empty() { "US" } else { geo };
            match google_news::search(engine, ctx, topic, geo).await {
                Ok(articles) => {
                    let d = news_digest(&articles, now_unix());
                    let attention = match d["coverage_label"].as_str().unwrap_or("none") {
                        "heavy" => "high",
                        "active" => "moderate",
                        "light" | "stale" => "low",
                        _ => "none",
                    };
                    json!({
                        "status": "ok", "attention": attention, "volume": d["articles"], "engagement": Value::Null,
                        "recency": d["recency"], "summary": d["coverage_insight"],
                        "top_publishers": d["top_publishers"], "latest_published": d["latest_published"],
                        "items": articles.iter().take(5).map(|a| json!({"title": a.title, "publisher": a.publisher, "url": a.url, "published": a.published})).collect::<Vec<_>>(),
                        "source_note": source_note("google_news"),
                    })
                }
                Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
            }
        }
        "wikipedia" => {
            let lang = crate::service::wiki_lang_for_geo(geo);
            match wikipedia::attention(engine, ctx, topic, lang, 30).await {
                Ok((search, views)) => {
                    if !search.found {
                        return json!({"status": "ok", "attention": "none", "volume": 0, "engagement": Value::Null, "recency": Value::Null, "summary": "No Wikipedia article matched.", "items": [], "source_note": source_note("wikipedia")});
                    }
                    let recent7: u64 = views.points.iter().rev().take(7).map(|p| p.views).sum();
                    let prior7: u64 = views.points.iter().rev().skip(7).take(7).map(|p| p.views).sum();
                    let attention = if recent7 >= 100_000 {
                        "high"
                    } else if recent7 >= 10_000 {
                        "moderate"
                    } else if recent7 > 0 {
                        "low"
                    } else {
                        "none"
                    };
                    let wow = if prior7 > 0 {
                        Some(crate::analytics::round1(
                            (recent7 as f64 - prior7 as f64) / prior7 as f64 * 100.0,
                        ))
                    } else {
                        None
                    };
                    json!({
                        "status": "ok", "attention": attention, "volume": recent7, "engagement": views.total_views, "recency": {"recent_7d": recent7, "prior_7d": prior7, "wow_change_pct": wow},
                        "summary": format!("{} Wikipedia pageviews in 30 days; {} in the last 7 days ({}).{}", views.total_views, recent7, wow.map(|w| format!("{w:+.1}% vs prior week")).unwrap_or_else(|| "no prior-week comparison".into()), if search.exact { " Exact-title article." } else { " Closest hit only (verify)." }),
                        "title": search.title, "exact": search.exact, "url": search.url, "has_article": true,
                        "items": [{"title": search.title, "url": search.url, "views_7d": recent7}],
                        "source_note": source_note("wikipedia"),
                    })
                }
                Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
            }
        }
        "hacker_news" => {
            if !engine.settings().hn_enabled {
                return json!({"status": "disabled", "attention": "none", "summary": "Hacker News is disabled (TRENDS_HN=0).", "items": []});
            }
            match hackernews::stories(engine, ctx, topic, Some(365), limit.min(15)).await {
                Ok(stories) => {
                    let d = hn_digest(&stories);
                    json!({
                        "status": "ok", "attention": d["discussion_level"], "volume": d["stories"], "engagement": d["total_points"],
                        "recency": stories.first().and_then(|s| s.created_at.clone()), "summary": d["insight"],
                        "items": stories.iter().take(5).map(|s| json!({"title": s.title, "url": s.url, "discussion_url": s.discussion_url, "points": s.points, "comments": s.comments, "created_at": s.created_at})).collect::<Vec<_>>(),
                        "source_note": source_note("hacker_news"),
                    })
                }
                Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
            }
        }
        "bluesky" | "lemmy" | "mastodon" | "reddit" => {
            let res = match source {
                "bluesky" => crate::sources::social::bluesky(engine, ctx, topic, limit.min(20)).await,
                "lemmy" => crate::sources::social::lemmy(engine, ctx, topic, window, limit.min(20)).await,
                "mastodon" => crate::sources::social::mastodon(engine, ctx, topic, limit.min(20)).await,
                _ => crate::sources::social::reddit(engine, ctx, topic, window, limit.min(20)).await,
            };
            match res {
                Ok(posts) => {
                    let d = social_digest(&posts);
                    let total = d["total_engagement"].as_u64().unwrap_or(0);
                    let n = posts.len();
                    let attention = if total >= 1500 || (n >= 15 && total >= 500) {
                        "high"
                    } else if total >= 200 || n >= 5 {
                        "moderate"
                    } else if n > 0 {
                        "low"
                    } else {
                        "none"
                    };
                    json!({
                        "status": "ok", "attention": attention, "volume": d["posts"], "engagement": total,
                        "recency": posts.first().and_then(|p| p.created_at.clone()),
                        "summary": format!("{n} posts, {total} engagement, tone {}.", d["tone"].as_str().unwrap_or("neutral")),
                        "tone": d["tone"], "tone_score": d["tone_score"],
                        "items": posts.iter().take(5).map(|p| json!({"text": truncate_chars(&p.text, 220), "url": p.url, "author": p.author, "community": p.community, "created_at": p.created_at, "engagement": p.engagement, "metrics": p.metrics})).collect::<Vec<_>>(),
                        "source_note": source_note(source),
                    })
                }
                Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
            }
        }
        "github" => match developer::github_repos(engine, ctx, topic, limit.min(10)).await {
            Ok(r) => {
                let top_stars = r.items.first().map(|x| x.stars).unwrap_or(0);
                let attention = if top_stars >= 5000 {
                    "high"
                } else if top_stars >= 500 || r.total_count >= 500 {
                    "moderate"
                } else if !r.items.is_empty() {
                    "low"
                } else {
                    "none"
                };
                json!({
                    "status": "ok", "attention": attention, "volume": r.total_count, "engagement": r.items.iter().map(|x| x.stars).sum::<u64>(),
                    "recency": r.items.first().and_then(|x| x.pushed_at.clone()),
                    "summary": format!("{} repositories match ({} total); top repo {} has {} stars.", r.items.len(), commas(r.total_count), r.items.first().map(|x| x.name.as_str()).unwrap_or("none"), commas(top_stars)),
                    "items": r.items.iter().take(5).map(|x| json!({"name": x.name, "url": x.url, "description": x.description, "stars": x.stars, "forks": x.forks, "language": x.language, "pushed_at": x.pushed_at})).collect::<Vec<_>>(),
                    "source_note": source_note("github"),
                })
            }
            Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
        },
        "stack_exchange" => {
            match developer::stackexchange(engine, ctx, topic, stack_site, limit.min(10)).await {
                Ok(s) => {
                    let eng: u64 = s.items.iter().map(|q| q.engagement).sum();
                    let attention = if eng >= 300 {
                        "high"
                    } else if eng >= 50 {
                        "moderate"
                    } else if !s.items.is_empty() {
                        "low"
                    } else {
                        "none"
                    };
                    json!({
                        "status": "ok", "attention": attention, "volume": s.items.len(), "engagement": eng,
                        "recency": s.items.first().and_then(|q| q.created_at.clone()),
                        "summary": format!("{} questions on {}; {} answered.", s.items.len(), s.site, s.items.iter().filter(|q| q.is_answered).count()),
                        "items": s.items.iter().take(5).map(|q| json!({"title": q.title, "url": q.url, "score": q.score, "answers": q.answers, "views": q.views, "tags": q.tags})).collect::<Vec<_>>(),
                        "source_note": source_note("stack_exchange"),
                    })
                }
                Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
            }
        }
        "arxiv" => match research::arxiv(engine, ctx, topic, limit.min(10)).await {
            Ok(papers) => {
                let attention = if papers.len() >= 8 {
                    "high"
                } else if papers.len() >= 3 {
                    "moderate"
                } else if !papers.is_empty() {
                    "low"
                } else {
                    "none"
                };
                json!({
                    "status": "ok", "attention": attention, "volume": papers.len(), "engagement": Value::Null,
                    "recency": papers.first().and_then(|p| p.published.clone()),
                    "summary": format!("{} recent papers; newest {}.", papers.len(), papers.first().and_then(|p| p.published.as_deref()).unwrap_or("unknown")),
                    "items": papers.iter().take(5).map(|p| json!({"title": p.title, "url": p.url, "pdf_url": p.pdf_url, "published": p.published, "authors": p.authors.iter().take(3).collect::<Vec<_>>(), "summary": truncate_chars(&p.summary, 200)})).collect::<Vec<_>>(),
                    "source_note": source_note("arxiv"),
                })
            }
            Err(e) => json!({"status": "error", "attention": "unknown", "error": error_json(&e)}),
        },
        other => {
            json!({"status": "error", "attention": "unknown", "error": {"error": format!("unknown source {other}")}})
        }
    }
}

fn render_brief_markdown(b: &Value) -> String {
    let mut md = String::new();
    let topic = b["topic"].as_str().unwrap_or("");
    md.push_str(&format!("# Research brief: {topic}\n\n"));
    md.push_str(&format!(
        "**Audience:** {}  \n**Market:** {}  \n**Depth:** {}  \n**Generated:** {}\n\n",
        b["audience"].as_str().unwrap_or(""),
        b["geo"].as_str().unwrap_or("worldwide"),
        b["depth"].as_str().unwrap_or("standard"),
        b["generated_at"].as_str().unwrap_or("")
    ));
    md.push_str("## Executive summary\n\n");
    md.push_str(b["executive_summary"].as_str().unwrap_or(""));
    md.push_str("\n\n");
    md.push_str(&format!(
        "**Recommended move:** `{}` (confidence: {})\n\n",
        b["recommendation"]["move"].as_str().unwrap_or(""),
        b["recommendation"]["confidence"].as_str().unwrap_or("")
    ));
    if let Some(t) = b.get("trend").filter(|t| !t.is_null()) {
        md.push_str("## Trend (Google Trends, relative 0-100)\n\n");
        md.push_str(&format!(
            "- Lifecycle: **{}** — {}\n",
            t["lifecycle"]["stage"].as_str().unwrap_or("unknown"),
            t["lifecycle"]["action"].as_str().unwrap_or("")
        ));
        md.push_str(&format!(
            "- Mean {:.0}/100, latest {:.0}/100; direction {} (overall), {} (now, {:+.1}% per 30 days)\n",
            t["mean"].as_f64().unwrap_or(0.0),
            t["latest"].as_f64().unwrap_or(0.0),
            t["direction"].as_str().unwrap_or("stable"),
            t["direction_now"].as_str().unwrap_or("stable"),
            t["slope_30d_pct"].as_f64().unwrap_or(0.0)
        ));
        if let Some(g) = t["growth_3m"].as_f64() {
            md.push_str(&format!("- 3-month growth {:+.0}%\n", g));
        }
        md.push_str(&format!("\n> {}\n\n", t["insight"].as_str().unwrap_or("")));
    }
    if let Some(s) = b.get("seasonality").filter(|s| !s.is_null()) {
        md.push_str("## Seasonality\n\n");
        md.push_str(&format!("{}\n\n", s["insight"].as_str().unwrap_or("")));
    }
    if let Some(ch) = b.get("channels").filter(|c| !c.is_null()) {
        md.push_str("## Channel momentum\n\n");
        md.push_str(&format!(
            "{}\n\n**Format hint:** {}\n\n",
            ch["insight"].as_str().unwrap_or(""),
            ch["format_hint"].as_str().unwrap_or("")
        ));
    }
    md.push_str(
        "## Ranked angles\n\n| # | Query | Type | Angle | Score | Coverage |\n|---|---|---|---|---|---|\n",
    );
    for (i, a) in b["angles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {:.0} | {} |\n",
            i + 1,
            a["query"].as_str().unwrap_or("").replace('|', "/"),
            a["type"].as_str().unwrap_or(""),
            a["angle"].as_str().unwrap_or("unclassified"),
            a["score"].as_f64().unwrap_or(0.0),
            a["coverage"].as_str().unwrap_or("unknown")
        ));
    }
    md.push('\n');
    md.push_str("## Audience questions\n\n");
    for q in b["questions"].as_array().cloned().unwrap_or_default() {
        md.push_str(&format!(
            "- {} _({}; {})_\n",
            q["question"].as_str().unwrap_or(""),
            q["angle"].as_str().unwrap_or("unclassified"),
            q["source"].as_str().unwrap_or("related")
        ));
    }
    md.push_str("\n## Cross-source pulse\n\n");
    md.push_str(&format!(
        "{}\n\n| Source | Status | Attention | Volume | Engagement |\n|---|---|---|---|---|\n",
        b["cross_source"]["insight"].as_str().unwrap_or("")
    ));
    for row in b["cross_source"]["table"].as_array().cloned().unwrap_or_default() {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            row["source"].as_str().unwrap_or(""),
            row["status"].as_str().unwrap_or(""),
            row["attention"].as_str().unwrap_or(""),
            row["volume"]
                .as_u64()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into()),
            row["engagement"]
                .as_u64()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into())
        ));
    }
    md.push_str("\n## News\n\n");
    if let Some(n) = b.get("news") {
        md.push_str(&format!("{}\n\n", n["insight"].as_str().unwrap_or("")));
        for a in n["articles"].as_array().cloned().unwrap_or_default() {
            md.push_str(&format!(
                "- {} — {} ({})\n",
                a["title"].as_str().unwrap_or(""),
                a["publisher"].as_str().unwrap_or(""),
                a["published"].as_str().unwrap_or("undated")
            ));
        }
    }
    md.push_str("\n## Suggested outline\n\n");
    for item in b["playbook"]["outline"].as_array().cloned().unwrap_or_default() {
        md.push_str(&format!(
            "- **{}** — {}\n",
            item["heading"].as_str().unwrap_or(""),
            item["purpose"].as_str().unwrap_or("")
        ));
    }
    md.push_str("\n## Working titles\n\n");
    for t in b["playbook"]["working_titles"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        md.push_str(&format!("- {}\n", t.as_str().unwrap_or("")));
    }
    md.push_str("\n## Evidence checklist\n\n");
    for e in b["playbook"]["evidence_checklist"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        md.push_str(&format!("- {}\n", e.as_str().unwrap_or("")));
    }
    if let Some(errs) = b["errors"].as_array()
        && !errs.is_empty()
    {
        md.push_str("\n## Errors / missing data\n\n");
        for e in errs {
            md.push_str(&format!(
                "- {}: {}\n",
                e["stage"].as_str().unwrap_or("source"),
                e["error"].as_str().unwrap_or("unknown error")
            ));
        }
    }
    md.push_str("\n## Next step\n\n");
    md.push_str("Run `validate_topic` on the top angle before committing to a publish date. Treat all figures as relative signals, verify every fact, and never invent quotes or statistics.\n");
    md
}
