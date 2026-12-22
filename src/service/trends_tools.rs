//! Google Trends tools: series, comparisons, related queries/topics, regions,
//! seasonality, channels, forecasts, question mining and the content composites.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::{
    Service, clean_category, clean_geo, clean_gprop, clean_keyword, clean_keywords, clean_limit,
    clean_site_queries, clean_timeframe, coverage_of, downsample_indices, error_json, is_rate_limited,
    related_insight, retry_after_s, stage_error, stage_error_value, summarize_series, timeframe_days,
    top_summaries_for_json,
};
use crate::analytics::{SeriesSummary, forecast, round1, seasonality, summarize};
use crate::engine::CallCtx;
use crate::error::{AppError, Result};
use crate::params::*;
use crate::sources::autocomplete;
use crate::sources::rss::TrendingItem;
use crate::sources::trends::{self, RelatedItem, RelatedQueries, SeriesData, TrendQuery};
use crate::text::{
    angle_hint, classify_angle_localized, composite_prefixes, content_tokens, fold, is_question,
    normalize_query, off_topic_score, question_prefixes, question_realness, suspect_reason, title_case,
    unsupported_language_note, word_count,
};
use crate::util::now_unix;

const SCALE_NOTE: &str = "Interest values are relative 0-100: 100 is the peak across the keywords and window in this request, not a search volume. Compare shapes and growth, not absolute levels across different requests.";
const SCORE_NOTE: &str = "Score is a transparent ranking heuristic built from the components shown in score_breakdown; it is not traffic or ranking probability.";

impl Service {
    fn hl(&self, geo: &str) -> String {
        self.settings().hl_for(geo)
    }

    // ------------------------------------------------------------ series core

    pub(crate) async fn fetch_series(
        &self,
        ctx: &CallCtx,
        query: &TrendQuery,
        hl: &str,
    ) -> Result<(SeriesData, Vec<(String, SeriesSummary)>)> {
        let before_misses = ctx.cache_misses();
        let before_stale = ctx.stale_hits();
        let series = trends::interest_over_time(&self.engine, ctx, query, hl).await?;
        let summaries = summarize_series(&series, timeframe_days(&query.timeframe));
        let fresh = ctx.cache_misses() > before_misses && ctx.stale_hits() == before_stale;
        if fresh {
            let now = now_unix();
            for (kw, s) in &summaries {
                let payload = json!({
                    "direction": s.direction, "direction_now": s.direction_now, "mean": s.mean, "latest": s.latest,
                    "slope_30d_pct": s.slope_30d_pct, "growth_3m": s.growth_3m, "growth_12m": s.growth_12m,
                    "lifecycle": s.lifecycle.stage, "thin_data": s.thin_data, "source_timeframe": query.timeframe,
                });
                let _ = self.engine.db().record_observation(
                    "interest",
                    kw,
                    Some(kw),
                    &query.geo,
                    Some(&series.resolved_time),
                    now,
                    &payload,
                );
            }
        }
        Ok((series, summaries))
    }

    fn series_points_json(series: &SeriesData, max_points: usize) -> Vec<Value> {
        downsample_indices(series.points.len(), max_points)
            .into_iter()
            .filter_map(|i| {
                let p = series.points.get(i)?;
                let mut values = serde_json::Map::new();
                for (kw, v) in series.keywords.iter().zip(p.values.iter()) {
                    values.insert(kw.clone(), json!(round1(*v)));
                }
                Some(json!({"date": p.date, "values": Value::Object(values), "partial": p.partial}))
            })
            .collect()
    }

    fn build_interest_output(
        &self,
        series: &SeriesData,
        summaries: Vec<(String, SeriesSummary)>,
        query: &TrendQuery,
        hl: &str,
        max_points: usize,
    ) -> Value {
        let summary_pairs = summaries.clone();
        let (summary_json, warnings) = top_summaries_for_json(summaries);
        let mut insights = serde_json::Map::new();
        if let Value::Object(map) = &summary_json {
            for (kw, s) in map {
                if let Some(text) = s.get("insight").and_then(Value::as_str) {
                    insights.insert(kw.clone(), json!(text));
                }
            }
        }
        let mut notes = vec![SCALE_NOTE.to_string()];
        if series.partial_last {
            notes.push("The latest point is partial: Google updates the current period and usually revises it. Judge direction_now on the completed points too.".into());
        }
        if summary_pairs.iter().all(|(_, s)| s.points == 0) {
            notes.push(
                "No data points were returned. Try a shorter head term, a longer timeframe, or geo=''."
                    .into(),
            );
        }
        json!({
            "keywords": query.keywords,
            "timeframe": query.timeframe,
            "resolved_time": series.resolved_time,
            "geo": if query.geo.is_empty() { "worldwide".to_string() } else { query.geo.clone() },
            "hl": hl,
            "category": query.category,
            "gprop": if query.gprop.is_empty() { "web".to_string() } else { query.gprop.clone() },
            "resolution": series.resolution,
            "scale_note": SCALE_NOTE,
            "summary": summary_json,
            "insights": insights,
            "series": Self::series_points_json(series, max_points),
            "points_total": series.points.len(),
            "points_returned": downsample_indices(series.points.len(), max_points).len(),
            "partial_last": series.partial_last,
            "warnings": warnings,
            "notes": notes,
        })
    }

    pub async fn interest_over_time(&self, ctx: &CallCtx, args: InterestOverTimeArgs) -> Result<Value> {
        let keywords = clean_keywords(&args.keywords, 1, 5, "keywords")?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let geo = clean_geo(&args.geo)?;
        let category = clean_category(args.category)?;
        let gprop = clean_gprop(&args.gprop)?;
        let hl = self.hl(&geo);
        let query = TrendQuery::new(keywords, timeframe, geo, category, gprop);
        let (series, summaries) = self.fetch_series(ctx, &query, &hl).await?;
        let max_points = self.settings().max_series_points;
        Ok(self.build_interest_output(&series, summaries, &query, &hl, max_points))
    }

    pub async fn compare_keywords(&self, ctx: &CallCtx, args: CompareKeywordsArgs) -> Result<Value> {
        let keywords = clean_keywords(&args.keywords, 2, 5, "keywords")?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let geo = clean_geo(&args.geo)?;
        let category = clean_category(args.category)?;
        let gprop = clean_gprop(&args.gprop)?;
        let hl = self.hl(&geo);
        let query = TrendQuery::new(
            keywords.clone(),
            timeframe.clone(),
            geo.clone(),
            category,
            gprop.clone(),
        );
        let (series, mut summaries) = self.fetch_series(ctx, &query, &hl).await?;
        crate::analytics::annotate_shared_shifts(&mut summaries);

        let sums: Vec<f64> = summaries.iter().map(|(_, s)| s.mean.max(0.0)).collect();
        let sum_all: f64 = sums.iter().sum();
        let recent_vals: Vec<f64> = keywords
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let vals: Vec<f64> = series
                    .points
                    .iter()
                    .rev()
                    .take(3)
                    .map(|p| p.values.get(i).copied().unwrap_or(0.0))
                    .collect();
                if vals.is_empty() {
                    0.0
                } else {
                    vals.iter().sum::<f64>() / vals.len() as f64
                }
            })
            .collect();
        let sum_recent: f64 = recent_vals.iter().sum();
        let leader_idx = summaries
            .iter()
            .enumerate()
            .max_by(|a, b| {
                a.1.1
                    .mean
                    .partial_cmp(&b.1.1.mean)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);

        let mut scored: Vec<(usize, f64)> = Vec::new();
        for (i, (_, s)) in summaries.iter().enumerate() {
            if s.mean <= 0.5 || s.points == 0 {
                continue;
            }
            let momentum_factor = 1.0 + (s.slope_30d_pct.clamp(-60.0, 80.0) / 150.0);
            let growth_factor = 1.0 + (s.growth_3m.unwrap_or(0.0).clamp(-50.0, 80.0) / 400.0);
            let strength =
                (s.lifecycle.stage == "declining" || s.lifecycle.stage == "dormant") as i32 as f64 * -0.08;
            let score = recent_vals[i].max(0.0)
                * momentum_factor.max(0.4)
                * growth_factor.max(0.7)
                * (1.0 + strength);
            scored.push((i, score));
        }
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.0.cmp(&b.0))
        });
        let winner = scored
            .first()
            .filter(|(_, sc)| *sc > 0.0)
            .map(|(i, _)| keywords[*i].clone());
        let winner_reason = match &winner {
            Some(w) => {
                let idx = keywords.iter().position(|k| k == w).unwrap_or(0);
                let s = &summaries[idx].1;
                let leader = &summaries[leader_idx].1;
                if idx == leader_idx {
                    Some(format!(
                        "{w} leads on level (mean {:.0}/100) and is not being overtaken on recent momentum ({:+.1}% per 30 days).",
                        s.mean, s.slope_30d_pct
                    ))
                } else {
                    Some(format!(
                        "{w} is not the level leader ({} has the higher mean), but it wins on recent demand × momentum: last-3-point mean {:.0} and recent slope {:+.1}% per 30 days vs the leader's mean {:.0} and {:+.1}%.",
                        keywords[leader_idx],
                        recent_vals[idx],
                        s.slope_30d_pct,
                        leader.mean,
                        leader.slope_30d_pct
                    ))
                }
            }
            None => None,
        };

        let mut rows = Vec::new();
        for (i, (kw, s)) in summaries.iter().enumerate() {
            let share = if sum_all > 0.0 {
                round1(s.mean / sum_all * 100.0)
            } else {
                0.0
            };
            let recent_share = if sum_recent > 0.0 {
                round1(recent_vals[i] / sum_recent * 100.0)
            } else {
                0.0
            };
            let is_leader = i == leader_idx && s.mean > 0.5;
            let role = if winner.as_deref() == Some(kw.as_str()) && !is_leader {
                "rising_challenger"
            } else if is_leader {
                // A level leader that is not the recommended winner is, by definition, losing
                // to a rising challenger or otherwise no longer the best target.
                if winner.as_deref() != Some(kw.as_str()) {
                    "declining_leader"
                } else {
                    "leader"
                }
            } else if s.direction_now == "falling" {
                "declining"
            } else if s.mean < 15.0 {
                "niche"
            } else {
                "steady"
            };
            let content_implication = match role {
                "rising_challenger" => {
                    "Target this term: demand is closing the gap and momentum is on its side."
                }
                "declining_leader" => {
                    "Still the biggest term, but momentum belongs elsewhere; use it as a secondary keyword in titles."
                }
                "leader" => "Target the head term and build clusters around it.",
                "declining" => "Use only as a supporting or refresh keyword; demand is falling.",
                "niche" => "Low relative demand: useful as a long-tail section, not the headline.",
                _ => "Stable supporting term; combine it with the winner in one piece.",
            };
            rows.push(json!({
                "keyword": kw,
                "mean": s.mean,
                "median": s.median,
                "latest": s.latest,
                "share_pct": share,
                "recent_share_pct": recent_share,
                "direction": s.direction,
                "direction_now": s.direction_now,
                "slope_30d_pct": s.slope_30d_pct,
                "growth_pct": s.growth_pct,
                "growth_3m": s.growth_3m,
                "growth_12m": s.growth_12m,
                "lifecycle": s.lifecycle,
                "thin_data": s.thin_data,
                "role": role,
                "content_implication": content_implication,
                "summary": s,
            }));
        }
        let seo_interpretation = match &winner {
            Some(w) => format!("Target \"{}\": {} Most of the list is secondary context; compare shapes on the single shared 0-100 scale.", w, winner_reason.clone().unwrap_or_default()),
            None => "No keyword has measurable interest in this window; none can be recommended from this comparison.".into(),
        };
        let (summary_json, warnings) = top_summaries_for_json(summaries);
        Ok(json!({
            "keywords": keywords,
            "timeframe": timeframe,
            "geo": if geo.is_empty() { "worldwide".to_string() } else { geo },
            "hl": hl,
            "category": category,
            "gprop": if gprop.is_empty() { "web".to_string() } else { gprop },
            "scale_note": SCALE_NOTE,
            "winner": winner,
            "winner_reason": winner_reason,
            "recommended_target": winner,
            "seo_interpretation": seo_interpretation,
            "share_basis": "share_pct uses the mean across the window; recent_share_pct uses the last 3 data points. Both are relative to the keywords in this request.",
            "rows": rows,
            "summary": summary_json,
            "warnings": warnings,
            "series": Self::series_points_json(&series, 30),
            "partial_last": series.partial_last,
        }))
    }

    // ------------------------------------------------------------ related queries

    pub(crate) async fn fetch_related_raw(
        &self,
        ctx: &CallCtx,
        keyword: &str,
        timeframe: &str,
        geo: &str,
        category: i64,
        gprop: &str,
        hl: &str,
    ) -> Result<RelatedQueries> {
        let before_misses = ctx.cache_misses();
        let before_stale = ctx.stale_hits();
        let rq =
            trends::related_queries(&self.engine, ctx, keyword, timeframe, geo, category, gprop, hl).await?;
        let fresh = ctx.cache_misses() > before_misses && ctx.stale_hits() == before_stale;
        if fresh {
            let now = now_unix();
            let mut recorded: HashSet<String> = HashSet::new();
            for (kind, items) in [("rising", &rq.rising), ("top", &rq.top)] {
                for item in items {
                    if suspect_reason(&item.query).is_some() {
                        continue;
                    }
                    let norm = normalize_query(&item.query);
                    if norm.is_empty() || !recorded.insert(format!("{kind}:{norm}")) {
                        continue;
                    }
                    let obs_kind = if kind == "rising" && item.is_breakout {
                        "breakout"
                    } else if kind == "rising" {
                        "related_rising"
                    } else {
                        "related_top"
                    };
                    let payload = json!({
                        "kind": kind, "value": item.value, "formatted_value": item.formatted_value,
                        "is_breakout": item.is_breakout, "source_timeframe": rq.source_timeframe,
                    });
                    let _ = self.engine.db().record_observation(
                        obs_kind,
                        &item.query,
                        Some(keyword),
                        geo,
                        Some(timeframe),
                        now,
                        &payload,
                    );
                }
            }
        }
        Ok(rq)
    }

    pub async fn related_queries(&self, ctx: &CallCtx, args: RelatedQueriesArgs) -> Result<Value> {
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let geo = clean_geo(&args.geo)?;
        let category = clean_category(args.category)?;
        let gprop = clean_gprop(&args.gprop)?;
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit");
        let hl = self.hl(&geo);
        let rq = self
            .fetch_related_raw(ctx, &keyword, &timeframe, &geo, category, &gprop, &hl)
            .await?;
        Ok(self.tag_related_output(
            &rq,
            &keyword,
            &timeframe,
            &geo,
            category,
            &gprop,
            &hl,
            limit as usize,
        ))
    }

    fn tag_related_output(
        &self,
        rq: &RelatedQueries,
        keyword: &str,
        timeframe: &str,
        geo: &str,
        category: i64,
        gprop: &str,
        hl: &str,
        limit: usize,
    ) -> Value {
        let multiword_seed = content_tokens(keyword).len() >= 2;
        let tag_item = |item: &RelatedItem, rising: bool| -> Value {
            let angle = classify_angle_localized(&item.query, hl);
            let hint = angle_hint(angle);
            let question = is_question(&item.query, hl);
            let off_topic = multiword_seed && off_topic_score(&item.query, keyword) >= 1.0;
            let mut obj = json!({
                "query": item.query,
                "angle": angle,
                "title_angle": hint.0,
                "evidence_type": hint.1,
                "is_question": question,
                "off_topic": off_topic,
            });
            if let Some(v) = item.value {
                obj["value"] = json!(v);
            }
            if let Some(f) = &item.formatted_value {
                obj["formatted_value"] = json!(f);
            }
            if rising {
                obj["is_breakout"] = json!(item.is_breakout);
                if !item.is_breakout
                    && let Some(v) = item.value
                {
                    obj["growth_pct"] = json!(v);
                }
            }
            obj
        };
        let mut top = Vec::new();
        let mut rising = Vec::new();
        let mut suspects = Vec::new();
        for item in rq.top.iter().take(limit) {
            if let Some(reason) = suspect_reason(&item.query) {
                suspects.push(json!({"query": item.query, "reason": reason, "list": "top", "value": item.value, "formatted_value": item.formatted_value}));
            } else {
                top.push(tag_item(item, false));
            }
        }
        for item in rq.rising.iter().take(limit) {
            if let Some(reason) = suspect_reason(&item.query) {
                suspects.push(json!({"query": item.query, "reason": reason, "list": "rising", "value": item.value, "formatted_value": item.formatted_value, "is_breakout": item.is_breakout}));
            } else {
                rising.push(tag_item(item, true));
            }
        }
        // Questions: rising first, then top; de-duplicated on folded normal form.
        let mut seen_q = HashSet::new();
        let mut questions = Vec::new();
        for (source, items) in [("rising", &rq.rising), ("top", &rq.top)] {
            for item in items {
                if suspect_reason(&item.query).is_some() {
                    continue;
                }
                if !is_question(&item.query, hl) {
                    continue;
                }
                let key = fold(&normalize_query(&item.query));
                if key.is_empty() || !seen_q.insert(key) {
                    continue;
                }
                questions.push(json!({
                    "question": item.query,
                    "angle": classify_angle_localized(&item.query, hl).unwrap_or("how-to"),
                    "source": source,
                    "formatted_value": item.formatted_value,
                    "is_breakout": if source == "rising" { Some(item.is_breakout) } else { None },
                }));
                if questions.len() >= 20 {
                    break;
                }
            }
            if questions.len() >= 20 {
                break;
            }
        }
        let breakouts: Vec<Value> = rising
            .iter()
            .filter(|r| r.get("is_breakout").and_then(Value::as_bool).unwrap_or(false))
            .map(|r| json!({"query": r["query"], "formatted_value": r["formatted_value"], "angle": r["angle"]}))
            .collect();
        let mut title_ideas = Vec::new();
        for item in rq
            .rising
            .iter()
            .filter(|i| suspect_reason(&i.query).is_none())
            .take(3)
            .chain(
                rq.top
                    .iter()
                    .filter(|i| suspect_reason(&i.query).is_none())
                    .take(2),
            )
        {
            let angle = classify_angle_localized(&item.query, hl);
            let hint = angle_hint(angle);
            title_ideas.push(json!({
                "query": item.query,
                "angle": angle,
                "title": format!("{}: {}", title_case(&item.query.split_whitespace().take(6).collect::<Vec<_>>().join(" ")), hint.0),
                "evidence_type": hint.1,
            }));
        }
        json!({
            "keyword": keyword,
            "timeframe": timeframe,
            "geo": if geo.is_empty() { "worldwide".to_string() } else { geo.to_string() },
            "hl": hl,
            "category": category,
            "gprop": if gprop.is_empty() { "web".to_string() } else { gprop.to_string() },
            "source_timeframe": rq.source_timeframe,
            "scale_note": "Top values are relative search interest (0-100 inside this list); rising values are growth percentages, or 'Breakout' when Google reports >5000% growth and hides the size. Neither is search volume.",
            "top": top,
            "rising": rising,
            "breakouts": breakouts,
            "questions": questions,
            "suspect": suspects,
            "title_ideas": title_ideas,
            "insight": related_insight(rq),
        })
    }

    pub async fn related_topics(&self, ctx: &CallCtx, args: RelatedTopicsArgs) -> Result<Value> {
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let geo = clean_geo(&args.geo)?;
        let category = clean_category(args.category)?;
        let gprop = clean_gprop(&args.gprop)?;
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit") as usize;
        let hl = self.hl(&geo);
        let rt = trends::related_topics(
            &self.engine,
            ctx,
            &keyword,
            &timeframe,
            &geo,
            category,
            &gprop,
            &hl,
        )
        .await?;
        let top: Vec<Value> = rt
            .top
            .iter()
            .take(limit)
            .map(|t| {
                json!({
                    "title": t.title, "mid": t.mid, "type": t.topic_type, "value": t.value,
                    "formatted_value": t.formatted_value, "angle": classify_angle_localized(&t.title, &hl),
                })
            })
            .collect();
        let rising: Vec<Value> = rt
            .rising
            .iter()
            .take(limit)
            .map(|t| {
                json!({
                    "title": t.title, "mid": t.mid, "type": t.topic_type, "value": t.value,
                    "formatted_value": t.formatted_value, "is_breakout": t.is_breakout,
                    "angle": classify_angle_localized(&t.title, &hl),
                })
            })
            .collect();
        let available = !top.is_empty() || !rising.is_empty();
        Ok(json!({
            "keyword": keyword, "timeframe": timeframe,
            "geo": if geo.is_empty() { "worldwide".to_string() } else { geo },
            "hl": hl, "available": available,
            "top": top, "rising": rising,
            "reason": if available { None } else { Some("Google often returns no Knowledge-Graph topics for a keyword. Use related_queries instead.") },
            "note": "Related topics are Knowledge-Graph entities. A mid can be used as a keyword in Google Trends endpoints, but plain text works better in other sources.",
        }))
    }

    // ------------------------------------------------------------ regions / entities / categories / trending

    pub async fn interest_by_region(&self, ctx: &CallCtx, args: InterestByRegionArgs) -> Result<Value> {
        let keywords = clean_keywords(&args.keywords, 1, 5, "keywords")?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let geo = clean_geo(&args.geo)?;
        let category = clean_category(args.category)?;
        let gprop = clean_gprop(&args.gprop)?;
        let limit = clean_limit(ctx, args.limit, 1, 100, "limit") as usize;
        let resolution = args.resolution.trim().to_ascii_uppercase();
        match resolution.as_str() {
            "COUNTRY" => {
                if !geo.is_empty() {
                    return Err(AppError::validation(
                        "resolution COUNTRY requires geo='' (worldwide). Use REGION for states/provinces inside a country.",
                    ));
                }
            }
            "REGION" => {
                if geo.is_empty() {
                    return Err(AppError::validation(
                        "resolution REGION requires a geo (for example geo='US' or geo='BR').",
                    ));
                }
            }
            "CITY" | "DMA" => {
                if !matches!(geo.as_str(), "" | "US") {
                    return Err(AppError::validation(
                        "resolution CITY/DMA is supported only for geo='US' or geo='' (worldwide).",
                    ));
                }
            }
            other => {
                return Err(AppError::validation(format!(
                    "resolution must be COUNTRY, REGION, CITY or DMA (got {other:?})"
                )));
            }
        }
        let hl = self.hl(&geo);
        let query = TrendQuery::new(
            keywords.clone(),
            timeframe.clone(),
            geo.clone(),
            category,
            gprop.clone(),
        );
        let data = trends::interest_by_region(&self.engine, ctx, &query, &resolution, &hl).await?;
        let total: f64 = data.rows.iter().map(|r| r.value.max(0.0)).sum();
        let rows_total = data.rows.len();
        let rows: Vec<Value> = data
            .rows
            .iter()
            .take(limit)
            .enumerate()
            .map(|(i, r)| {
                let share = if total > 0.0 {
                    round1(r.value / total * 100.0)
                } else {
                    0.0
                };
                json!({
                    "rank": i + 1, "name": r.name, "code": r.code, "value": round1(r.value),
                    "values": r.values.iter().map(|v| round1(*v)).collect::<Vec<_>>(),
                    "share_pct": share,
                })
            })
            .collect();
        Ok(json!({
            "keywords": keywords, "timeframe": timeframe,
            "geo": if geo.is_empty() { "worldwide".to_string() } else { geo },
            "resolution": resolution, "hl": hl, "category": category,
            "gprop": if gprop.is_empty() { "web".to_string() } else { gprop },
            "share_basis": "Rows are sorted by the highest value across the requested keywords; share_pct uses the first keyword. Values are relative 0-100 within this request.",
            "regions_returned": rows_total, "total_rows": rows_total,
            "rows": rows,
            "reason": if rows_total == 0 { Some("Google returned no regional breakdown (low search volume or unsupported resolution for this geo).".to_string()) } else { None },
            "insight": if rows.is_empty() { "No regional data.".to_string() } else {
                format!("Top region: {} (index {:.0}, {:.1}% of the returned total){}", rows[0]["name"].as_str().unwrap_or(""), data.rows[0].value, rows[0]["share_pct"].as_f64().unwrap_or(0.0), if rows_total > limit { format!("; showing top {limit} of {rows_total} regions") } else { String::new() })
            },
        }))
    }

    pub async fn suggest_keywords(&self, ctx: &CallCtx, args: SuggestKeywordsArgs) -> Result<Value> {
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let geo = clean_geo(&args.geo)?;
        let hl = self.hl(&geo);
        let items = trends::suggestions(&self.engine, ctx, &keyword, &hl).await?;
        let entities: Vec<Value> = items
            .iter()
            .map(|s| json!({"title": s.title, "type": s.entity_type, "mid": s.mid}))
            .collect();
        Ok(json!({
            "keyword": keyword, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "count": entities.len(), "entities": entities,
            "reason": if entities.is_empty() { Some("No Google Trends entity suggestions were returned; the phrase may be too new or too specific.".to_string()) } else { None },
            "note": "Several distinct entities can share a phrase (for example Apple the company vs the fruit). Pick the matching mid when you need Google Trends to disambiguate, or use a more specific phrase everywhere else.",
        }))
    }

    pub async fn list_categories(&self, ctx: &CallCtx, args: ListCategoriesArgs) -> Result<Value> {
        let geo = clean_geo(&args.geo)?;
        let limit = clean_limit(ctx, args.limit, 1, 500, "limit") as usize;
        let hl = self.hl(&geo);
        let all = trends::categories(&self.engine, ctx, &hl).await?;
        let needle = normalize_query(&args.search);
        let mut matched: Vec<&trends::Category> = all
            .iter()
            .filter(|c| {
                needle.is_empty()
                    || normalize_query(&c.name).contains(&needle)
                    || normalize_query(&c.path).contains(&needle)
            })
            .collect();
        let total = matched.len();
        // Parent categories first so an LLM can pick a broad id, then children.
        matched.sort_by(|a, b| a.depth.cmp(&b.depth).then(a.id.cmp(&b.id)));
        let categories: Vec<Value> = matched
            .iter()
            .take(limit)
            .map(|c| json!({"id": c.id, "name": c.name, "path": c.path, "depth": c.depth}))
            .collect();
        Ok(json!({
            "search": args.search, "hl": hl, "total": total, "returned": categories.len(), "categories": categories,
            "note": if total > limit { format!("Showing {limit} of {total} matching categories; refine search to narrow.") } else { "Pass id as category to other Trends tools; 0 means all categories.".to_string() },
        }))
    }

    pub async fn trending_now(&self, ctx: &CallCtx, args: TrendingNowArgs) -> Result<Value> {
        let geo = clean_geo(if args.geo.trim().is_empty() {
            "US"
        } else {
            args.geo.trim()
        })?;
        if geo.is_empty() {
            return Err(AppError::validation(
                "trending_now requires a country code like 'US' or a US state like 'US-CA'",
            ));
        }
        let max_articles = clean_limit(ctx, args.max_articles, 0, 10, "max_articles") as usize;
        let limit = clean_limit(ctx, args.limit, 1, 100, "limit") as usize;
        let items = trends::trending_now(&self.engine, ctx, &geo).await?;
        let total = items.len();
        let filter_words: Vec<String> = args
            .topic_filter
            .split_whitespace()
            .map(fold)
            .filter(|w| !w.is_empty())
            .collect();
        let matches = |t: &TrendingItem| -> bool {
            if filter_words.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {}",
                t.title,
                t.articles
                    .iter()
                    .filter_map(|a| a.title.as_deref())
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let hay = fold(&hay);
            filter_words.iter().all(|w| hay.contains(w))
        };
        let filtered: Vec<&TrendingItem> = items.iter().filter(|t| matches(t)).collect();
        let trends: Vec<Value> = filtered.iter().take(limit).map(|t| {
            let suspects = suspect_reason(&t.title);
            let angle = classify_angle_localized(&t.title, "en-US");
            json!({
                "title": t.title,
                "angle": angle,
                "approx_traffic": t.approx_traffic,
                "traffic_label": t.traffic_label,
                "link": t.link,
                "published": t.published,
                "description": t.description,
                "articles": t.articles.iter().take(max_articles).map(|a| json!({"title": a.title, "url": a.url, "source": a.source})).collect::<Vec<_>>(),
                "suspect": suspects.is_some(),
                "suspect_reason": suspects,
            })
        }).collect();
        Ok(json!({
            "geo": geo, "feed_items": total, "matched": filtered.len(), "returned": trends.len(),
            "topic_filter": if args.topic_filter.trim().is_empty() { None } else { Some(args.topic_filter.clone()) },
            "trends": trends,
            "reason": if total == 0 { Some("Google Trends returned no realtime feed items for this geo (the feed may be unavailable for some countries).".to_string()) }
                else if filtered.is_empty() { Some(format!("None of the {total} feed items matched every word in topic_filter.")) } else { None },
            "insight": if trends.is_empty() { "No realtime trends to report.".to_string() } else {
                format!("{total} realtime trends for {geo}; showing {}. Traffic labels are approximate and feed membership changes hourly; newsjack only with a differentiated, verified angle.", trends.len())
            },
            "note": "Realtime feeds cover roughly the last 24 hours and include entertainment/sports/weather; high traffic is not the same as commercial intent.",
        }))
    }

    // ------------------------------------------------------------ seasonality / channels / forecast

    pub async fn seasonality(&self, ctx: &CallCtx, args: SeasonalityArgs) -> Result<Value> {
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let geo = clean_geo(&args.geo)?;
        let hl = self.hl(&geo);
        let query = TrendQuery::new(vec![keyword.clone()], "today 5-y", geo.clone(), 0, "");
        let before_misses = ctx.cache_misses();
        let before_stale = ctx.stale_hits();
        let series = trends::interest_over_time(&self.engine, ctx, &query, &hl).await?;
        let fresh = ctx.cache_misses() > before_misses && ctx.stale_hits() == before_stale;
        let dates: Vec<String> = series.points.iter().map(|p| p.date.clone()).collect();
        let values: Vec<f64> = series
            .points
            .iter()
            .map(|p| p.values.first().copied().unwrap_or(0.0))
            .collect();
        if fresh && !series.points.is_empty() {
            let s = summarize(&dates, &values, 1826.0);
            let payload = json!({"direction": s.direction, "direction_now": s.direction_now, "mean": s.mean, "latest": s.latest, "lifecycle": s.lifecycle.stage, "source_timeframe": "today 5-y"});
            let _ = self.engine.db().record_observation(
                "interest",
                &keyword,
                Some(&keyword),
                &geo,
                Some(&series.resolved_time),
                now_unix(),
                &payload,
            );
        }
        let mut out = seasonality(&dates, &values);
        if let Some(obj) = out.as_object_mut() {
            obj.insert("keyword".into(), json!(keyword));
            obj.insert(
                "geo".into(),
                json!(if geo.is_empty() {
                    "worldwide".to_string()
                } else {
                    geo
                }),
            );
            obj.insert("hl".into(), json!(hl));
            obj.insert("timeframe".into(), json!("today 5-y"));
            obj.insert("resolved_time".into(), json!(series.resolved_time));
            obj.insert("points".into(), json!(series.points.len()));
            obj.insert("reason".into(), obj.get("reason").cloned().unwrap_or(Value::Null));
        }
        Ok(out)
    }

    pub async fn compare_channels(&self, ctx: &CallCtx, args: CompareChannelsArgs) -> Result<Value> {
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let geo = clean_geo(&args.geo)?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let hl = self.hl(&geo);
        let channels: [(&str, &str, &str); 5] = [
            ("web", "", "long-form guide, landing page or original data study"),
            (
                "youtube",
                "youtube",
                "video tutorial or explainer; embed it and repurpose clips as Shorts",
            ),
            (
                "news",
                "news",
                "dated newsjacking piece with primary sources and a local angle",
            ),
            (
                "images",
                "images",
                "visual how-to, comparison table or original charts/screenshots",
            ),
            (
                "shopping",
                "froogle",
                "buying guide or product comparison with a specs/price table",
            ),
        ];
        let mut results = serde_json::Map::new();
        let mut errors = Vec::new();
        let mut scored: Vec<(String, f64, SeriesSummary)> = Vec::new();
        let mut skipped_reason: Option<String> = None;
        for (name, gprop, format_hint) in channels {
            if let Some(reason) = &skipped_reason {
                results.insert(name.to_string(), json!({"skipped": true, "reason": reason}));
                continue;
            }
            let query = TrendQuery::new(vec![keyword.clone()], timeframe.clone(), geo.clone(), 0, gprop);
            let before_misses = ctx.cache_misses();
            let before_stale = ctx.stale_hits();
            match trends::interest_over_time(&self.engine, ctx, &query, &hl).await {
                Ok(series) => {
                    let fresh = ctx.cache_misses() > before_misses && ctx.stale_hits() == before_stale;
                    let dates: Vec<String> = series.points.iter().map(|p| p.date.clone()).collect();
                    let values: Vec<f64> = series
                        .points
                        .iter()
                        .map(|p| p.values.first().copied().unwrap_or(0.0))
                        .collect();
                    let s = summarize(&dates, &values, timeframe_days(&timeframe));
                    if fresh && !series.points.is_empty() {
                        let payload = json!({"direction": s.direction, "direction_now": s.direction_now, "mean": s.mean, "latest": s.latest, "slope_30d_pct": s.slope_30d_pct, "lifecycle": s.lifecycle.stage, "gprop": gprop, "source_timeframe": timeframe});
                        let _ = self.engine.db().record_observation(
                            "channel",
                            &keyword,
                            Some(&keyword),
                            &geo,
                            Some(&timeframe),
                            now_unix(),
                            &payload,
                        );
                    }
                    let growth = s.growth_3m.unwrap_or(0.0).clamp(-80.0, 120.0);
                    let score = s.slope_30d_pct + 0.25 * growth;
                    let has_data = s.points > 0 && s.mean > 0.5;
                    if has_data {
                        scored.push((name.to_string(), score, s.clone()));
                    }
                    results.insert(name.to_string(), json!({
                        "label": name, "gprop": if gprop.is_empty() { "web" } else { gprop },
                        "format_hint": format_hint,
                        "mean": s.mean, "latest": s.latest, "direction": s.direction, "direction_now": s.direction_now,
                        "slope_30d_pct": s.slope_30d_pct, "growth_3m": s.growth_3m, "growth_12m": s.growth_12m,
                        "lifecycle": s.lifecycle, "momentum_score": round1(score), "thin_data": s.thin_data,
                        "has_data": has_data, "summary": s,
                    }));
                }
                Err(err) => {
                    let rate = is_rate_limited(&err);
                    if rate {
                        skipped_reason = Some(err.to_string());
                    }
                    errors.push(json!({"channel": name, "error": err.to_string(), "rate_limited": rate, "retry_after_s": retry_after_s(&err)}));
                    results.insert(
                        name.to_string(),
                        json!({"error": err.to_string(), "rate_limited": rate}),
                    );
                }
            }
        }
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let best = scored.first().filter(|(_, score, _)| *score > 0.0);
        let (fastest, momentum, format_hint, insight) = match best {
            Some((name, score, s)) => {
                let hint = results
                    .get(name)
                    .and_then(|v| v.get("format_hint"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                (
                    Some(name.clone()),
                    "growing".to_string(),
                    hint,
                    format!(
                        "{name} has the strongest momentum (+{:.1}% per 30 days, momentum score {score:.1}, lifecycle {}){}. Separate 0-100 scales: compare growth, never mean levels.",
                        s.slope_30d_pct,
                        s.lifecycle.stage,
                        if name == "youtube" {
                            " — video demand is leading"
                        } else if name == "news" {
                            " — news attention is leading"
                        } else if name == "shopping" {
                            " — shopping intent is leading"
                        } else if name == "images" {
                            " — visual research is leading"
                        } else {
                            ""
                        }
                    ),
                )
            }
            None => (
                None,
                if scored.is_empty() {
                    "no_data".to_string()
                } else {
                    "all_declining".to_string()
                },
                "refresh existing content or wait for a new hook; no channel is growing right now"
                    .to_string(),
                if scored.is_empty() {
                    "No channel returned measurable interest; check the keyword, geo and timeframe."
                        .to_string()
                } else {
                    "Every channel with data is flat or falling; prefer updating existing coverage over publishing new content.".to_string()
                },
            ),
        };
        Ok(json!({
            "keyword": keyword, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "timeframe": timeframe, "channels": results, "fastest_channel": fastest, "momentum": momentum,
            "format_hint": format_hint, "insight": insight, "errors": errors,
            "scale_note": "Each channel uses its own 0-100 scale and separate request; compare growth figures, never mean levels across channels.",
        }))
    }

    pub async fn forecast_interest(&self, ctx: &CallCtx, args: ForecastInterestArgs) -> Result<Value> {
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let geo = clean_geo(&args.geo)?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let horizon_days = clean_limit(ctx, args.horizon_days, 7, 180, "horizon_days") as i64;
        if matches!(timeframe.as_str(), "now 1-H" | "now 4-H" | "now 1-d" | "now 7-d") {
            return Err(AppError::validation(
                "forecast_interest needs a history window of at least 'today 1-m'; use today 12-m or today 5-y for a meaningful forecast",
            ));
        }
        let hl = self.hl(&geo);
        let query = TrendQuery::new(vec![keyword.clone()], timeframe.clone(), geo.clone(), 0, "");
        let series = trends::interest_over_time(&self.engine, ctx, &query, &hl).await?;
        let dates: Vec<String> = series.points.iter().map(|p| p.date.clone()).collect();
        let values: Vec<f64> = series
            .points
            .iter()
            .map(|p| p.values.first().copied().unwrap_or(0.0))
            .collect();
        let summary = summarize(&dates, &values, timeframe_days(&timeframe));
        let result = forecast(&dates, &values, horizon_days);
        let history: Vec<Value> = dates
            .iter()
            .zip(values.iter())
            .rev()
            .take(30)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|(d, v)| json!({"date": d, "value": round1(*v)}))
            .collect();
        let reason = if result.is_none() {
            Some("At least 5 dated data points are required to fit a forecast; this series has too few (zero-interest weeks are hidden by Google).".to_string())
        } else {
            None
        };
        let forecast_json = result.as_ref().map(|f| json!({
            "method": f.method, "horizon_days": f.horizon_days, "step_days": f.step_days,
            "points": f.points, "residual_std": f.residual_std, "confidence": f.confidence, "caveat": f.caveat,
        }));
        let direction = result.as_ref().and_then(|f| f.points.last()).map(|p| {
            let last_hist = values.last().copied().unwrap_or(0.0);
            if last_hist <= 0.0 {
                "stable".to_string()
            } else if p.value > last_hist * 1.05 {
                "rising".to_string()
            } else if p.value < last_hist * 0.95 {
                "falling".to_string()
            } else {
                "flat".to_string()
            }
        });
        let insight = match &result {
            Some(f) => {
                let last = f.points.last().unwrap();
                format!(
                    "Model expects about {:.0}/100 by {} (80% band {:.0}-{:.0}), versus the latest actual {:.0}. Confidence: {} on residual error {:.1}. This is a model of relative interest, not search volume.",
                    last.value,
                    last.date,
                    last.lower,
                    last.upper,
                    values.last().copied().unwrap_or(0.0),
                    f.confidence,
                    f.residual_std
                )
            }
            None => "Not enough dated points to forecast.".into(),
        };
        Ok(json!({
            "keyword": keyword, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "timeframe": timeframe, "resolved_time": series.resolved_time,
            "forecast": forecast_json, "forecast_direction": direction,
            "history_summary": summary, "recent_history": history, "reason": reason, "insight": insight,
        }))
    }

    // ------------------------------------------------------------ question mining

    pub async fn mine_questions(&self, ctx: &CallCtx, args: MineQuestionsArgs) -> Result<Value> {
        let seed = clean_keyword(&args.seed, "seed")?;
        let geo = clean_geo(&args.geo)?;
        let limit = clean_limit(ctx, args.limit, 1, 100, "limit") as usize;
        let hl = self.hl(&geo);
        let (lang, prefix_pairs) = question_prefixes(&hl);
        let localized = crate::text::local_prefixes(lang).is_some();
        let language_note = unsupported_language_note(&hl);

        #[derive(Default)]
        struct Acc {
            text: String,
            angle: Option<&'static str>,
            prefixes: Vec<String>,
            first_order: usize,
        }
        let mut acc: HashMap<String, Acc> = HashMap::new();
        let mut errors = Vec::new();
        let mut successes = 0usize;
        let mut order = 0usize;
        let mut aborted: Option<String> = None;

        let mut queries: Vec<(String, Option<&'static str>)> = vec![(seed.clone(), None)];
        for (prefix, angle) in &prefix_pairs {
            queries.push((format!("{prefix} {seed}"), Some(angle)));
        }
        for (q, prefix_angle) in &queries {
            if aborted.is_some() {
                break;
            }
            match autocomplete::suggest(&self.engine, ctx, q, &geo).await {
                Ok(res) => {
                    successes += 1;
                    for s in res.suggestions {
                        let text = s.trim().to_string();
                        if text.is_empty() || text.chars().count() > 160 {
                            continue;
                        }
                        let norm = fold(&normalize_query(&text));
                        if norm.is_empty() {
                            continue;
                        }
                        // For "vs" / prefix queries, keep suggestions that are question-shaped or
                        // actually comparison-shaped; the bare seed's suggestions are filtered harder.
                        let angle_hint_angle = prefix_angle.or_else(|| classify_angle_localized(&text, &hl));
                        let question_like = is_question(&text, &hl)
                            || angle_hint_angle == Some("comparison")
                            || prefix_angle.is_some();
                        if !question_like {
                            continue;
                        }
                        let entry = acc.entry(norm).or_insert_with(|| {
                            order += 1;
                            Acc {
                                text: text.clone(),
                                angle: angle_hint_angle,
                                prefixes: Vec::new(),
                                first_order: order,
                            }
                        });
                        if entry.angle.is_none() {
                            entry.angle = angle_hint_angle;
                        }
                        // Record which prefix produced it ("seed" for the un-prefixed call).
                        let prefix_label = q
                            .strip_suffix(&seed)
                            .map(|p| p.trim().to_string())
                            .filter(|p| !p.is_empty())
                            .unwrap_or_else(|| "seed".into());
                        if !entry.prefixes.contains(&prefix_label) {
                            entry.prefixes.push(prefix_label);
                        }
                    }
                }
                Err(err) => {
                    let rate = is_rate_limited(&err);
                    errors.push(json!({"query": q, "error": err.to_string(), "rate_limited": rate, "retry_after_s": retry_after_s(&err)}));
                    if rate {
                        aborted = Some(err.to_string());
                    }
                    if !matches!(err, AppError::RateLimited { .. } | AppError::Upstream { .. }) {
                        // Decode/validation errors also stop the run; retrying 15 more times is wasteful.
                        aborted = Some(err.to_string());
                    }
                }
            }
        }
        if successes == 0 && !errors.is_empty() {
            return Err(AppError::upstream(
                "Google Autocomplete",
                format!(
                    "question mining failed for every prefix: {}",
                    errors[0]["error"].as_str().unwrap_or("unknown error")
                ),
            ));
        }
        let mut questions: Vec<Value> = acc
            .into_values()
            .map(|a| {
                let hits = a.prefixes.iter().filter(|p| p.as_str() != "seed").count().max(1);
                let (realness, reasons) = question_realness(&a.text, &seed, hits);
                let angle = a
                    .angle
                    .or_else(|| classify_angle_localized(&a.text, &hl))
                    .unwrap_or("how-to");
                json!({
                    "question": a.text, "angle": angle,
                    "prefixes": a.prefixes,
                    "realness_score": round1(realness),
                    "realness_reasons": reasons,
                    "weak": realness < 1.5,
                    "source": "autocomplete",
                    "_order": a.first_order,
                })
            })
            .collect();
        questions.sort_by(|a, b| {
            let ra = a["realness_score"].as_f64().unwrap_or(0.0);
            let rb = b["realness_score"].as_f64().unwrap_or(0.0);
            rb.partial_cmp(&ra)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a["_order"].as_u64().cmp(&b["_order"].as_u64()))
        });
        let total_found = questions.len();
        let weak_total = questions
            .iter()
            .filter(|q| q["weak"].as_bool().unwrap_or(false))
            .count();
        for q in questions.iter_mut() {
            if let Some(obj) = q.as_object_mut() {
                obj.remove("_order");
            }
        }
        questions.truncate(limit);
        let returned_strong = questions
            .iter()
            .filter(|q| !q["weak"].as_bool().unwrap_or(false))
            .count();
        let returned_weak = questions.len().saturating_sub(returned_strong);
        let by_angle: BTreeMap<String, usize> = crate::service::count_by(
            &questions
                .iter()
                .filter_map(|q| q.get("angle").and_then(Value::as_str).map(String::from))
                .collect::<Vec<_>>(),
            |a| Some(a.clone()),
        );
        Ok(json!({
            "seed": seed, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "prefix_language": lang, "localized_prefixes": localized,
            "prefixes_used": prefix_pairs.len(),
            "language_note": language_note,
            "total_found": total_found, "returned": questions.len(), "weak_count": weak_total,
            "angles": by_angle,
            "questions": questions,
            "errors": errors,
            "aborted_reason": aborted,
            "realness_note": "realness_score is a small heuristic (verb present, specificity beyond the seed, appears under multiple prefixes, long-tail). weak=true items can still be useful phrasing but make thin FAQ headings.",
            "returned_strong": returned_strong, "returned_weak": returned_weak,
            "insight": if total_found == 0 {
                "No question-shaped Autocomplete suggestions were returned. Try a shorter, more popular seed in the market's language.".to_string()
            } else {
                format!("Found {total_found} unique question-shaped suggestions from {} prefix call(s); returning {} ({} strong, {} weak). Sorted by realness, not search volume; validate the topic and check interest_over_time before committing to a headline.", prefix_pairs.len(), questions.len(), returned_strong, returned_weak)
            },
        }))
    }

    // ------------------------------------------------------------ discover_topics

    pub async fn discover_topics(&self, ctx: &CallCtx, args: DiscoverTopicsArgs) -> Result<Value> {
        let seeds = clean_keywords(&args.seed_keywords, 1, 5, "seed_keywords")?;
        let geo = clean_geo(&args.geo)?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let category = clean_category(args.category)?;
        let gprop = clean_gprop(&args.gprop)?;
        let max_per_seed = clean_limit(ctx, args.max_per_seed, 1, 50, "max_per_seed") as usize;
        let site_queries = clean_site_queries(&args.site_queries)?;
        let hl = self.hl(&geo);

        #[derive(Clone)]
        struct SeedState {
            seed: String,
            trend: Option<SeriesSummary>,
            trend_error: Option<Value>,
            related_error: Option<Value>,
            top_count: usize,
            rising_count: usize,
            breakout_count: usize,
            status: &'static str,
        }
        #[derive(Clone)]
        struct Cand {
            query: String,
            kind: &'static str, // breakout | rising | evergreen
            value: Option<f64>,
            formatted_value: Option<String>,
            angle: Option<&'static str>,
            seeds: Vec<String>,
            lists: Vec<String>,
            signal_pts: f64,
            momentum_pts: f64,
            lifecycle_pts: f64,
            intent_pts: f64,
            long_tail_pts: f64,
            off_topic: bool,
            is_question: bool,
            order: usize,
        }

        let mut states: Vec<SeedState> = Vec::new();
        let mut cands: HashMap<String, Cand> = HashMap::new();
        let mut filtered_out: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut all_questions: Vec<Value> = Vec::new();
        let mut seen_questions: HashSet<String> = HashSet::new();
        let mut order = 0usize;
        let mut blocked: Option<(String, Option<u64>)> = None;

        for seed in &seeds {
            let mut state = SeedState {
                seed: seed.clone(),
                trend: None,
                trend_error: None,
                related_error: None,
                top_count: 0,
                rising_count: 0,
                breakout_count: 0,
                status: "ok",
            };
            if let Some((reason, retry)) = &blocked {
                state.status = "skipped";
                state.trend_error =
                    Some(json!({"error": reason, "rate_limited": true, "retry_after_s": retry}));
                state.related_error = Some(
                    json!({"error": "skipped after an earlier Google Trends rate limit", "rate_limited": true, "retry_after_s": retry}),
                );
                states.push(state);
                continue;
            }
            // 1) Trend summary on the same window as the related queries, so the explore
            // bundle (widget tokens) is shared and one fewer Google Trends request is needed.
            let trend_query = TrendQuery::new(
                vec![seed.clone()],
                timeframe.clone(),
                geo.clone(),
                category,
                gprop.clone(),
            );
            match self.fetch_series(ctx, &trend_query, &hl).await {
                Ok((series, summaries)) => {
                    state.trend = summaries.into_iter().next().map(|(_, s)| s);
                    let _ = series;
                }
                Err(err) => {
                    let rate = is_rate_limited(&err);
                    state.trend_error = Some(error_json(&err));
                    state.status = "partial";
                    errors.push(stage_error("interest_over_time", Some(seed), &err));
                    if rate {
                        blocked = Some((err.to_string(), retry_after_s(&err)));
                        // Still give related a chance? The lane is cooling down, so it would fail
                        // fast; skip it and mark the seed partial.
                        state.related_error = Some(
                            json!({"error": "skipped after Google Trends rate limit", "rate_limited": true, "retry_after_s": retry_after_s(&err)}),
                        );
                        state.status = "partial";
                        states.push(state);
                        continue;
                    }
                }
            }
            // 2) related queries on the requested window.
            let rq = match self
                .fetch_related_raw(ctx, seed, &timeframe, &geo, category, &gprop, &hl)
                .await
            {
                Ok(rq) => rq,
                Err(err) => {
                    let rate = is_rate_limited(&err);
                    state.related_error = Some(error_json(&err));
                    state.status = "partial";
                    errors.push(stage_error("related_queries", Some(seed), &err));
                    if rate {
                        blocked = Some((err.to_string(), retry_after_s(&err)));
                    }
                    states.push(state);
                    continue;
                }
            };
            state.top_count = rq.top.len().min(max_per_seed);
            state.rising_count = rq.rising.len().min(max_per_seed);
            state.breakout_count = rq
                .rising
                .iter()
                .take(max_per_seed)
                .filter(|i| i.is_breakout)
                .count();

            let slope = state.trend.as_ref().map(|s| s.slope_30d_pct);
            let thin = state.trend.as_ref().map(|s| s.thin_data).unwrap_or(false);
            let momentum_pts = match slope {
                Some(v) => ((v.clamp(-15.0, 30.0) + 15.0) / 45.0 * 25.0).clamp(0.0, 25.0),
                None => 10.0,
            };
            let lifecycle_pts = match state.trend.as_ref().map(|s| s.lifecycle.stage.as_str()) {
                Some("emerging") | Some("accelerating") => 15.0,
                Some("evergreen") => 10.0,
                Some("peaking") => 8.0,
                Some("unknown") => 8.0,
                Some("volatile") => 5.0,
                Some("declining") | Some("dormant") => 0.0,
                None => 8.0,
                Some(_) => 8.0,
            };
            let multiword_seed = content_tokens(seed).len() >= 2;

            let mut lists: Vec<(&str, &Vec<RelatedItem>, bool)> =
                vec![("top", &rq.top, false), ("rising", &rq.rising, true)];
            for (list_name, items, rising) in lists.drain(..) {
                for item in items.iter().take(max_per_seed) {
                    let query = item.query.trim().to_string();
                    let norm = normalize_query(&query);
                    if norm.is_empty() || norm == normalize_query(seed) {
                        continue;
                    }
                    if let Some(reason) = suspect_reason(&query) {
                        filtered_out.push(json!({"query": query, "seed": seed, "list": list_name, "reason": reason, "value": item.value, "formatted_value": item.formatted_value}));
                        continue;
                    }
                    let angle = classify_angle_localized(&query, &hl);
                    let off_topic = multiword_seed && off_topic_score(&query, seed) >= 1.0;
                    let kind: &'static str = if rising && item.is_breakout {
                        "breakout"
                    } else if rising {
                        "rising"
                    } else {
                        "evergreen"
                    };
                    let signal_pts = if kind == "breakout" {
                        35.0
                    } else if kind == "rising" {
                        22.0 + (item.value.unwrap_or(0.0).max(0.0) / 30.0).min(8.0)
                    } else {
                        10.0 + (item.value.unwrap_or(0.0).max(0.0) / 12.5).min(8.0)
                    };
                    let intent_pts = match angle {
                        Some("how-to") | Some("comparison") => 10.0,
                        Some("definition") | Some("verdict") | Some("listicle") => 8.0,
                        Some("news") => 7.0,
                        None => 4.0,
                        _ => 4.0,
                    };
                    let long_tail_pts = match word_count(&query) {
                        0..=1 => 1.0,
                        2 => 3.0,
                        3..=5 => 5.0,
                        _ => 4.0,
                    };
                    let q_is_question = is_question(&query, &hl);

                    if let Some(existing) = cands.get_mut(&norm) {
                        if !existing
                            .seeds
                            .iter()
                            .any(|s| normalize_query(s) == normalize_query(seed))
                        {
                            existing.seeds.push(seed.clone());
                        }
                        if !existing.lists.iter().any(|l| l == list_name) {
                            existing.lists.push(list_name.to_string());
                        }
                        if kind == "breakout" && existing.kind != "breakout" {
                            existing.kind = "breakout";
                            existing.value = item.value;
                            existing.formatted_value = item.formatted_value.clone();
                        } else if existing.kind == "rising" && kind == "rising" {
                            existing.value =
                                Some(existing.value.unwrap_or(0.0).max(item.value.unwrap_or(0.0)));
                            if existing.formatted_value.is_none() {
                                existing.formatted_value = item.formatted_value.clone();
                            }
                        } else if existing.value.is_none() {
                            existing.value = item.value;
                            existing.formatted_value = item.formatted_value.clone();
                        }
                        existing.signal_pts = existing.signal_pts.max(signal_pts);
                        existing.momentum_pts = existing.momentum_pts.max(momentum_pts);
                        existing.lifecycle_pts = existing.lifecycle_pts.max(lifecycle_pts);
                        existing.off_topic = existing.off_topic && off_topic;
                    } else {
                        // On a thin seed series, do not let a neutral lifecycle score outrank a real one.
                        let mom = if thin { momentum_pts * 0.6 } else { momentum_pts };
                        order += 1;
                        cands.insert(
                            norm,
                            Cand {
                                query,
                                kind,
                                value: item.value,
                                formatted_value: item.formatted_value.clone(),
                                angle,
                                seeds: vec![seed.clone()],
                                lists: vec![list_name.to_string()],
                                signal_pts,
                                momentum_pts: mom,
                                lifecycle_pts,
                                intent_pts,
                                long_tail_pts,
                                off_topic,
                                is_question: q_is_question,
                                order,
                            },
                        );
                    }
                }
            }
            // Questions from related queries (rising first).
            for (source, items) in [("rising", &rq.rising), ("top", &rq.top)] {
                for item in items {
                    if suspect_reason(&item.query).is_some() || !is_question(&item.query, &hl) {
                        continue;
                    }
                    let key = fold(&normalize_query(&item.query));
                    if key.is_empty() || !seen_questions.insert(key) {
                        continue;
                    }
                    all_questions.push(json!({
                        "question": item.query, "seed": seed, "source": source,
                        "angle": classify_angle_localized(&item.query, &hl).unwrap_or("how-to"),
                        "is_breakout": if source == "rising" { Some(item.is_breakout) } else { None },
                        "formatted_value": item.formatted_value,
                    }));
                    if all_questions.len() >= 30 {
                        break;
                    }
                }
                if all_questions.len() >= 30 {
                    break;
                }
            }
            states.push(state);
        }

        // Annotate shared level shifts across seed trends.
        let mut trend_pairs: Vec<(String, SeriesSummary)> = states
            .iter()
            .filter_map(|s| s.trend.clone().map(|t| (s.seed.clone(), t)))
            .collect();
        crate::analytics::annotate_shared_shifts(&mut trend_pairs);
        for (seed, summary) in &trend_pairs {
            if let Some(state) = states.iter_mut().find(|s| s.seed == *seed) {
                state.trend = Some(summary.clone());
            }
        }

        // Score and rank candidates.
        let mut ranked: Vec<(f64, &'static str, usize, Value)> = Vec::new();
        let mut coverage_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut excluded_covered = 0usize;
        for cand in cands.values() {
            let recurrence_pts = (cand.seeds.len().min(3).saturating_sub(1) as f64) * 5.0;
            let off_topic_penalty = if cand.off_topic { 15.0 } else { 0.0 };
            let raw_score = cand.signal_pts
                + cand.momentum_pts
                + cand.lifecycle_pts
                + recurrence_pts
                + cand.intent_pts
                + cand.long_tail_pts
                - off_topic_penalty;
            let score = round1(raw_score.clamp(0.0, 100.0));
            let (coverage, matched) = coverage_of(&cand.query, &site_queries);
            *coverage_counts.entry(coverage.clone()).or_insert(0) += 1;
            if args.exclude_covered && coverage == "covered" {
                excluded_covered += 1;
                continue;
            }
            let hint = angle_hint(cand.angle);
            let mut breakdown = vec![
                json!({"component": "signal", "points": round1(cand.signal_pts), "max": 35, "reason": match cand.kind {
                    "breakout" => "Google marks this rising query as Breakout (>5000% growth); size is unknown.",
                    "rising" => "Rising related query; points scale with reported growth.",
                    _ => "Top related query; points scale with relative interest.",
                }}),
                json!({"component": "seed_momentum", "points": round1(cand.momentum_pts), "max": 25, "reason": "Recent slope of the seed's 12-month interest (per 30 days), mapped to 0-25; neutral 10 when trend context was unavailable."}),
                json!({"component": "seed_lifecycle", "points": round1(cand.lifecycle_pts), "max": 15, "reason": "Lifecycle stage of the seed: accelerating/emerging 15, evergreen 10, peaking/unknown 8, volatile 5, declining/dormant 0, unavailable 8."}),
                json!({"component": "recurrence", "points": round1(recurrence_pts), "max": 10, "reason": format!("Appears under {} seed(s); +5 per seed beyond the first, up to 10.", cand.seeds.len())}),
                json!({"component": "intent", "points": round1(cand.intent_pts), "max": 10, "reason": format!("Content angle: {}.", cand.angle.unwrap_or("unclassified"))}),
                json!({"component": "long_tail", "points": round1(cand.long_tail_pts), "max": 5, "reason": format!("{} words: longer queries are more specific and easier to own.", word_count(&cand.query))}),
            ];
            if cand.off_topic {
                breakdown.push(json!({"component": "off_topic_penalty", "points": -15.0, "max": 0, "reason": "Shares no content word with the multi-word seed; could be adjacent or unrelated, verify before writing."}));
            }
            ranked.push((score, cand.kind, cand.order, json!({
                "query": cand.query, "type": cand.kind, "score": score, "score_breakdown": breakdown,
                "angle": cand.angle, "title_angle": hint.0, "evidence_type": hint.1,
                "value": cand.value, "formatted_value": cand.formatted_value,
                "is_question": cand.is_question, "off_topic": cand.off_topic,
                "seeds": cand.seeds, "lists": cand.lists, "appears_under_seed_count": cand.seeds.len(),
                "coverage": coverage, "coverage_matched": matched,
                "verify_with": "interest_over_time or validate_topic; rising/breakout values are growth, not size",
            })));
        }
        ranked.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| kind_rank(a.1).cmp(&kind_rank(b.1)))
                .then(a.2.cmp(&b.2))
        });
        let total_candidates = ranked.len();
        let cap = (seeds.len() * max_per_seed).clamp(10, 100);
        let ranked_json: Vec<Value> = ranked.into_iter().take(cap).map(|(_, _, _, v)| v).collect();
        let seed_reports: Vec<Value> = states.iter().map(|s| json!({
            "seed": s.seed, "status": s.status, "trend": s.trend, "trend_error": s.trend_error, "related_error": s.related_error,
            "top_queries": s.top_count, "rising_queries": s.rising_count, "breakouts": s.breakout_count,
        })).collect();
        let insight = if ranked_json.is_empty() {
            "No related-query candidates survived. Check errors (rate limits or not enough data) or start from a broader seed with a longer timeframe.".to_string()
        } else {
            let top = &ranked_json[0];
            format!(
                "{} candidates ranked; top pick is \"{}\" ({}, score {:.0}, coverage {}). Start with 1-2 seeds, then validate the top one or two with validate_topic before writing. {}",
                total_candidates,
                top["query"].as_str().unwrap_or(""),
                top["type"].as_str().unwrap_or(""),
                top["score"].as_f64().unwrap_or(0.0),
                top["coverage"].as_str().unwrap_or("unknown"),
                SCORE_NOTE
            )
        };
        Ok(json!({
            "seeds": seeds, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "timeframe": timeframe, "trend_timeframe": timeframe, "category": category,
            "gprop": if gprop.is_empty() { "web".to_string() } else { gprop },
            "seed_reports": seed_reports,
            "ranked": ranked_json, "total_candidates": total_candidates, "returned": ranked_json.len(),
            "filtered_out": filtered_out, "filtered_out_count": filtered_out.len(),
            "questions": all_questions,
            "coverage_counts": coverage_counts, "excluded_covered": excluded_covered,
            "errors": errors, "rate_limited": blocked.as_ref().map(|(r, _)| r.clone()),
            "score_note": SCORE_NOTE,
            "title_angles": "Every candidate carries an angle, a title_angle and the evidence type a strong piece needs. Rising/breakout items have no size figure; check one with validate_topic or interest_over_time.",
            "budget_note": "Trend and related queries share one explore bundle: 3 Google Trends requests per seed after the first (the first seed also opens a cookie session). Start with one seed; lifecycle is only classified on windows of 6+ months.",
            "insight": insight,
        }))
    }

    // ------------------------------------------------------------ aeo_opportunities

    pub async fn aeo_opportunities(&self, ctx: &CallCtx, args: AeoOpportunitiesArgs) -> Result<Value> {
        let seeds = clean_keywords(&args.seeds, 1, 5, "seeds")?;
        let geo = clean_geo(&args.geo)?;
        let timeframe = clean_timeframe(&args.timeframe)?;
        let limit = clean_limit(ctx, args.limit, 1, 25, "limit") as usize;
        let prefix_budget = clean_limit(ctx, args.prefix_budget, 1, 15, "prefix_budget") as usize;
        let site_queries = clean_site_queries(&args.site_queries)?;
        let hl = self.hl(&geo);
        let prefixes = composite_prefixes(&hl, prefix_budget);
        let lang = hl.split('-').next().unwrap_or("en").to_ascii_lowercase();
        let language_note = unsupported_language_note(&hl);
        let news_geo = if geo.is_empty() {
            "US".to_string()
        } else {
            geo.clone()
        };
        let wiki_lang = crate::service::wiki_lang_for_geo(&geo);

        #[derive(Default)]
        struct Cluster {
            questions: Vec<String>,
            seen: HashSet<String>,
        }
        let mut clusters: Vec<Value> = Vec::new();
        let mut seed_reports: Vec<Value> = Vec::new();
        let mut errors: Vec<Value> = Vec::new();
        let mut excluded_covered = 0usize;
        let mut coverage_counts: BTreeMap<String, usize> = BTreeMap::new();

        for seed in &seeds {
            let mut seed_questions: HashMap<&'static str, Cluster> = HashMap::new();
            // Trend context (12m).
            let tq = TrendQuery::new(vec![seed.clone()], "today 12-m", geo.clone(), 0, "");
            let (trend, trend_error) = match self.fetch_series(ctx, &tq, &hl).await {
                Ok((_, mut sums)) => (sums.pop().map(|(_, s)| s), None),
                Err(e) => {
                    let j = error_json(&e);
                    errors.push(stage_error_value("interest_over_time", Some(seed), j.clone()));
                    (None, Some(j))
                }
            };
            // Related queries (requested window). If Trends is cooling down this fails fast.
            let mut related_error = None;
            let mut related_risers: Vec<String> = Vec::new();
            match self
                .fetch_related_raw(ctx, seed, &timeframe, &geo, 0, "", &hl)
                .await
            {
                Ok(rq) => {
                    for (source, items) in [("rising", &rq.rising), ("top", &rq.top)] {
                        for item in items {
                            if suspect_reason(&item.query).is_some() {
                                continue;
                            }
                            if source == "rising" && related_risers.len() < 10 {
                                related_risers.push(item.query.clone());
                            }
                            if is_question(&item.query, &hl) {
                                let angle = classify_angle_localized(&item.query, &hl).unwrap_or("how-to");
                                let c = seed_questions.entry(angle).or_default();
                                let key = fold(&normalize_query(&item.query));
                                if c.seen.insert(key) && c.questions.len() < 12 {
                                    c.questions.push(item.query.clone());
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    let j = error_json(&e);
                    errors.push(stage_error_value("related_queries", Some(seed), j.clone()));
                    related_error = Some(j);
                }
            }
            // Autocomplete questions (separate lane; continues even if Trends is cooling down).
            let mut suggest_errors = 0usize;
            let mut suggest_ok = 0usize;
            for (prefix, prefix_angle) in &prefixes {
                let q = format!("{prefix} {seed}");
                match autocomplete::suggest(&self.engine, ctx, &q, &geo).await {
                    Ok(res) => {
                        suggest_ok += 1;
                        for text in res.suggestions {
                            let text = text.trim().to_string();
                            if text.is_empty() || text.chars().count() > 160 {
                                continue;
                            }
                            let angle = classify_angle_localized(&text, &hl).unwrap_or(prefix_angle);
                            let c = seed_questions.entry(angle).or_default();
                            let key = fold(&normalize_query(&text));
                            if c.seen.insert(key) && c.questions.len() < 12 {
                                c.questions.push(text);
                            }
                        }
                    }
                    Err(e) => {
                        suggest_errors += 1;
                        errors.push({
                            let mut v = stage_error("autocomplete", Some(seed), &e);
                            v["query"] = json!(q);
                            v
                        });
                        if is_rate_limited(&e) {
                            break;
                        }
                    }
                }
            }
            // News coverage (best effort).
            let (news, news_error) =
                match crate::sources::google_news::search(&self.engine, ctx, seed, &news_geo).await {
                    Ok(articles) => (Some(crate::service::news_digest(&articles, now_unix())), None),
                    Err(e) => {
                        let j = error_json(&e);
                        errors.push(stage_error_value("google_news", Some(seed), j.clone()));
                        (None, Some(j))
                    }
                };
            // Wikipedia presence (best effort).
            let (wiki, wiki_error) =
                match crate::sources::wikipedia::search(&self.engine, ctx, seed, wiki_lang).await {
                    Ok(w) => (Some(w), None),
                    Err(e) => {
                        let j = error_json(&e);
                        errors.push(stage_error_value("wikipedia", Some(seed), j.clone()));
                        (None, Some(j))
                    }
                };
            let news_recent = news
                .as_ref()
                .map(|n| {
                    n["recency"]["last_30d"].as_u64().unwrap_or(0)
                        + n["recency"]["last_7d"].as_u64().unwrap_or(0)
                })
                .unwrap_or(0);
            let news_7d = news
                .as_ref()
                .map(|n| {
                    n["recency"]["last_24h"].as_u64().unwrap_or(0)
                        + n["recency"]["last_7d"].as_u64().unwrap_or(0)
                })
                .unwrap_or(0);
            let has_exact_wiki = wiki.as_ref().map(|w| w.found && w.exact).unwrap_or(false);
            let has_related_wiki = wiki.as_ref().map(|w| w.found && !w.exact).unwrap_or(false);

            // Score each angle cluster.
            let mut seed_cluster_count = 0usize;
            let mut angles: Vec<&'static str> = seed_questions.keys().copied().collect();
            angles.sort();
            for angle in angles {
                let cluster = &seed_questions[angle];
                if cluster.questions.is_empty() {
                    continue;
                }
                let hint = angle_hint(Some(angle));
                // Cluster coverage is judged from its questions (first five), not from the seed:
                // a short seed is a token-subset of almost any site query and would otherwise mark
                // every angle as already covered.
                let coverage: String = if site_queries.as_ref().map(|s| s.is_empty()).unwrap_or(true) {
                    "unknown".into()
                } else {
                    let sample: Vec<&String> = cluster.questions.iter().take(5).collect();
                    let covered_n = sample
                        .iter()
                        .filter(|q| coverage_of(q, &site_queries).0 == "covered")
                        .count();
                    let partial_n = sample
                        .iter()
                        .filter(|q| coverage_of(q, &site_queries).0 == "partial")
                        .count();
                    if !sample.is_empty() && covered_n == sample.len() {
                        "covered".into()
                    } else if covered_n + partial_n > 0 {
                        "partial".into()
                    } else {
                        "gap".into()
                    }
                };
                *coverage_counts.entry(coverage.clone()).or_insert(0) += 1;
                if args.exclude_covered && coverage == "covered" {
                    excluded_covered += 1;
                    continue;
                }
                let demand_pts = match &trend {
                    Some(t) if !t.thin_data && t.mean > 0.5 => {
                        let momentum =
                            ((t.slope_30d_pct.clamp(-20.0, 40.0) + 20.0) / 60.0 * 20.0).clamp(0.0, 20.0);
                        let level = (t.mean / 100.0 * 10.0).clamp(0.0, 10.0);
                        momentum + level
                    }
                    Some(_) => 6.0,
                    None => 8.0,
                };
                let freshness_pts = if news.is_none() {
                    8.0
                } else if news_recent == 0 {
                    2.0
                } else {
                    (news_7d.min(5) as f64 * 3.0 + news_recent.min(15) as f64 * 0.6).min(25.0)
                };
                let authority_pts = if has_exact_wiki {
                    15.0
                } else if has_related_wiki {
                    7.0
                } else {
                    3.0
                };
                let gap_pts = match coverage.as_str() {
                    "gap" => 20.0,
                    "partial" => 12.0,
                    "covered" => 0.0,
                    _ => 10.0,
                };
                let citability_pts = match angle {
                    "how-to" | "comparison" => 10.0,
                    "definition" | "verdict" => 8.0,
                    "listicle" => 7.0,
                    "news" => 6.0,
                    _ => 4.0,
                };
                let score = round1(
                    (demand_pts + freshness_pts + authority_pts + gap_pts + citability_pts).clamp(0.0, 100.0),
                );
                let breakdown = vec![
                    json!({"component": "demand", "points": round1(demand_pts), "max": 30, "reason": "Seed's 12-month level and recent momentum; thin data caps this at 6."}),
                    json!({"component": "freshness", "points": round1(freshness_pts), "max": 25, "reason": format!("Google News recency: {news_7d} article(s) in the last week, {news_recent} in 30 days; unavailable data gets a neutral 8.")}),
                    json!({"component": "authority", "points": round1(authority_pts), "max": 15, "reason": if has_exact_wiki { "Exact-title Wikipedia article exists (cite it)." } else if has_related_wiki { "Only a related Wikipedia hit exists (verify before citing)." } else { "No Wikipedia article found." }}),
                    json!({"component": "gap", "points": round1(gap_pts), "max": 20, "reason": format!("Site coverage: {coverage} (gap 20, partial 12, covered 0, unknown 10).")}),
                    json!({"component": "citability", "points": round1(citability_pts), "max": 10, "reason": format!("Answer format for the {angle} angle: {}.", hint.1)}),
                ];
                clusters.push(json!({
                    "seed": seed, "angle": angle, "title_angle": hint.0, "evidence_type": hint.1,
                    "score": score, "score_breakdown": breakdown,
                    "coverage": coverage, "question_count": cluster.questions.len(),
                    "questions": cluster.questions.iter().take(8).cloned().collect::<Vec<_>>(),
                    "related_rising_queries": related_risers.iter().take(5).cloned().collect::<Vec<_>>(),
                    "trend": trend.as_ref().map(|t| json!({
                        "direction": t.direction, "direction_now": t.direction_now, "slope_30d_pct": t.slope_30d_pct,
                        "growth_3m": t.growth_3m, "lifecycle": t.lifecycle, "mean": t.mean, "thin_data": t.thin_data,
                    })),
                    "news": news.as_ref().map(|n| json!({
                        "coverage_label": n["coverage_label"], "last_7d": n["recency"]["last_7d"], "last_24h": n["recency"]["last_24h"],
                        "last_30d": n["recency"]["last_30d"], "top_publishers": n["top_publishers"].as_array().map(|a| a.iter().take(3).cloned().collect::<Vec<_>>()).unwrap_or_default(),
                    })),
                    "wikipedia": wiki.as_ref().map(|w| json!({"found": w.found, "exact": w.exact, "title": w.title, "url": w.url, "related_suggestion": w.related_suggestion})),
                }));
                seed_cluster_count += 1;
            }
            seed_reports.push(json!({
                "seed": seed, "status": if trend_error.is_some() || related_error.is_some() || suggest_errors > 0 { "partial" } else { "ok" },
                "trend": trend.as_ref().map(|t| json!({
                    "direction": t.direction, "direction_now": t.direction_now, "slope_30d_pct": t.slope_30d_pct,
                    "growth_3m": t.growth_3m, "lifecycle": t.lifecycle, "mean": t.mean, "thin_data": t.thin_data, "insight": t.insight,
                })),
                "trend_error": trend_error, "related_error": related_error,
                "autocomplete": {"prefixes_requested": prefixes.len(), "succeeded": suggest_ok, "failed": suggest_errors},
                "news": news.as_ref().map(|n| json!({"coverage_label": n["coverage_label"], "articles": n["articles"], "last_7d": n["recency"]["last_7d"]})),
                "news_error": news_error, "wiki_error": wiki_error,
                "clusters": seed_cluster_count,
            }));
        }

        clusters.sort_by(|a, b| {
            b["score"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["score"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total_clusters = clusters.len();
        let clusters: Vec<Value> = clusters.into_iter().take(limit).collect();
        let insight = if clusters.is_empty() {
            "No question clusters were formed. Check errors (rate limits) or try a broader seed; related queries and Autocomplete may have returned no question-shaped suggestions for this phrase.".to_string()
        } else {
            let top = &clusters[0];
            format!(
                "{} clusters scored; best opportunity is the {} angle for \"{}\" (score {:.0}, coverage {}). Quote score_breakdown reasons rather than the raw number. Ask which entity is meant if a seed is ambiguous (for example Apple the company vs the fruit) before planning.",
                total_clusters,
                top["angle"].as_str().unwrap_or(""),
                top["seed"].as_str().unwrap_or(""),
                top["score"].as_f64().unwrap_or(0.0),
                top["coverage"].as_str().unwrap_or("unknown")
            )
        };
        Ok(json!({
            "seeds": seeds, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "prefix_language": lang, "language_note": language_note, "timeframe": timeframe,
            "limit": limit, "total_clusters": total_clusters, "returned": clusters.len(), "clusters": clusters,
            "seed_reports": seed_reports, "coverage_counts": coverage_counts, "excluded_covered": excluded_covered,
            "errors": errors, "score_note": SCORE_NOTE,
            "insight": insight,
        }))
    }

    // ------------------------------------------------------------ validate_topic

    pub async fn validate_topic(&self, ctx: &CallCtx, args: ValidateTopicArgs) -> Result<Value> {
        let topic = clean_keyword(&args.topic, "topic")?;
        if topic.starts_with("/m/") || topic.to_ascii_lowercase().starts_with("mid:") {
            return Err(AppError::validation(
                "validate_topic takes a plain-text search phrase, not a Google entity mid. Use the human-readable topic name.",
            ));
        }
        let geo = clean_geo(&args.geo)?;
        let site_queries = clean_site_queries(&args.site_queries)?;
        let hl = self.hl(&geo);
        let news_geo = if geo.is_empty() {
            "US".to_string()
        } else {
            geo.clone()
        };
        let wiki_lang = crate::service::wiki_lang_for_geo(&geo);

        // --- Google Trends evidence -------------------------------------------------
        let web_query = TrendQuery::new(vec![topic.clone()], "today 12-m", geo.clone(), 0, "");
        let web_result = self.fetch_series(ctx, &web_query, &hl).await;
        let mut web_summary: Option<SeriesSummary> = None;
        let mut web_error: Option<AppError> = None;
        match web_result {
            Ok((_, mut sums)) => web_summary = sums.pop().map(|(_, s)| s),
            Err(e) => web_error = Some(e),
        }
        let web_rate_limited = web_error.as_ref().map(is_rate_limited).unwrap_or(false);
        let mut google_errors: Vec<Value> = Vec::new();
        if let Some(e) = &web_error {
            google_errors.push(stage_error("web_12m", None, e));
        }

        // Five-year seasonality (one extra Google Trends fetch, skipped once Trends is cooling down).
        let mut season_val: Option<Value> = None;
        if !web_rate_limited {
            let sq = TrendQuery::new(vec![topic.clone()], "today 5-y", geo.clone(), 0, "");
            match trends::interest_over_time(&self.engine, ctx, &sq, &hl).await {
                Ok(series) => {
                    let dates: Vec<String> = series.points.iter().map(|p| p.date.clone()).collect();
                    let values: Vec<f64> = series
                        .points
                        .iter()
                        .map(|p| p.values.first().copied().unwrap_or(0.0))
                        .collect();
                    season_val = Some(seasonality(&dates, &values));
                }
                Err(e) => google_errors.push(stage_error("seasonality_5y", None, &e)),
            }
        }

        // --- Independent evidence (parallel, all best effort) -----------------------
        let (news_res, wiki_res, hn_res, bsky_res, lemmy_res) = tokio::join!(
            crate::sources::google_news::search(&self.engine, ctx, &topic, &news_geo),
            async {
                let first =
                    crate::sources::wikipedia::attention(&self.engine, ctx, &topic, wiki_lang, 30).await;
                match first {
                    Ok((search, views)) if !search.found && wiki_lang != "en" => {
                        let alt =
                            crate::sources::wikipedia::attention(&self.engine, ctx, &topic, "en", 30).await;
                        match alt {
                            Ok((s2, v2)) if s2.found => Ok((s2, v2)),
                            _ => Ok((search, views)),
                        }
                    }
                    other => other,
                }
            },
            async {
                if !self.settings().hn_enabled {
                    return Ok(Vec::new());
                }
                crate::sources::hackernews::stories(&self.engine, ctx, &topic, Some(365), 10).await
            },
            async {
                if args.include_social {
                    crate::sources::social::bluesky(&self.engine, ctx, &topic, 10).await
                } else {
                    Ok(Vec::new())
                }
            },
            async {
                if args.include_social {
                    crate::sources::social::lemmy(
                        &self.engine,
                        ctx,
                        &topic,
                        crate::sources::social::SocialWindow::Month,
                        10,
                    )
                    .await
                } else {
                    Ok(Vec::new())
                }
            },
        );
        let mut source_errors: Vec<Value> = Vec::new();
        let news_digest = match news_res {
            Ok(a) => Some(crate::service::news_digest(&a, now_unix())),
            Err(e) => {
                source_errors.push(stage_error("google_news", None, &e));
                None
            }
        };
        let (wiki_digest_val, wiki_found_exact) = match wiki_res {
            Ok((search, views)) => {
                let exact = search.found && search.exact;
                (Some(crate::service::wiki_digest(&search, &views)), exact)
            }
            Err(e) => {
                source_errors.push(stage_error("wikipedia", None, &e));
                (None, false)
            }
        };
        let hn_digest = match hn_res {
            Ok(stories) => Some(crate::service::hn_digest(&stories)),
            Err(e) => {
                source_errors.push(stage_error("hacker_news", None, &e));
                None
            }
        };
        let mut social_posts: Vec<crate::sources::social::SocialPost> = Vec::new();
        match bsky_res {
            Ok(p) => social_posts.extend(p),
            Err(e) => source_errors.push(stage_error("bluesky", None, &e)),
        }
        match lemmy_res {
            Ok(p) => social_posts.extend(p),
            Err(e) => source_errors.push(stage_error("lemmy", None, &e)),
        }
        let social_digest_val = if args.include_social {
            Some(crate::service::social_digest(&social_posts))
        } else {
            None
        };

        // Supporting-signal counters.
        let news_7d = news_digest
            .as_ref()
            .map(|n| {
                n["recency"]["last_24h"].as_u64().unwrap_or(0) + n["recency"]["last_7d"].as_u64().unwrap_or(0)
            })
            .unwrap_or(0);
        let hn_points = hn_digest
            .as_ref()
            .and_then(|h| h["total_points"].as_u64())
            .unwrap_or(0);
        let social_eng = social_digest_val
            .as_ref()
            .and_then(|s| s["total_engagement"].as_u64())
            .unwrap_or(0);
        let supporting = (news_7d >= 3) as u8
            + (wiki_found_exact) as u8
            + (hn_points >= 100) as u8
            + (social_eng >= 150) as u8;
        let coverage = coverage_of(&topic, &site_queries).0;

        // --- Verdict ----------------------------------------------------------------
        let season_obj = season_val.as_ref().filter(|s| s["seasonal"] == true);
        let seasonal = season_obj.is_some();
        let season_strength = season_obj
            .and_then(|s| s["seasonal_strength"].as_f64())
            .unwrap_or(0.0);
        let in_peak_now = season_obj
            .and_then(|s| s["next_peak"]["in_peak_now"].as_bool())
            .unwrap_or(false);
        let days_until_peak = season_obj.and_then(|s| s["next_peak"]["days_until_start"].as_i64());
        let publish_by = season_obj
            .and_then(|s| s["next_peak"]["publish_by"].as_str())
            .map(String::from);
        let expected_start = season_obj
            .and_then(|s| s["next_peak"]["expected_start"].as_str())
            .map(String::from);
        let strong_season = seasonal && season_strength >= 0.28;

        let mut verdict: Option<&'static str> = None;
        let mut verdict_reason: Option<String> = None;
        let mut reasons: Vec<String> = Vec::new();
        let next_step: String;
        let mut confidence = "medium";
        let mut timing = json!({});

        if web_summary.is_none() {
            let rate = web_rate_limited;
            verdict_reason = Some(if rate {
                "Google Trends was rate-limited, so demand could not be read. Other evidence is attached; retry the validation shortly. A missing trend read is not a no.".to_string()
            } else {
                format!(
                    "Google Trends returned no readable 12-month series ({}). The phrase may be too small to measure or the request was refused; this is not a no. Validate a broader head term or retry with geo=''.",
                    web_error
                        .as_ref()
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "no data".into())
                )
            });
            confidence = "low";
            reasons.push(
                "Required 12-month trend series was unavailable; no verdict is issued without it.".into(),
            );
            next_step = "Retry later or validate a broader head term; inspect the attached news, Wikipedia and discussion evidence in the meantime.".into();
        } else {
            let Some(s) = web_summary.as_ref() else {
                return Err(AppError::Internal(
                    "validate_topic: missing web summary after the null branch".into(),
                ));
            };
            let stage = s.lifecycle.stage.as_str();
            let thin = s.thin_data;
            let covered = coverage == "covered";
            reasons.push(format!("12-month lifecycle: {} — {}", stage, s.lifecycle.reason));
            reasons.push(format!(
                "Now: {} ({:+.1}% per 30 days); overall direction: {}; mean {:.0}/100.",
                s.direction_now, s.slope_30d_pct, s.direction, s.mean
            ));
            if let Some(g3) = s.growth_3m {
                reasons.push(format!(
                    "3-month growth {:+.0}%{}",
                    g3,
                    s.growth_12m
                        .map(|g| format!(", 12-month growth {g:+.0}%"))
                        .unwrap_or_default()
                ));
            }
            if seasonal {
                reasons.push(format!("Seasonality: {} (strength {:.2}); peak window starts {} ({} days away), publish-by {}; in peak now: {}.", season_obj.and_then(|x| x["label"].as_str()).unwrap_or("seasonal"), season_strength, expected_start.clone().unwrap_or_default(), days_until_peak.unwrap_or(0), publish_by.clone().unwrap_or_default(), in_peak_now));
            }
            if let Some(ls) = &s.level_shift {
                reasons.push(format!(
                    "Level shift on {} ({:+.0}%): {} growth spanning it may be an artifact.",
                    ls.date,
                    ls.step_pct,
                    if ls.likely_artifact {
                        "flagged likely_artifact;"
                    } else {
                        ""
                    }
                ));
            }
            if covered {
                reasons.push(format!("Your site already covers this topic ({} matching site queries): improve rather than duplicate.", coverage_of(&topic, &site_queries).1.join("; ")));
            } else if coverage == "partial" {
                reasons.push(
                    "Your site partially covers this topic: there is room for a deeper or fresher page."
                        .into(),
                );
            } else if coverage == "gap" {
                reasons.push("Your site has no matching coverage: this is a content gap.".into());
            }
            if news_digest.is_some() || hn_digest.is_some() || social_digest_val.is_some() {
                reasons.push(format!("Supporting signals: {news_7d} news article(s) in the last 7 days, Wikipedia exact article {wiki_found_exact}, HN points {hn_points}, social engagement {social_eng}."));
            }
            if thin {
                reasons.push("Google series is thin/noisy (low non-zero share): treat percentages with caution; never skip on this alone.".into());
            }

            let support_strong = news_7d >= 5 || hn_points >= 200 || social_eng >= 300;
            if thin {
                verdict = Some("watch");
                confidence = "low";
                next_step = "Validate a broader head term with interest_over_time; revisit in 2-4 weeks or when news/social volume grows.".into();
            } else if covered {
                verdict = Some("update_existing");
                confidence = if support_strong || stage == "accelerating" {
                    "high"
                } else {
                    "medium"
                };
                next_step = "Refresh the existing page: update the year/date, add the new questions below, and re-check the trend after publishing.".into();
            } else if strong_season {
                if in_peak_now {
                    if s.direction_now == "falling" || stage == "declining" {
                        verdict = Some("watch");
                        next_step = "Peak window is active but demand is fading; refresh an existing page or wait for the next cycle.".into();
                    } else {
                        verdict = Some("write_now");
                        next_step = "Publish inside the active peak window and refresh annually before the next peak.".into();
                    }
                } else {
                    verdict = Some("schedule");
                    timing = json!({"action": "schedule", "publish_by": publish_by, "expected_peak_start": expected_start, "days_until_peak": days_until_peak, "in_peak_now": false});
                    next_step = format!(
                        "Plan the piece for {} and publish by {}; out-of-season softness is expected for a seasonal topic.",
                        expected_start.clone().unwrap_or_default(),
                        publish_by.clone().unwrap_or_default()
                    );
                }
            } else if stage == "declining" || stage == "dormant" {
                if support_strong {
                    verdict = Some("watch");
                    next_step = "Demand is structurally weak but news/social attention is spiking: check whether this is a one-off event before committing, then update existing coverage if relevant.".into();
                } else {
                    verdict = Some("skip");
                    next_step = "Do not publish a new piece now; revisit with a longer window or target a related rising query from related_queries.".into();
                }
            } else if stage == "peaking" {
                if s.direction_now == "falling" {
                    verdict = Some("watch");
                    next_step = "The peak has passed and momentum is rolling over; refresh existing coverage or wait for a second wave.".into();
                } else {
                    verdict = Some("write_now");
                    next_step =
                        "Publish now while demand sits near its peak, and schedule a refresh in 4-6 weeks."
                            .into();
                }
            } else if stage == "emerging" || stage == "accelerating" {
                verdict = Some("write_now");
                next_step = "Publish now: own the topic while demand is rising; add a dated data point and refresh in 2-4 weeks.".into();
            } else if stage == "evergreen" {
                if s.slope_30d_pct > 3.0 {
                    verdict = Some("write_now");
                    next_step = "Publish a durable resource now; demand is steady and turning up.".into();
                } else {
                    verdict = Some("write_now");
                    next_step = "Publish or substantially expand a durable resource; keep it updated at least twice a year.".into();
                }
            } else if stage == "volatile" {
                verdict = Some("watch");
                next_step = "Demand is volatile; split the phrase into clearer sub-queries and validate the best one before writing.".into();
            } else {
                // unknown or unexpected stage
                verdict = Some("watch");
                next_step = "Collect more data (longer window) before committing; inspect interest_over_time directly.".into();
            }
            if verdict != Some("write_now") && verdict != Some("schedule") {
                // Any non-publish verdict must have a clear reason string.
            }
            confidence = match confidence {
                "low" => "low",
                _ => {
                    let consistent =
                        (s.direction_now == "rising") == matches!(stage, "accelerating" | "emerging");
                    if s.thin_data {
                        "low"
                    } else if (consistent && supporting >= 2 && s.mk_p < 0.15)
                        || (consistent
                            && supporting >= 1
                            && matches!(stage, "accelerating" | "emerging")
                            && s.growth_3m.unwrap_or(0.0) > 20.0)
                    {
                        "high"
                    } else {
                        "medium"
                    }
                }
            };
        }

        // --- Opportunity score (0-100) ------------------------------------------------
        let mut score_parts: Vec<Value> = Vec::new();
        let s_opt = web_summary.as_ref();
        let demand_pts = s_opt
            .map(|s| {
                ((s.mean / 100.0) * 15.0 + ((s.slope_30d_pct.clamp(-20.0, 40.0) + 20.0) / 60.0) * 10.0)
                    .clamp(0.0, 25.0)
            })
            .unwrap_or(0.0);
        let timing_pts = if let Some(v) = verdict {
            match v {
                "write_now" => 20.0,
                "schedule" => 14.0,
                "update_existing" => 16.0,
                "watch" => 6.0,
                _ => 0.0,
            }
        } else {
            0.0
        };
        let gap_pts = match coverage.as_str() {
            "gap" => 15.0,
            "partial" => 10.0,
            "covered" => 3.0,
            _ => 8.0,
        };
        let support_pts = (supporting.min(4) as f64 / 4.0 * 15.0).min(15.0);
        let freshness_pts = if news_7d >= 5 {
            10.0
        } else if news_7d >= 1 {
            7.0
        } else {
            3.0
        };
        let opp_score =
            round1((demand_pts + timing_pts + gap_pts + support_pts + freshness_pts).clamp(0.0, 100.0));
        score_parts.push(json!({"component": "demand", "points": round1(demand_pts), "max": 25, "reason": "12-month level plus recent momentum."}));
        score_parts.push(json!({"component": "timing", "points": round1(timing_pts), "max": 20, "reason": format!("Verdict timing: {}.", verdict.unwrap_or("none"))}));
        score_parts.push(json!({"component": "gap", "points": round1(gap_pts), "max": 15, "reason": format!("Site coverage: {coverage}.")}));
        score_parts.push(json!({"component": "supporting_evidence", "points": round1(support_pts), "max": 15, "reason": format!("{supporting} of 4 supporting signals (news in 7d, exact Wikipedia, HN points, social engagement).")}));
        score_parts.push(json!({"component": "news_freshness", "points": round1(freshness_pts), "max": 10, "reason": format!("{news_7d} article(s) in the last 7 days.")}));

        let headline = match (verdict, s_opt) {
            (Some("write_now"), Some(s)) => format!(
                "Write now: {} is {} with {} momentum ({:+.0}% per 30 days) and a {}.",
                topic,
                s.lifecycle.stage,
                s.direction_now,
                s.slope_30d_pct,
                if coverage == "gap" {
                    "clear content gap"
                } else {
                    "supporting evidence base"
                }
            ),
            (Some("schedule"), _) => format!(
                "Schedule: {} is seasonal and outside its peak window; aim to publish by {}.",
                topic,
                publish_by.clone().unwrap_or_default()
            ),
            (Some("update_existing"), Some(_)) => format!(
                "Update existing: your site already covers {}, so improve the current page rather than publishing a duplicate.",
                topic
            ),
            (Some("watch"), Some(s)) => format!(
                "Watch: {} is not a clear go yet ({}; {}). Collect another data point before committing.",
                topic, s.lifecycle.stage, s.direction_now
            ),
            (Some("skip"), Some(s)) => format!(
                "Skip for now: demand for {} is {} and evidence does not justify a new piece.",
                topic, s.lifecycle.stage
            ),
            _ => format!(
                "No verdict for {}: {}.",
                topic,
                verdict_reason
                    .clone()
                    .unwrap_or_else(|| "insufficient data".into())
            ),
        };

        let evidence = json!({
            "web_12m": s_opt,
            "web_error": web_error.as_ref().map(|e| e.to_string()),
            "seasonality": season_val,
            "google_news": news_digest,
            "wikipedia": wiki_digest_val,
            "hacker_news": hn_digest,
            "social": social_digest_val,
        });
        Ok(json!({
            "topic": topic, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "verdict": verdict, "verdict_reason": verdict_reason,
            "confidence": confidence, "headline": headline, "reasons": reasons,
            "next_step": next_step, "timing": timing, "coverage": coverage,
            "opportunity_score": opp_score, "score_breakdown": score_parts, "score_note": SCORE_NOTE,
            "evidence": evidence, "errors": json!({"google_trends": google_errors, "other_sources": source_errors}),
            "verdict_guide": "write_now: publish; schedule: seasonal, use timing.publish_by; update_existing: refresh the page your site already has; watch: not enough or conflicting signal; skip: evidence does not justify a new piece. null verdict means the required trend read was unavailable — not a no.",
            "budget_note": "Up to 4 Google Trends HTTP calls (12-month web + 5-year seasonality, sharing one session), plus independent best-effort News, Wikipedia, Hacker News and social lookups. Use on finalists, not whole lists. For channel momentum run compare_channels separately.",
        }))
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "breakout" => 0,
        "rising" => 1,
        _ => 2,
    }
}
