//! Local-first tools: change detection against snapshots, archive history,
//! recurring breakouts, watchlist management, server status and cache control.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::{Service, clean_geo, clean_keyword, clean_keywords, clean_limit, error_json, stage_error};
use crate::analytics::SeriesSummary;
use crate::config::{APP_VERSION, KNOWN_SOURCE_SHIFTS};
use crate::engine::CallCtx;
use crate::error::{AppError, Result};
use crate::params::*;
use crate::sources::trends::TrendQuery;
use crate::text::{classify_angle_localized, normalize_query, suspect_reason};
use crate::util::{iso_from_unix, now_unix};

const SNAPSHOT_MIN_GAP_SECS: i64 = 6 * 3600;

fn trend_brief(s: &SeriesSummary) -> Value {
    json!({
        "direction": s.direction, "direction_now": s.direction_now, "lifecycle": s.lifecycle.stage,
        "lifecycle_action": s.lifecycle.action, "mean": s.mean, "latest": s.latest,
        "slope_30d_pct": s.slope_30d_pct, "growth_3m": s.growth_3m, "thin_data": s.thin_data,
    })
}

impl Service {
    // ------------------------------------------------------------ snapshot refresh + diff

    /// Fetch current related queries + 12-month trend for one seed, save a snapshot
    /// (gap-limited) and return the snapshot payload plus any non-fatal errors.
    async fn capture_snapshot(
        &self,
        ctx: &CallCtx,
        seed: &str,
        geo: &str,
        timeframe: &str,
        hl: &str,
    ) -> (Value, Vec<Value>) {
        let mut errors: Vec<Value> = Vec::new();
        let mut rising: Vec<Value> = Vec::new();
        let mut top: Vec<Value> = Vec::new();
        let mut breakouts: Vec<String> = Vec::new();
        let mut related_ok = false;
        match self.fetch_related_raw(ctx, seed, timeframe, geo, 0, "", hl).await {
            Ok(rq) => {
                related_ok = true;
                let mut r_rank = 0usize;
                for item in &rq.rising {
                    if suspect_reason(&item.query).is_some() {
                        continue;
                    }
                    if item.is_breakout {
                        breakouts.push(item.query.clone());
                    }
                    rising.push(json!({
                        "query": item.query, "rank": r_rank, "value": item.value,
                        "formatted_value": item.formatted_value, "is_breakout": item.is_breakout,
                        "angle": classify_angle_localized(&item.query, hl),
                    }));
                    r_rank += 1;
                }
                for (i, item) in rq
                    .top
                    .iter()
                    .filter(|i| suspect_reason(&i.query).is_none())
                    .enumerate()
                {
                    top.push(json!({"query": item.query, "rank": i, "value": item.value, "formatted_value": item.formatted_value, "angle": classify_angle_localized(&item.query, hl)}));
                }
            }
            Err(e) => {
                errors.push(stage_error("related_queries", Some(seed), &e));
            }
        }
        let mut trend: Option<Value> = None;
        if related_ok {
            // If related queries triggered a 429 cooldown, this fails fast; that is fine.
            let tq = TrendQuery::new(vec![seed.to_string()], "today 12-m", geo.to_string(), 0, "");
            match self.fetch_series(ctx, &tq, hl).await {
                Ok((_, mut sums)) => {
                    if let Some((_, s)) = sums.pop() {
                        trend = Some(trend_brief(&s));
                    }
                }
                Err(e) => errors.push(stage_error("interest_over_time", Some(seed), &e)),
            }
        }
        let now = now_unix();
        let payload = json!({
            "seed": seed, "geo": geo, "timeframe": timeframe, "hl": hl, "captured_at": now,
            "rising": rising, "top": top, "breakouts": breakouts, "trend": trend,
        });
        if related_ok {
            let _ =
                self.engine
                    .db()
                    .save_snapshot(seed, geo, timeframe, now, &payload, SNAPSHOT_MIN_GAP_SECS);
        }
        (payload, errors)
    }

    fn diff_snapshots(
        seed: &str,
        baseline: &Value,
        baseline_at: i64,
        current: &Value,
        current_at: i64,
        since_days: u32,
        hl: &str,
    ) -> Value {
        let list = |v: &Value, key: &str| -> Vec<Value> {
            v.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
        };
        let base_rising = list(baseline, "rising");
        let cur_rising = list(current, "rising");
        let cur_top = list(current, "top");
        let base_map: HashMap<String, &Value> = base_rising
            .iter()
            .filter_map(|x| {
                x.get("query")
                    .and_then(Value::as_str)
                    .map(|q| (normalize_query(q), x))
            })
            .collect();
        let cur_map: HashMap<String, &Value> = cur_rising
            .iter()
            .filter_map(|x| {
                x.get("query")
                    .and_then(Value::as_str)
                    .map(|q| (normalize_query(q), x))
            })
            .collect();
        let cur_top_norm: HashSet<String> = cur_top
            .iter()
            .filter_map(|x| x.get("query").and_then(Value::as_str).map(normalize_query))
            .collect();

        let mut new_breakouts = Vec::new();
        let mut new_rising = Vec::new();
        let mut promoted = Vec::new();
        let mut cooled = Vec::new();
        let mut rank_moves = Vec::new();
        let mut unchanged = 0usize;

        for item in &cur_rising {
            let q = item["query"].as_str().unwrap_or("");
            let norm = normalize_query(q);
            let cur_rank = item["rank"].as_i64().unwrap_or(0);
            let is_breakout = item["is_breakout"].as_bool().unwrap_or(false);
            let angle_val = item["angle"].clone();
            if let Some(old) = base_map.get(&norm) {
                let old_rank = old["rank"].as_i64().unwrap_or(0);
                let was_breakout = old["is_breakout"].as_bool().unwrap_or(false);
                let delta = old_rank - cur_rank; // positive = moved up
                if (is_breakout && !was_breakout) || delta >= 2 {
                    promoted.push(json!({
                        "query": q, "action": "investigate now: moved up or became a Breakout",
                        "rank_before": old_rank, "rank_now": cur_rank, "rank_delta": delta,
                        "became_breakout": is_breakout && !was_breakout, "formatted_value": item["formatted_value"], "angle": angle_val,
                    }));
                } else if delta <= -2 {
                    cooled.push(json!({
                        "query": q, "action": "review: rank slipped; confirm with interest_over_time before deprioritising (leaving a bounded list is not proof of falling demand)",
                        "rank_before": old_rank, "rank_now": cur_rank, "rank_delta": delta,
                        "formatted_value": item["formatted_value"], "angle": angle_val,
                    }));
                } else {
                    unchanged += 1;
                }
                if delta != 0 {
                    rank_moves.push(
                        json!({"query": q, "rank_before": old_rank, "rank_now": cur_rank, "delta": delta}),
                    );
                }
            } else if is_breakout {
                new_breakouts.push(json!({
                    "query": q, "action": "investigate now: new Breakout query; validate it with validate_topic",
                    "rank": cur_rank, "formatted_value": item["formatted_value"], "angle": angle_val,
                }));
            } else {
                new_rising.push(json!({
                    "query": q, "action": "consider: new rising query; check size and direction with interest_over_time",
                    "rank": cur_rank, "formatted_value": item["formatted_value"], "value": item["value"], "angle": angle_val,
                }));
            }
        }
        let mut dropped = Vec::new();
        let mut moved_to_top = Vec::new();
        for old in &base_rising {
            let q = old["query"].as_str().unwrap_or("");
            let norm = normalize_query(q);
            if !cur_map.contains_key(&norm) {
                if cur_top_norm.contains(&norm) {
                    moved_to_top.push(json!({"query": q, "note": "left the rising list but is now in the top list; not a drop"}));
                } else {
                    dropped.push(json!({
                        "query": q, "action": "review: left the rising list; not proof of falling demand — confirm with interest_over_time before retiring a topic",
                        "rank_before": old["rank"], "formatted_value": old["formatted_value"], "angle": old["angle"],
                    }));
                }
            }
        }

        // Trend direction / lifecycle changes.
        let bt = baseline.get("trend").filter(|v| !v.is_null());
        let ct = current.get("trend").filter(|v| !v.is_null());
        let direction_flip = match (
            bt.and_then(|t| t["direction_now"].as_str()),
            ct.and_then(|t| t["direction_now"].as_str()),
        ) {
            (Some(a), Some(b)) if a != b => Some(json!({
                "from": a, "to": b,
                "action": if b == "rising" { "investigate now: recent direction turned up" } else if b == "falling" { "review: recent direction turned down; confirm with the curve before retiring" } else { "observe: recent direction flattened" },
            })),
            _ => None,
        };
        let lifecycle_change = match (
            bt.and_then(|t| t["lifecycle"].as_str()),
            ct.and_then(|t| t["lifecycle"].as_str()),
        ) {
            (Some(a), Some(b)) if a != b => Some(json!({
                "from": a, "to": b,
                "changing_for_the_better": matches!(b, "accelerating" | "emerging" | "evergreen"),
            })),
            _ => None,
        };
        let trend_delta = match (bt, ct) {
            (Some(b), Some(c)) => Some(json!({
                "mean_before": b["mean"], "mean_now": c["mean"],
                "slope_30d_before": b["slope_30d_pct"], "slope_30d_now": c["slope_30d_pct"],
                "lifecycle_before": b["lifecycle"], "lifecycle_now": c["lifecycle"],
            })),
            _ => None,
        };

        let counts = json!({
            "new_breakouts": new_breakouts.len(), "new_rising": new_rising.len(), "promoted": promoted.len(),
            "cooled": cooled.len(), "dropped": dropped.len(), "rank_moves": rank_moves.len(),
            "moved_to_top": moved_to_top.len(), "unchanged_rising": unchanged,
        });
        let mut changed = false;
        for key in ["new_breakouts", "new_rising", "promoted", "cooled", "dropped"] {
            if counts[key].as_u64().unwrap_or(0) > 0 {
                changed = true;
            }
        }
        if direction_flip.is_some() || lifecycle_change.is_some() {
            changed = true;
        }
        let base_age = (current_at - baseline_at).max(0) as f64 / 86_400.0;
        let baseline_note = if base_age > since_days as f64 * 1.5 {
            Some(format!(
                "Oldest usable snapshot is {base_age:.1} days old (you asked for at least {since_days}); this is not a clean week-over-week comparison."
            ))
        } else {
            None
        };
        let stale_current = current_at < now_unix() - 2 * 86_400;
        json!({
            "seed": seed, "status": "compared", "first_run": false, "changed": changed, "hl": hl,
            "baseline_at": iso_from_unix(baseline_at), "baseline_age_days": crate::analytics::round1(base_age),
            "current_at": iso_from_unix(current_at), "current_is_archive_snapshot": stale_current,
            "baseline_note": baseline_note,
            "since_days": since_days, "counts": counts,
            "new_breakouts": new_breakouts, "new_rising": new_rising, "promoted": promoted,
            "cooled": cooled, "dropped": dropped, "rank_moves": rank_moves, "moved_to_top": moved_to_top,
            "direction_flip": direction_flip, "lifecycle_change": lifecycle_change, "trend_delta": trend_delta,
            "summary": first_sentence_diff(&counts, changed),
        })
    }

    pub async fn what_changed(&self, ctx: &CallCtx, args: WhatChangedArgs) -> Result<Value> {
        let seeds = clean_keywords(&args.seeds, 1, 5, "seeds")?;
        let geo = clean_geo(&args.geo)?;
        let since_days = clean_limit(ctx, args.since_days, 1, 90, "since_days");
        let hl = self.settings().hl_for(&geo);
        let now = now_unix();
        let timeframe = "today 3-m";
        let cutoff = now - since_days as i64 * 86_400;

        let mut reports: Vec<Value> = Vec::new();
        let mut updated = 0usize;
        for seed in &seeds {
            let norm = normalize_query(seed);
            let latest_existing = self
                .engine
                .db()
                .latest_snapshot(&norm, &geo, timeframe)
                .ok()
                .flatten();
            let (current_payload, current_at, capture_errors): (Value, i64, Vec<Value>) = if args.refresh {
                let (payload, errs) = self.capture_snapshot(ctx, seed, &geo, timeframe, &hl).await;
                // If the network failed and no fresh snapshot could be captured, fall back to the
                // latest stored snapshot when one exists so the call still reports archive state.
                let related_failed = payload["rising"].as_array().map(|a| a.is_empty()).unwrap_or(true)
                    && payload["top"].as_array().map(|a| a.is_empty()).unwrap_or(true);
                if related_failed && latest_existing.is_some() {
                    let stored = latest_existing.clone().unwrap();
                    (stored.payload, stored.captured_at, errs)
                } else {
                    let ts = payload["captured_at"].as_i64().unwrap_or(now);
                    (payload, ts, errs)
                }
            } else if let Some(row) = latest_existing.clone() {
                (row.payload, row.captured_at, Vec::new())
            } else {
                reports.push(json!({
                    "seed": seed, "status": "no_history", "first_run": false, "changed": false,
                    "reason": format!("No stored snapshot exists for this seed. Call again with refresh=true (the default) to capture the first one."),
                }));
                continue;
            };

            if args.refresh && capture_errors.is_empty() {
                updated += 1;
            }
            let baseline = self
                .engine
                .db()
                .snapshot_before(&norm, &geo, timeframe, cutoff)
                .ok()
                .flatten();
            match baseline {
                Some(base) if base.captured_at < current_at => {
                    let mut report = Self::diff_snapshots(
                        seed,
                        &base.payload,
                        base.captured_at,
                        &current_payload,
                        current_at,
                        since_days,
                        &hl,
                    );
                    if !capture_errors.is_empty() {
                        report["capture_errors"] = json!(capture_errors);
                    }
                    reports.push(report);
                }
                Some(base) if base.captured_at >= current_at => {
                    // Archive-only mode on an old snapshot: the only snapshot at least
                    // since_days old is also the latest one, so there is nothing newer to compare.
                    let rerun_date = iso_from_unix(current_at + since_days as i64 * 86_400)[..10].to_string();
                    let mut report = json!({
                        "seed": seed, "status": "no_newer_snapshot", "first_run": false, "changed": false, "hl": hl,
                        "snapshot_at": iso_from_unix(current_at), "baseline_missing": true,
                        "reason": format!("The latest stored snapshot is {} and no newer one exists. Call again with refresh=true to capture current state, then compare after {rerun_date}.", iso_from_unix(current_at)),
                        "rerun_date": rerun_date,
                    });
                    if !capture_errors.is_empty() {
                        report["capture_errors"] = json!(capture_errors);
                    }
                    reports.push(report);
                }
                _ => {
                    // First run, or there is only one snapshot inside the requested baseline age.
                    let first_seen_breakouts: Vec<Value> = current_payload["rising"].as_array().cloned().unwrap_or_default().iter().filter(|x| x["is_breakout"].as_bool().unwrap_or(false)).map(|x| json!({"query": x["query"], "action": "investigate now: currently Breakout; validate with validate_topic", "rank": x["rank"], "formatted_value": x["formatted_value"], "angle": x["angle"]})).collect();
                    let first_seen_rising: Vec<Value> = current_payload["rising"].as_array().cloned().unwrap_or_default().iter().filter(|x| !x["is_breakout"].as_bool().unwrap_or(false)).take(10).map(|x| json!({"query": x["query"], "action": "consider after checking size with interest_over_time", "rank": x["rank"], "formatted_value": x["formatted_value"], "angle": x["angle"]})).collect();
                    let rerun_ts = current_at + since_days as i64 * 86_400;
                    let rerun_date = iso_from_unix(rerun_ts)[..10].to_string();
                    let mut report = json!({
                        "seed": seed, "status": "first_run", "first_run": true, "changed": false, "hl": hl,
                        "first_seen": {"breakouts": first_seen_breakouts, "rising": first_seen_rising},
                        "baseline_missing": true, "snapshot_at": iso_from_unix(current_at),
                        "reason": format!("No snapshot at least {since_days} day(s) old exists yet. This run records the baseline. Re-run on or after {rerun_date} to see what changed."),
                        "rerun_date": rerun_date,
                        "note": "Treat first_seen as the current state, not as new changes.",
                    });
                    if !capture_errors.is_empty() {
                        report["capture_errors"] = json!(capture_errors);
                    }
                    reports.push(report);
                }
            }
        }
        // Top-level summary.
        let mut total_new_breakouts = 0usize;
        let mut total_new_rising = 0usize;
        let mut total_promoted = 0usize;
        let mut total_cooled = 0usize;
        let mut total_dropped = 0usize;
        let mut first_runs = 0usize;
        let mut compared = 0usize;
        for r in &reports {
            if r["status"] == "first_run" {
                first_runs += 1;
            }
            if r["status"] == "compared" {
                compared += 1;
                total_new_breakouts += r["counts"]["new_breakouts"].as_u64().unwrap_or(0) as usize;
                total_new_rising += r["counts"]["new_rising"].as_u64().unwrap_or(0) as usize;
                total_promoted += r["counts"]["promoted"].as_u64().unwrap_or(0) as usize;
                total_cooled += r["counts"]["cooled"].as_u64().unwrap_or(0) as usize;
                total_dropped += r["counts"]["dropped"].as_u64().unwrap_or(0) as usize;
            }
        }
        let insight = if compared == 0 && first_runs > 0 {
            format!(
                "Baseline recorded for {first_runs} seed(s). Rerun after the rerun_date to get week-over-week changes. first_seen lists the current breakouts and rising queries, not new ones."
            )
        } else if compared == 0 {
            "No comparable snapshots yet. Run with refresh=true to capture baselines.".to_string()
        } else {
            format!(
                "{compared} seed(s) compared: {total_new_breakouts} new breakout(s), {total_new_rising} new rising, {total_promoted} promoted, {total_cooled} cooled, {total_dropped} dropped. Treat drops as list churn, not proof of falling demand; confirm any retirement candidate with interest_over_time."
            )
        };
        Ok(json!({
            "seeds": seeds, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "hl": hl,
            "timeframe": timeframe, "since_days": since_days, "refresh": args.refresh,
            "snapshots_updated": updated,
            "totals": {"compared": compared, "first_run": first_runs, "new_breakouts": total_new_breakouts, "new_rising": total_new_rising, "promoted": total_promoted, "cooled": total_cooled, "dropped": total_dropped},
            "reports": reports, "insight": insight,
            "note": "Google's related-query list is relative and bounded. A query leaving it is not evidence of falling demand; confirm with interest_over_time. Snapshots are stored at most once every 6 hours per seed/geo/timeframe.",
        }))
    }

    // ------------------------------------------------------------ archive history

    pub fn trend_history(&self, ctx: &CallCtx, args: TrendHistoryArgs) -> Result<Value> {
        let _ = ctx;
        let keyword = clean_keyword(&args.keyword, "keyword")?;
        let geo = clean_geo(&args.geo)?;
        let days = clean_limit(ctx, args.days, 1, 365, "days");
        let norm = normalize_query(&keyword);
        let since = now_unix() - days as i64 * 86_400;
        let rows = self.engine.db().observations_for(
            &norm,
            if geo.is_empty() { None } else { Some(geo.as_str()) },
            since,
        )?;
        if rows.is_empty() {
            return Ok(json!({
                "keyword": keyword, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "days": days,
                "observations": 0, "reason": "No archived observations for this keyword in the window.",
                "note": "The local archive records fresh (non-cached) interest, related-query, channel and question results. Use the tools over time (or what_changed weekly) to build history; see server status for archive coverage.",
            }));
        }
        let first_seen = rows.first().map(|r| iso_from_unix(r.observed_at));
        let last_seen = rows.last().map(|r| iso_from_unix(r.observed_at));
        let mut kind_counts: BTreeMap<String, usize> = BTreeMap::new();
        for r in &rows {
            *kind_counts.entry(r.kind.clone()).or_insert(0) += 1;
        }
        let mut seeds: Vec<String> = Vec::new();
        let mut seen_seeds: HashSet<String> = HashSet::new();
        for s in rows.iter().filter_map(|r| r.seed.clone()) {
            let n = normalize_query(&s);
            if seen_seeds.insert(n) {
                seeds.push(s);
            }
        }
        let mut geos: Vec<String> = Vec::new();
        let mut seen_geos = HashSet::new();
        for g in rows.iter().map(|r| r.geo.clone()) {
            if seen_geos.insert(g.clone()) {
                geos.push(g);
            }
        }

        // Breakout observations and episodes (gap > 7 days starts a new episode).
        let breakout_rows: Vec<_> = rows.iter().filter(|r| r.kind == "breakout").collect();
        let mut episodes: Vec<Value> = Vec::new();
        type EpisodeAcc = (i64, i64, usize, Vec<String>, Vec<String>);
        let mut cur: Option<EpisodeAcc> = None;
        for r in &breakout_rows {
            let seed = r.seed.clone().unwrap_or_default();
            match &mut cur {
                Some((_, end, count, ep_seeds, formatted)) if r.observed_at - *end <= 7 * 86_400 => {
                    *end = r.observed_at;
                    *count += 1;
                    if !seed.is_empty() && !ep_seeds.contains(&seed) {
                        ep_seeds.push(seed);
                    }
                    if let Some(f) = r.payload.get("formatted_value").and_then(Value::as_str)
                        && formatted.len() < 4
                        && !formatted.iter().any(|x| x == f)
                    {
                        formatted.push(f.to_string());
                    }
                }
                _ => {
                    if let Some((start, end, count, ep_seeds, formatted)) = cur.take() {
                        episodes.push(json!({"started_at": iso_from_unix(start), "ended_at": iso_from_unix(end), "observations": count, "seeds": ep_seeds, "formatted_values": formatted}));
                    }
                    cur = Some((
                        r.observed_at,
                        r.observed_at,
                        1,
                        if seed.is_empty() { Vec::new() } else { vec![seed] },
                        r.payload
                            .get("formatted_value")
                            .and_then(Value::as_str)
                            .map(|s| vec![s.to_string()])
                            .unwrap_or_default(),
                    ));
                }
            }
        }
        if let Some((start, end, count, ep_seeds, formatted)) = cur {
            episodes.push(json!({"started_at": iso_from_unix(start), "ended_at": iso_from_unix(end), "observations": count, "seeds": ep_seeds, "formatted_values": formatted}));
        }
        let recurring = episodes.len() >= 3;

        // Direction timeline from archived interest summaries.
        let mut direction_timeline: Vec<Value> = rows.iter().filter(|r| r.kind == "interest").map(|r| json!({
            "seen_at": iso_from_unix(r.observed_at), "seed": r.seed, "geo": r.geo, "timeframe": r.timeframe,
            "direction": r.payload["direction"], "direction_now": r.payload["direction_now"],
            "slope_30d_pct": r.payload["slope_30d_pct"], "lifecycle": r.payload["lifecycle"],
            "mean": r.payload["mean"], "latest": r.payload["latest"], "thin_data": r.payload["thin_data"],
        })).collect();
        let total_direction = direction_timeline.len();
        if direction_timeline.len() > 20 {
            direction_timeline = direction_timeline.split_off(direction_timeline.len() - 20);
        }
        let latest_interest = rows.iter().rev().find(|r| r.kind == "interest");
        let lifecycle_now = latest_interest.map(|r| json!({
            "lifecycle": r.payload["lifecycle"], "direction": r.payload["direction"], "direction_now": r.payload["direction_now"],
            "slope_30d_pct": r.payload["slope_30d_pct"], "seen_at": iso_from_unix(r.observed_at), "seed": r.seed, "geo": r.geo,
        }));

        // Latest related evidence for the keyword.
        let related_rows: Vec<Value> = rows.iter().filter(|r| matches!(r.kind.as_str(), "related_rising" | "related_top" | "breakout" | "question")).rev().take(20).map(|r| json!({
            "seen_at": iso_from_unix(r.observed_at), "kind": r.kind, "seed": r.seed, "geo": r.geo,
            "value": r.payload["value"], "formatted_value": r.payload["formatted_value"], "is_breakout": r.payload["is_breakout"],
            "source_timeframe": r.payload["source_timeframe"],
        })).collect();

        let insight = format!(
            "\"{keyword}\" was observed {} time(s) in the last {days} days ({} to {}), with {} breakout observation(s) across {} separate episode(s){}. {}{}",
            rows.len(),
            first_seen.clone().unwrap_or_default(),
            last_seen.clone().unwrap_or_default(),
            breakout_rows.len(),
            episodes.len(),
            if recurring {
                " — recurring, so a durable page refreshed at each spike is usually better than a new post each time"
            } else {
                ""
            },
            match lifecycle_now.as_ref().and_then(|l| l["lifecycle"].as_str()) {
                Some(stage) => format!("Latest recorded lifecycle stage: {stage}."),
                None => "No interest summary was archived for this keyword yet.".to_string(),
            },
            if rows.len() < 4 {
                " History is thin: episode counts are a lower bound because the archive only sees tool calls."
            } else {
                ""
            }
        );
        Ok(json!({
            "keyword": keyword, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "days": days,
            "observations": rows.len(), "observation_kinds": kind_counts, "first_seen": first_seen, "last_seen": last_seen,
            "geos": geos, "seen_under_seeds": seeds,
            "breakout_observations": breakout_rows.len(), "breakout_episodes_count": episodes.len(),
            "breakout_episodes": episodes, "recurring": recurring,
            "lifecycle_now": lifecycle_now, "direction_timeline": direction_timeline, "direction_observations_total": total_direction,
            "related_evidence": related_rows, "insight": insight,
            "note": "Archive reads only: zero network requests. Episodes split breakout observations separated by more than 7 days; polling frequency is bounded by when tools were actually used, so counts are lower bounds.",
        }))
    }

    pub fn recurring_topics(&self, ctx: &CallCtx, args: RecurringTopicsArgs) -> Result<Value> {
        let geo = clean_geo(&args.geo)?;
        let days = clean_limit(ctx, args.days, 1, 365, "days");
        let min_episodes = clean_limit(ctx, args.min_episodes, 2, 10, "min_episodes");
        let limit = clean_limit(ctx, args.limit, 1, 100, "limit") as usize;
        let seeds = match &args.seeds {
            Some(list) if !list.is_empty() => Some(clean_keywords(list, 1, 5, "seeds")?),
            _ => None,
        };
        let since = now_unix() - days as i64 * 86_400;
        let rows = self.engine.db().breakout_observations(
            if geo.is_empty() { None } else { Some(geo.as_str()) },
            since,
            seeds.as_deref(),
        )?;
        struct Ep {
            start: i64,
            end: i64,
            observations: usize,
        }
        struct Topic {
            subject: String,
            observations: usize,
            episodes: Vec<Ep>,
            seeds: Vec<String>,
            geos: Vec<String>,
        }
        let mut topics: HashMap<String, Topic> = HashMap::new();
        for r in &rows {
            let entry = topics.entry(r.subject_norm.clone()).or_insert_with(|| Topic {
                subject: r.subject.clone(),
                observations: 0,
                episodes: Vec::new(),
                seeds: Vec::new(),
                geos: Vec::new(),
            });
            entry.observations += 1;
            if let Some(s) = &r.seed
                && !entry.seeds.contains(s)
            {
                entry.seeds.push(s.clone());
            }
            if !entry.geos.contains(&r.geo) {
                entry.geos.push(r.geo.clone());
            }
            let gap = 7 * 86_400;
            match entry.episodes.last_mut() {
                Some(ep) if r.observed_at - ep.end <= gap => {
                    ep.end = r.observed_at;
                    ep.observations += 1;
                }
                _ => entry.episodes.push(Ep {
                    start: r.observed_at,
                    end: r.observed_at,
                    observations: 1,
                }),
            }
        }
        let mut ranked: Vec<Topic> = topics
            .into_values()
            .filter(|t| t.episodes.len() >= min_episodes as usize)
            .collect();
        ranked.sort_by(|a, b| {
            b.episodes
                .len()
                .cmp(&a.episodes.len())
                .then(
                    b.episodes
                        .last()
                        .map(|e| e.end)
                        .unwrap_or(0)
                        .cmp(&a.episodes.last().map(|e| e.end).unwrap_or(0)),
                )
                .then(a.subject.cmp(&b.subject))
        });
        let total = ranked.len();
        let topics_json: Vec<Value> = ranked.into_iter().take(limit).map(|t| {
            let first = t.episodes.first().map(|e| e.start).unwrap_or(0);
            let last = t.episodes.last().map(|e| e.end).unwrap_or(0);
            let episode_json: Vec<Value> = t.episodes.iter().map(|e| json!({"started_at": iso_from_unix(e.start), "ended_at": iso_from_unix(e.end), "observations": e.observations})).collect();
            json!({
                "topic": t.subject, "episodes": t.episodes.len(), "breakout_observations": t.observations,
                "first_breakout": iso_from_unix(first), "last_breakout": iso_from_unix(last),
                "seeds": t.seeds, "geos": t.geos, "episode_list": episode_json,
                "action": "Create one durable page and refresh it at each spike instead of publishing a new post per episode.",
            })
        }).collect();
        let stats = self.engine.db().archive_stats().unwrap_or(Value::Null);
        let coverage_days = stats["coverage_days"].as_i64().unwrap_or(0);
        let archive_age = stats["first_observation"]
            .as_str()
            .map(|_| coverage_days)
            .unwrap_or(0);
        let mut notes = vec!["Episode counts are lower bounds: the archive only knows about breakout observations recorded when tools were used.".to_string()];
        if stats["first_observation"].is_null() {
            notes.push(
                "The archive is empty; run discovery or what_changed over several days to populate it."
                    .to_string(),
            );
        } else if archive_age < days as i64 {
            notes.push(format!("Archive coverage is only about {archive_age} day(s), shorter than the requested {days}-day window."));
        }
        if topics_json.is_empty() {
            notes.push(format!("No topic had at least {min_episodes} separate breakout episodes in the window. Lower min_episodes, widen days, or keep collecting snapshots."));
        }
        Ok(json!({
            "geo": if geo.is_empty() { "worldwide".to_string() } else { geo }, "days": days, "min_episodes": min_episodes,
            "seeds": seeds, "topics_total": total, "returned": topics_json.len(), "topics": topics_json,
            "archive": stats, "coverage_days": coverage_days, "coverage_note": notes,
            "insight": if topics_json.is_empty() { "No recurring breakout topics met the threshold yet.".to_string() } else {
                format!("{} topic(s) broke out at least {min_episodes} separate times in the last {days} days (lead: \"{}\", {} episodes). Give each one durable coverage refreshed at every spike. {}", total, topics_json[0]["topic"].as_str().unwrap_or(""), topics_json[0]["episodes"], notes.join(" "))
            },
            "note": "Local archive only: zero network requests.",
        }))
    }

    // ------------------------------------------------------------ watchlist

    pub fn watchlist_add(&self, ctx: &CallCtx, args: WatchlistAddArgs) -> Result<Value> {
        let _ = ctx;
        let topic = clean_keyword(&args.topic, "topic")?;
        let geo = clean_geo(&args.geo)?;
        let notes = match &args.notes {
            Some(n) => {
                let trimmed = n.trim();
                if trimmed.chars().count() > 500 {
                    return Err(AppError::validation("notes must be 500 characters or fewer"));
                }
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            None => None,
        };
        let (item, created) = self
            .engine
            .db()
            .watchlist_add(&topic, &geo, notes.as_deref(), now_unix())?;
        let count = self.engine.db().watchlist_list()?.len();
        Ok(json!({
            "item": item, "created": created, "updated_existing": !created, "watchlist_count": count,
            "next_step": "Run watchlist_digest to capture a baseline for all watched topics; the first run records first_seen items and gives you a rerun date.",
        }))
    }

    pub fn watchlist_remove(&self, ctx: &CallCtx, args: WatchlistRemoveArgs) -> Result<Value> {
        let _ = ctx;
        let key = args.topic_or_id.trim();
        if key.is_empty() {
            return Err(AppError::validation("topic_or_id must not be empty"));
        }
        let removed = self.engine.db().watchlist_remove(key)?;
        let Some(item) = removed else {
            return Err(AppError::NotFound(format!(
                "no watchlist item matches {key:?}; call watchlist_list to see watched topics and ids"
            )));
        };
        let count = self.engine.db().watchlist_list()?.len();
        Ok(json!({"removed": true, "item": item, "watchlist_count": count}))
    }

    pub fn watchlist_list(&self, ctx: &CallCtx) -> Result<Value> {
        let _ = ctx;
        let items = self.engine.db().watchlist_list()?;
        Ok(json!({
            "count": items.len(), "items": items,
            "note": if items.is_empty() { "Watchlist is empty. Add topics with watchlist_add, then run watchlist_digest weekly." } else { "Watchlist is stored locally in SQLite. Use watchlist_digest to refresh and detect new breakouts, direction flips and lifecycle changes." },
        }))
    }

    pub async fn watchlist_digest(&self, ctx: &CallCtx, args: WatchlistDigestArgs) -> Result<Value> {
        let since_days = clean_limit(ctx, args.since_days, 1, 90, "since_days");
        let limit = clean_limit(ctx, args.limit, 1, 50, "limit") as usize;
        let override_geo = match &args.geo {
            Some(g) => Some(clean_geo(g)?),
            None => None,
        };
        let items = self.engine.db().watchlist_list()?;
        if items.is_empty() {
            return Ok(
                json!({"checked": 0, "results": [], "summary": {}, "insight": "Watchlist is empty; add topics with watchlist_add first."}),
            );
        }
        let mut results: Vec<Value> = Vec::new();
        let mut high = 0usize;
        let mut medium = 0usize;
        let mut low = 0usize;
        let mut checked = 0usize;
        for item in items.iter().take(limit) {
            let geo = override_geo.clone().unwrap_or_else(|| item.geo.clone());
            // Share the outer call context so requests_made, warnings and rate limits are aggregated.
            let report = self
                .what_changed(
                    ctx,
                    WhatChangedArgs {
                        seeds: vec![item.topic.clone()],
                        geo: geo.clone(),
                        since_days,
                        refresh: args.refresh,
                    },
                )
                .await;
            let seed_report = match report {
                Ok(v) => v["reports"]
                    .as_array()
                    .and_then(|a| a.first())
                    .cloned()
                    .unwrap_or(Value::Null),
                Err(e) => json!({"status": "error", "error": error_json(&e)}),
            };
            let status = seed_report["status"].as_str().unwrap_or("error").to_string();
            let counts = seed_report.get("counts").cloned().unwrap_or(Value::Null);
            let nb = counts["new_breakouts"].as_u64().unwrap_or(0);
            let nr = counts["new_rising"].as_u64().unwrap_or(0);
            let pr = counts["promoted"].as_u64().unwrap_or(0);
            let co = counts["cooled"].as_u64().unwrap_or(0);
            let dr = counts["dropped"].as_u64().unwrap_or(0);
            let flip_to_rising = seed_report["direction_flip"]["to"].as_str() == Some("rising");
            let flip_to_falling = seed_report["direction_flip"]["to"].as_str() == Some("falling");
            let life_to = seed_report["lifecycle_change"]["to"].as_str().unwrap_or("");
            let life_up = matches!(life_to, "accelerating" | "emerging" | "evergreen");
            let life_down = matches!(life_to, "declining" | "dormant");
            let (priority, why) = if status == "error" {
                ("high", "refresh failed; check the error and retry".to_string())
            } else if nb > 0 || pr > 0 || flip_to_rising || life_up {
                (
                    "high",
                    "new breakout/promotion or positive trend change: investigate now".to_string(),
                )
            } else if nr > 0 || co > 0 || dr > 0 || flip_to_falling || life_down {
                ("medium", "new rising queries or cooling signals: review, confirm falling demand with interest_over_time before retiring".to_string())
            } else if status == "first_run" || status == "no_history" {
                (
                    "low",
                    "baseline captured or no snapshot yet; no change verdict".to_string(),
                )
            } else {
                ("low", "no material change since the baseline".to_string())
            };
            match priority {
                "high" => high += 1,
                "medium" => medium += 1,
                _ => low += 1,
            }
            checked += 1;
            results.push(json!({
                "topic": item.topic, "geo": if geo.is_empty() { "worldwide".to_string() } else { geo },
                "notes": item.notes, "priority": priority, "why": why, "status": status,
                "counts": counts, "report": seed_report,
            }));
        }
        // Priority order: high, medium, low.
        results.sort_by_key(|r| match r["priority"].as_str() {
            Some("high") => 0,
            Some("medium") => 1,
            _ => 2,
        });
        let total_watch = items.len();
        let omitted = total_watch.saturating_sub(checked);
        let insight = format!(
            "Checked {checked} of {total_watch} watched topic(s): {high} high-priority alert(s), {medium} to review, {low} quiet. High priority means new breakouts/promotions or a turn for the better; drops and cooling are review prompts, never automatic retirements.{}",
            if omitted > 0 {
                format!(
                    " {omitted} item(s) were not checked because of the limit; raise limit or narrow the watchlist."
                )
            } else {
                String::new()
            }
        );
        Ok(json!({
            "checked": checked, "watchlist_total": total_watch, "omitted": omitted,
            "since_days": since_days, "refresh": args.refresh,
            "summary": {"high": high, "medium": medium, "low": low},
            "results": results, "insight": insight,
            "note": "Each checked item can make up to two Google Trends requests when refresh=true; start with a small watchlist. Snapshots are saved at most once every 6 hours per seed/geo/timeframe, so rerunning the same day reuses the baseline.",
        }))
    }

    // ------------------------------------------------------------ status / cache

    pub async fn trends_status(&self, ctx: &CallCtx) -> Result<Value> {
        let _ = ctx;
        let settings = self.settings();
        let db_stats = self.engine.db_stats();
        let archive = db_stats.get("archive").cloned().unwrap_or(Value::Null);
        let cache = db_stats.get("cache").cloned().unwrap_or(Value::Null);
        let sources = self.engine.source_statuses();
        let lanes = self.engine.lane_statuses().await;
        let cooling: Vec<Value> = lanes
            .iter()
            .filter(|l| l["cooling_down"] == true)
            .cloned()
            .collect();
        let watch_count = self.engine.db().watchlist_list().map(|v| v.len()).unwrap_or(0);
        let live = sources.iter().filter(|s| s["state"] == "live").count();
        let errored = sources.iter().filter(|s| s["state"] == "error").count();
        let idle = sources.iter().filter(|s| s["state"] == "idle").count();
        let insight = if !cooling.is_empty() {
            format!(
                "{cooling_len} lane(s) are cooling down after HTTP 429; cached and stale results remain available. Live sources: {live}, errored: {errored}, idle: {idle}.",
                cooling_len = cooling.len()
            )
        } else {
            format!(
                "No lane is cooling down. Sources: {live} live, {errored} errored, {idle} idle. Cache holds {} entr(ies); archive has {} observation(s) across {} subject(s).",
                cache["entries"], archive["observations"], archive["distinct_subjects"]
            )
        };
        Ok(json!({
            "version": APP_VERSION, "schema_version": crate::config::SCHEMA_VERSION,
            "server": "trends-mcp", "repo": crate::config::REPO_URL,
            "status": if cooling.is_empty() && errored == 0 { "ok" } else { "degraded" },
            "source_summary": {"live": live, "errored": errored, "idle": idle, "total": sources.len()},
            "sources": sources, "lanes": lanes, "cooling_lanes": cooling,
            "cache": cache, "archive": archive, "watchlist_items": watch_count,
            "runtime": self.engine.global_stats(), "settings": settings.public_summary(),
            "known_source_shifts": KNOWN_SOURCE_SHIFTS.iter().map(|(date, note)| json!({"date": date, "note": note})).collect::<Vec<_>>(),
            "data_dir": if settings.disk_enabled { Some(settings.data_dir.display().to_string()) } else { None },
            "insight": insight,
            "note": "No network requests are made by this tool. Sources report live/error from their last request; idle means not used yet in this process. Cooldowns are per lane, so a Google Trends 429 does not block Autocomplete, News or independent sources.",
        }))
    }

    pub fn cache_clear(&self, ctx: &CallCtx, args: CacheClearArgs) -> Result<Value> {
        let _ = ctx;
        let removed = self.engine.db().cache_clear(args.expired_only)?;
        let stats = self.engine.db().cache_stats(self.settings().stale_grace)?;
        Ok(json!({
            "removed": removed, "expired_only": args.expired_only, "cache": stats,
            "note": if args.expired_only { "Expired cache entries were removed; fresh entries and the observation archive/watchlist are untouched." } else { "All cached payloads were removed. The observation archive, snapshots and watchlist were kept." },
        }))
    }
}

fn first_sentence_diff(counts: &Value, changed: bool) -> String {
    if !changed {
        return "No material changes since the baseline.".to_string();
    }
    let mut parts = Vec::new();
    for (key, label) in [
        ("new_breakouts", "new breakout"),
        ("new_rising", "new rising"),
        ("promoted", "promoted"),
        ("cooled", "cooled"),
        ("dropped", "dropped from the rising list"),
    ] {
        let n = counts[key].as_u64().unwrap_or(0);
        if n > 0 {
            parts.push(format!("{n} {label}"));
        }
    }
    if parts.is_empty() {
        "Trend direction or lifecycle changed since the baseline.".to_string()
    } else {
        format!("Changes: {}", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::engine::Engine;

    fn memory_service() -> Service {
        let settings = Settings {
            disk_enabled: false,
            archive_enabled: true,
            ..Settings::default()
        };
        Service::new(Engine::in_memory(settings).unwrap())
    }

    fn rising(q: &str, rank: i64, breakout: bool) -> Value {
        json!({"query": q, "rank": rank, "value": if breakout { 5000 } else { 100 }, "formatted_value": if breakout { "Breakout" } else { "+100%" }, "is_breakout": breakout, "angle": null})
    }

    #[test]
    fn snapshot_diff_detects_new_promoted_cooled_dropped_and_flips() {
        let base = json!({
            "rising": [rising("alpha", 0, false), rising("beta", 1, false), rising("gamma", 2, false), rising("delta", 3, false)],
            "top": [{"query": "omega", "rank": 0}],
            "trend": {"direction_now": "stable", "lifecycle": "evergreen", "mean": 40.0, "slope_30d_pct": 1.0},
        });
        let cur = json!({
            // alpha stayed, beta dropped out, gamma jumped to the top and became a Breakout,
            // delta slipped two places, epsilon is new, zeta is a new Breakout, omega moved from top to rising.
            "rising": [rising("gamma", 0, true), rising("alpha", 1, false), rising("epsilon", 2, false), rising("zeta", 3, true), rising("delta", 5, false), rising("omega", 6, false)],
            "top": [],
            "trend": {"direction_now": "rising", "lifecycle": "accelerating", "mean": 55.0, "slope_30d_pct": 12.0},
        });
        let d = Service::diff(&base, &cur);
        assert_eq!(d["counts"]["new_breakouts"], 1);
        assert_eq!(d["counts"]["new_rising"], 2); // epsilon + omega (moved from top, not in base rising)
        assert_eq!(d["counts"]["promoted"], 1);
        assert_eq!(d["counts"]["cooled"], 1);
        assert_eq!(d["counts"]["dropped"], 1); // beta only; omega is new to the rising list
        assert_eq!(d["counts"]["moved_to_top"], 0);
        assert_eq!(d["direction_flip"]["from"], "stable");
        assert_eq!(d["direction_flip"]["to"], "rising");
        assert_eq!(d["lifecycle_change"]["from"], "evergreen");
        assert_eq!(d["lifecycle_change"]["to"], "accelerating");
        assert_eq!(d["changed"], true);
        assert_eq!(d["first_run"], false);
        let dropped: Vec<&str> = d["dropped"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["query"].as_str().unwrap())
            .collect();
        assert_eq!(dropped, vec!["beta"]);
        let promoted: Vec<&str> = d["promoted"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["query"].as_str().unwrap())
            .collect();
        assert_eq!(promoted, vec!["gamma"]);
        let cooled: Vec<&str> = d["cooled"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["query"].as_str().unwrap())
            .collect();
        assert_eq!(cooled, vec!["delta"]);
    }

    #[test]
    fn snapshot_diff_recognises_moved_to_top_and_no_change() {
        let base = json!({"rising": [rising("alpha", 0, false), rising("beta", 1, false)], "top": [], "trend": {"direction_now": "stable", "lifecycle": "evergreen"}});
        let cur = json!({"rising": [rising("alpha", 0, false)], "top": [{"query": "beta", "rank": 0}], "trend": {"direction_now": "stable", "lifecycle": "evergreen"}});
        let d = Service::diff(&base, &cur);
        assert_eq!(d["changed"], false);
        assert_eq!(d["dropped"].as_array().unwrap().len(), 0);
        assert_eq!(d["moved_to_top"].as_array().unwrap().len(), 1);
        assert_eq!(d["moved_to_top"][0]["query"], "beta");
    }

    #[test]
    fn archive_history_and_recurring_topics_work_offline() {
        let svc = memory_service();
        let now = now_unix();
        let day = 86_400;
        // Three separate breakout episodes for "crema" (>7 day gaps): days ago 80+78 (one episode), 50, 20.
        for (d_ago, seed) in [
            (80, "espresso"),
            (78, "latte"),
            (50, "espresso"),
            (20, "espresso"),
        ] {
            let payload = json!({"is_breakout": true, "formatted_value": "Breakout", "value": 5000, "source_timeframe": "today 3-m"});
            svc.engine
                .db()
                .record_observation(
                    "breakout",
                    "Crema",
                    Some(seed),
                    "US",
                    Some("today 3-m"),
                    now - d_ago * day,
                    &payload,
                )
                .unwrap();
        }
        // Plus an interest observation and a spam-like subject that must not appear.
        svc.engine.db().record_observation("interest", "Crema", Some("crema"), "US", Some("today 12-m"), now - 10 * day, &json!({"direction": "rising", "direction_now": "rising", "slope_30d_pct": 15.0, "lifecycle": "accelerating", "mean": 42.0, "latest": 55.0, "thin_data": false})).unwrap();

        let ctx = CallCtx::new("test");
        let hist = svc
            .trend_history(
                &ctx,
                TrendHistoryArgs {
                    keyword: "crema".into(),
                    geo: "US".into(),
                    days: 365,
                },
            )
            .unwrap();
        assert_eq!(hist["observations"], 5);
        assert_eq!(hist["breakout_observations"], 4);
        assert_eq!(hist["breakout_episodes_count"], 3);
        assert_eq!(hist["recurring"], true);
        assert_eq!(hist["lifecycle_now"]["lifecycle"], "accelerating");
        assert_eq!(hist["seen_under_seeds"], json!(["espresso", "latte", "crema"]));

        let recurring = svc
            .recurring_topics(
                &ctx,
                RecurringTopicsArgs {
                    geo: "US".into(),
                    days: 365,
                    min_episodes: 3,
                    seeds: None,
                    limit: 10,
                },
            )
            .unwrap();
        assert_eq!(recurring["topics_total"], 1);
        assert_eq!(recurring["topics"][0]["topic"], "Crema");
        assert_eq!(recurring["topics"][0]["episodes"], 3);

        // Raising the threshold above the episode count removes it.
        let stricter = svc
            .recurring_topics(
                &ctx,
                RecurringTopicsArgs {
                    geo: "US".into(),
                    days: 365,
                    min_episodes: 4,
                    seeds: None,
                    limit: 10,
                },
            )
            .unwrap();
        assert_eq!(stricter["topics_total"], 0);
        assert!(
            stricter["coverage_note"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap_or("").contains("No topic"))
        );

        // Seed filter that does not match excludes everything (seed "espresso" does match; "tea" does not).
        let none = svc
            .recurring_topics(
                &ctx,
                RecurringTopicsArgs {
                    geo: "US".into(),
                    days: 365,
                    min_episodes: 3,
                    seeds: Some(vec!["tea".into()]),
                    limit: 10,
                },
            )
            .unwrap();
        assert_eq!(none["topics_total"], 0);
    }

    #[test]
    fn watchlist_crud_and_archive_only_digest() {
        let svc = memory_service();
        let ctx = CallCtx::new("test");
        let added = svc
            .watchlist_add(
                &ctx,
                WatchlistAddArgs {
                    topic: "espresso".into(),
                    geo: "US".into(),
                    notes: Some("coffee beat".into()),
                },
            )
            .unwrap();
        assert_eq!(added["created"], true);
        // Re-adding the same topic updates notes instead of duplicating.
        let again = svc
            .watchlist_add(
                &ctx,
                WatchlistAddArgs {
                    topic: "Espresso!".into(),
                    geo: "US".into(),
                    notes: Some("updated".into()),
                },
            )
            .unwrap();
        assert_eq!(again["created"], false);
        let listed = svc.watchlist_list(&ctx).unwrap();
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["items"][0]["notes"], "updated");

        // Archive-only digest with no snapshots: no network and a no_history report.
        let digest = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(svc.watchlist_digest(
                &ctx,
                WatchlistDigestArgs {
                    geo: None,
                    since_days: 7,
                    refresh: false,
                    limit: 10,
                },
            ))
            .unwrap();
        assert_eq!(digest["checked"], 1);
        assert_eq!(digest["results"][0]["status"], "no_history");
        assert_eq!(digest["results"][0]["priority"], "low");

        let removed = svc
            .watchlist_remove(
                &ctx,
                WatchlistRemoveArgs {
                    topic_or_id: "ESPRESSO".into(),
                },
            )
            .unwrap();
        assert_eq!(removed["removed"], true);
        assert!(
            svc.watchlist_remove(
                &ctx,
                WatchlistRemoveArgs {
                    topic_or_id: "missing".into()
                }
            )
            .is_err()
        );
    }

    impl Service {
        fn diff(base: &Value, cur: &Value) -> Value {
            Service::diff_snapshots("seed", base, 0, cur, 20 * 86_400, 7, "en-US")
        }
    }
}
