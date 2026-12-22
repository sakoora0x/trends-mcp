//! Transparent, dependency-free time-series analytics.
//!
//! Everything here is deterministic and unit tested: OLS + Theil–Sen slopes,
//! Mann–Kendall trend tests, growth windows, level-shift detection, lifecycle
//! classification, monthly seasonality and a damped-Holt forecast with month
//! seasonal factors. These are heuristics on relative search interest, not
//! measurements of absolute traffic.

use std::collections::HashMap;

use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValueAt {
    pub value: f64,
    pub date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LevelShift {
    pub date: String,
    pub before: f64,
    pub after: f64,
    pub step_pct: f64,
    pub direction: String,
    pub t_stat: f64,
    pub likely_artifact: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lifecycle {
    pub stage: String,
    pub action: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesSummary {
    pub points: usize,
    pub span_days: f64,
    pub mean: f64,
    pub median: f64,
    pub latest: f64,
    pub min: ValueAt,
    pub max: ValueAt,
    pub peak: ValueAt,
    pub trough: ValueAt,
    pub direction: String,
    pub direction_now: String,
    pub slope_per_day: f64,
    pub slope_now_per_day: f64,
    pub slope_30d_pct: f64,
    pub change_pct: f64,
    pub r2: f64,
    pub r2_now: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub growth_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub growth_3m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub growth_12m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recent_change_pct: Option<f64>,
    pub mk_tau: f64,
    pub mk_p: f64,
    pub volatility: f64,
    pub consistency: f64,
    pub thin_data: bool,
    pub nonzero_share: f64,
    pub lifecycle: Lifecycle,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level_shift: Option<LevelShift>,
    pub warnings: Vec<String>,
    pub insight: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastPoint {
    pub date: String,
    pub value: f64,
    pub lower: f64,
    pub upper: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForecastResult {
    pub method: String,
    pub horizon_days: i64,
    pub step_days: i64,
    pub points: Vec<ForecastPoint>,
    pub residual_std: f64,
    pub confidence: String,
    pub caveat: String,
}

pub fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}
pub fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}
pub fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

pub fn median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

pub fn stddev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let m = mean(values);
    (values.iter().map(|v| (v - m).powi(2)).sum::<f64>() / (values.len() - 1) as f64).sqrt()
}

/// Ordinary least squares `y = a + b*x`; returns `(slope, intercept, r2)`.
pub fn ols(xs: &[f64], ys: &[f64]) -> (f64, f64, f64) {
    let n = xs.len().min(ys.len());
    if n < 2 {
        return (0.0, ys.first().copied().unwrap_or(0.0), 0.0);
    }
    let mx = mean(&xs[..n]);
    let my = mean(&ys[..n]);
    let mut sxx = 0.0;
    let mut sxy = 0.0;
    let mut syy = 0.0;
    for i in 0..n {
        let dx = xs[i] - mx;
        let dy = ys[i] - my;
        sxx += dx * dx;
        sxy += dx * dy;
        syy += dy * dy;
    }
    if sxx <= f64::EPSILON {
        return (0.0, my, 0.0);
    }
    let slope = sxy / sxx;
    let intercept = my - slope * mx;
    let r2 = if syy <= f64::EPSILON {
        0.0
    } else {
        (sxy * sxy) / (sxx * syy)
    };
    (slope, intercept, r2.clamp(0.0, 1.0))
}

/// Robust Theil–Sen slope: median of all pairwise slopes.
pub fn theil_sen(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len().min(ys.len());
    if n < 2 {
        return 0.0;
    }
    let mut slopes = Vec::with_capacity(n * (n - 1) / 2);
    for i in 0..n {
        for j in (i + 1)..n {
            let dx = xs[j] - xs[i];
            if dx.abs() > f64::EPSILON {
                slopes.push((ys[j] - ys[i]) / dx);
            }
        }
    }
    median(&slopes)
}

/// Mann–Kendall trend test (normal approximation, tie-corrected).
/// Returns `(tau, z, two_sided_p)`.
pub fn mann_kendall(ys: &[f64]) -> (f64, f64, f64) {
    let n = ys.len();
    if n < 3 {
        return (0.0, 0.0, 1.0);
    }
    let mut s: i64 = 0;
    for i in 0..n - 1 {
        for j in i + 1..n {
            let d = ys[j] - ys[i];
            if d > 0.0 {
                s += 1;
            } else if d < 0.0 {
                s -= 1;
            }
        }
    }
    // Tie correction.
    let mut counts: HashMap<u64, i64> = HashMap::new();
    for v in ys {
        *counts.entry((v * 1000.0).round() as u64).or_insert(0) += 1;
    }
    let mut tie_term: i64 = 0;
    for &t in counts.values() {
        if t > 1 {
            tie_term += t * (t - 1) * (2 * t + 5);
        }
    }
    let nn = n as i64;
    let var = ((nn * (nn - 1) * (2 * nn + 5) - tie_term) as f64) / 18.0;
    if var <= 0.0 {
        return (0.0, 0.0, 1.0);
    }
    let z = if s > 0 {
        (s as f64 - 1.0) / var.sqrt()
    } else if s < 0 {
        (s as f64 + 1.0) / var.sqrt()
    } else {
        0.0
    };
    let tau = (s as f64) / ((nn * (nn - 1) / 2) as f64);
    let p = (2.0 * (1.0 - normal_cdf(z.abs()))).clamp(0.0, 1.0);
    (tau, z, p)
}

fn normal_cdf(x: f64) -> f64 {
    // Abramowitz & Stegun 7.1.26 for erf.
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs() / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592)
            * t
            * (-ax * ax).exp();
    0.5 * (1.0 + sign * y)
}

fn direction_label(delta: f64, threshold: f64) -> &'static str {
    if delta > threshold {
        "rising"
    } else if delta < -threshold {
        "falling"
    } else {
        "stable"
    }
}

fn window_mean_by_days(
    dates: &[NaiveDate],
    values: &[f64],
    start_off: i64,
    end_off: i64,
) -> Option<(f64, usize)> {
    let last = *dates.last()?;
    let from = last - Duration::days(end_off);
    let to = last - Duration::days(start_off);
    let vals: Vec<f64> = dates
        .iter()
        .zip(values)
        .filter(|(d, _)| **d >= from && **d <= to)
        .map(|(_, v)| *v)
        .collect();
    if vals.len() < 3 {
        None
    } else {
        Some((mean(&vals), vals.len()))
    }
}

fn growth_between(dates: &[NaiveDate], values: &[f64], window_days: i64) -> Option<f64> {
    let (recent, _) = window_mean_by_days(dates, values, 0, window_days)?;
    let (prior, _) = window_mean_by_days(dates, values, window_days, window_days * 2)?;
    if prior < 1.0 {
        None
    } else {
        Some(round1((recent - prior) / prior * 100.0))
    }
}

/// Detect the single strongest sustained level shift (a step, not a spike).
fn detect_level_shift(dates: &[String], values: &[f64]) -> Option<LevelShift> {
    let n = values.len();
    if n < 12 {
        return None;
    }
    let overall = mean(values);
    if overall < 3.0 {
        return None;
    }
    let min_seg = (n / 5).max(4);
    let mut best: Option<(usize, f64, f64, f64, f64)> = None; // idx, before, after, sse, t
    for split in min_seg..=(n - min_seg) {
        let before = &values[..split];
        let after = &values[split..];
        let mb = mean(before);
        let ma = mean(after);
        let sse: f64 = before.iter().map(|v| (v - mb).powi(2)).sum::<f64>()
            + after.iter().map(|v| (v - ma).powi(2)).sum::<f64>();
        let vb = stddev(before).powi(2);
        let va = stddev(after).powi(2);
        let se = (vb / before.len() as f64 + va / after.len() as f64).sqrt();
        let t = if se > 1e-9 {
            (ma - mb).abs() / se
        } else if (ma - mb).abs() > 1e-9 {
            99.0
        } else {
            0.0
        };
        let step = (ma - mb).abs();
        let qualifies = t >= 3.0 && step >= (overall * 0.40).max(8.0);
        if qualifies && best.map(|b| sse < b.3).unwrap_or(true) {
            best = Some((split, mb, ma, sse, t));
        }
    }
    let (idx, before, after, _, t) = best?;
    let step_pct = if before.abs() > 1e-9 {
        round1((after - before) / before * 100.0)
    } else {
        0.0
    };
    let date = dates.get(idx).cloned().unwrap_or_default();
    Some(LevelShift {
        date,
        before: round1(before),
        after: round1(after),
        step_pct,
        direction: if after > before {
            "up".into()
        } else {
            "down".into()
        },
        t_stat: round1(t),
        likely_artifact: false,
        note: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn classify_lifecycle(
    dates: &[NaiveDate],
    values: &[f64],
    mean_v: f64,
    recent: f64,
    prior: f64,
    slope_30d_pct: f64,
    nonzero_share: f64,
    volatility: f64,
) -> Lifecycle {
    let n = values.len();
    let stage = |stage: &str, action: &str, reason: String, note: Option<String>| Lifecycle {
        stage: stage.into(),
        action: action.into(),
        reason,
        note,
    };
    if n == 0 || values.iter().all(|v| *v <= 0.0) {
        return stage(
            "dormant",
            "skip for now",
            "Google reported no measurable interest for this phrase.".into(),
            None,
        );
    }
    if n < 6 {
        return stage(
            "unknown",
            "collect more data",
            "Fewer than 6 data points; not enough to classify a lifecycle stage.".into(),
            None,
        );
    }
    let span_days = dates
        .first()
        .zip(dates.last())
        .map(|(a, b)| (*b - *a).num_days() as f64)
        .unwrap_or(0.0);
    if span_days < 170.0 {
        return stage(
            "unknown",
            "use a longer window (today 12-m) to classify",
            format!(
                "Only {:.0} days of data; a stage needs at least six months so a short spike is not mistaken for a trend.",
                span_days
            ),
            None,
        );
    }
    let peak = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let peak_idx = values.iter().position(|v| *v >= peak - 1e-9).unwrap_or(n - 1);
    let peak_pos = peak_idx as f64 / (n - 1).max(1) as f64;
    let last3 = mean(&values[n.saturating_sub(3)..]);
    let early = mean(&values[..(n / 4).max(1)]);
    let notes = if peak_pos >= 0.85 && slope_30d_pct < 0.0 {
        Some("The peak is very recent: direction_now can turn before the lifecycle stage does.".to_string())
    } else {
        None
    };

    if recent < 4.0 || (nonzero_share < 0.35 && recent < 8.0) {
        return stage(
            "dormant",
            "do not prioritise",
            format!(
                "Recent average interest is {recent:.1}/100 and {:.0}% of weeks are non-zero: below a reliable demand signal.",
                nonzero_share * 100.0
            ),
            notes,
        );
    }
    if volatility > 0.65 && slope_30d_pct.abs() < 10.0 {
        return stage(
            "volatile",
            "watch; confirm with a longer window",
            format!("Interest swings widely (volatility {volatility:.2}) with no clear recent direction."),
            notes,
        );
    }
    if peak_pos >= 0.80 && last3 >= peak * 0.85 && slope_30d_pct <= 6.0 {
        return stage(
            "peaking",
            "publish now if relevant; plan a refresh",
            format!(
                "Demand is at or within 15% of its period peak ({peak:.0}) and has stopped accelerating."
            ),
            notes,
        );
    }
    if slope_30d_pct < -8.0 || (recent < prior * 0.78 && slope_30d_pct < -3.0) {
        return stage(
            "declining",
            "refresh existing content or deprioritise",
            format!(
                "Recent average interest is {:.0}% below the prior period and the recent slope is {:+.1}% per 30 days.",
                if prior > 1.0 {
                    (recent - prior) / prior * 100.0
                } else {
                    -100.0
                },
                slope_30d_pct
            ),
            notes,
        );
    }
    if slope_30d_pct > 8.0 && recent > prior * 1.10 {
        let emerging = last3 >= peak * 0.90 && early < recent * 0.55 && recent > prior * 1.5;
        if emerging {
            return stage(
                "emerging",
                "publish early and own the topic",
                format!(
                    "Recent interest jumped {:.0}% above the prior period and sits near the period high: an early-stage rise.",
                    if prior > 1.0 {
                        (recent - prior) / prior * 100.0
                    } else {
                        100.0
                    }
                ),
                notes,
            );
        }
        return stage(
            "accelerating",
            "publish now; ride the rise",
            format!(
                "Recent slope is {:+.1}% per 30 days and recent interest is {:.0}% above the prior period.",
                slope_30d_pct,
                if prior > 1.0 {
                    (recent - prior) / prior * 100.0
                } else {
                    100.0
                }
            ),
            notes,
        );
    }
    if volatility < 0.30 && slope_30d_pct.abs() <= 10.0 && mean_v >= 10.0 {
        return stage(
            "evergreen",
            "publish or update as a durable resource",
            format!(
                "Demand is steady (volatility {volatility:.2}, mean {mean_v:.0}/100) with no decisive recent move."
            ),
            notes,
        );
    }
    if slope_30d_pct > 3.0 && recent >= prior * 0.98 {
        return stage(
            "accelerating",
            "publish now; the trend is turning up",
            format!(
                "Recent slope is {:+.1}% per 30 days on a stable base.",
                slope_30d_pct
            ),
            notes,
        );
    }
    stage(
        "evergreen",
        "update or publish as a durable resource",
        format!(
            "No decisive acceleration or decline: mean {mean_v:.0}/100, recent slope {:+.1}%.",
            slope_30d_pct
        ),
        notes,
    )
}

/// Full summary for one 0-100 interest series. `dates` and `values` must be the
/// same length and sorted ascending. `timeframe_hint_days` is the requested window
/// length (used only to word the insight).
pub fn summarize(dates: &[String], values: &[f64], timeframe_hint_days: f64) -> SeriesSummary {
    let n = dates.len().min(values.len());
    let dates = &dates[..n];
    let values = &values[..n];
    let parsed: Vec<NaiveDate> = dates.iter().filter_map(|d| parse_date(d)).collect();
    let empty_at = ValueAt {
        value: 0.0,
        date: String::new(),
    };
    if n == 0 {
        return SeriesSummary {
            points: 0,
            span_days: 0.0,
            mean: 0.0,
            median: 0.0,
            latest: 0.0,
            min: empty_at.clone(),
            max: empty_at.clone(),
            peak: empty_at.clone(),
            trough: empty_at,
            direction: "stable".into(),
            direction_now: "stable".into(),
            slope_per_day: 0.0,
            slope_now_per_day: 0.0,
            slope_30d_pct: 0.0,
            change_pct: 0.0,
            r2: 0.0,
            r2_now: 0.0,
            growth_pct: None,
            growth_3m: None,
            growth_12m: None,
            recent_change_pct: None,
            mk_tau: 0.0,
            mk_p: 1.0,
            volatility: 0.0,
            consistency: 0.0,
            thin_data: true,
            nonzero_share: 0.0,
            lifecycle: Lifecycle {
                stage: "dormant".into(),
                action: "skip for now".into(),
                reason: "No data points were returned.".into(),
                note: None,
            },
            level_shift: None,
            warnings: vec!["no data points".into()],
            insight: "No measurable interest data was returned for this phrase.".into(),
        };
    }
    let first = parsed
        .first()
        .copied()
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(1970, 1, 1).unwrap());
    let xs: Vec<f64> = parsed.iter().map(|d| (*d - first).num_days() as f64).collect();
    let span_days = xs.last().copied().unwrap_or(0.0);
    let mean_v = mean(values);
    let med_v = median(values);
    let latest = *values.last().unwrap_or(&0.0);
    let (min_i, max_i) = values
        .iter()
        .enumerate()
        .fold((0usize, 0usize), |(mi, ma), (i, v)| {
            (
                if *v < values[mi] { i } else { mi },
                if *v > values[ma] { i } else { ma },
            )
        });
    let at = |i: usize| ValueAt {
        value: round1(values[i]),
        date: dates[i].clone(),
    };

    let (slope, _, r2) = ols(&xs, values);
    let ts_slope = theil_sen(&xs, values);
    // Theil–Sen is robust to one-off spikes; blend it with OLS for the reported slope.
    let slope = if r2 < 0.25 {
        ts_slope
    } else {
        (slope + ts_slope) / 2.0
    };
    let full_delta = if mean_v > 1e-9 {
        slope * span_days / mean_v
    } else {
        0.0
    };
    let (mk_tau, _, mk_p) = mann_kendall(values);

    // "Now": last up-to-8 observations (≈8 weeks on a yearly weekly series, ≈1 week daily).
    let now_n = n.min(8).max(3.min(n));
    let now_x = &xs[n - now_n..];
    let now_y = &values[n - now_n..];
    let (slope_now, _, r2_now) = ols(now_x, now_y);
    let recent_mean = mean(now_y);
    let slope_30d_pct = if recent_mean > 1e-9 {
        slope_now * 30.0 / recent_mean * 100.0
    } else {
        0.0
    };

    // Prior window of the same length as "now", for a recent-vs-prior comparison.
    let prior_y = if n >= now_n * 2 {
        &values[n - now_n * 2..n - now_n]
    } else {
        &values[..(n - now_n).max(1)]
    };
    let prior_mean = mean(prior_y);
    let recent_change = if prior_mean > 1e-9 {
        Some(round1((recent_mean - prior_mean) / prior_mean * 100.0))
    } else {
        None
    };

    let first_cut = (n / 3).max(1);
    let last_cut = n - (n / 3).max(1);
    let early_mean = mean(&values[..first_cut]);
    let late_mean = mean(&values[last_cut..]);
    let growth_pct = if early_mean > 1e-9 {
        Some(round1((late_mean - early_mean) / early_mean * 100.0))
    } else {
        None
    };

    let (growth_3m, growth_12m) = if parsed.len() == n {
        (
            growth_between(&parsed, values, 90),
            growth_between(&parsed, values, 365),
        )
    } else {
        (None, None)
    };

    let sd = stddev(values);
    let volatility = if mean_v > 1e-9 { sd / mean_v } else { 0.0 };
    let nonzero = values.iter().filter(|v| **v > 0.0).count();
    let nonzero_share = nonzero as f64 / n as f64;
    let thin_data = nonzero < 5 || nonzero_share < 0.30 || max_value(values) < 8.0;
    let consistency = if n > 1 {
        let ups = values.windows(2).filter(|w| w[1] >= w[0]).count();
        ups as f64 / (n - 1) as f64
    } else {
        0.0
    };

    let direction = direction_label(full_delta, 0.10).to_string();
    let direction_now = if slope_30d_pct > 6.0 {
        "rising"
    } else if slope_30d_pct < -6.0 {
        "falling"
    } else {
        "stable"
    }
    .to_string();

    let mut lifecycle = classify_lifecycle(
        &parsed,
        values,
        mean_v,
        recent_mean,
        prior_mean,
        slope_30d_pct,
        nonzero_share,
        volatility,
    );
    if thin_data && lifecycle.stage == "declining" {
        lifecycle.stage = "volatile".into();
        lifecycle.action = "watch; data is thin".into();
        lifecycle.reason = format!(
            "{} Treat with caution: only {nonzero} of {n} points are above zero.",
            lifecycle.reason
        );
    }

    let level_shift = detect_level_shift(dates, values);

    let mut warnings = Vec::new();
    if thin_data {
        warnings.push(format!("thin_data: only {nonzero}/{n} points are above zero and peak is {:.0}/100; treat growth percentages as noisy and never 'skip' on this alone.", max_value(values)));
    }
    if let Some(ls) = &level_shift {
        warnings.push(format!(
            "level_shift on {}: {} → {} ({:+.1}%). Growth spanning this step overstates the real change; inspect the curve after the step.",
            ls.date, ls.before, ls.after, ls.step_pct
        ));
    }
    if n >= 8 {
        let per_step = ((parsed[n - 1] - parsed[0]).num_days() as f64) / (n - 1) as f64;
        if per_step > 45.0 {
            warnings.push(format!(
                "low_resolution: about one point every {per_step:.0} days; short spikes can be hidden."
            ));
        }
    }

    let insight = build_insight(
        mean_v,
        latest,
        growth_pct,
        growth_3m,
        growth_12m,
        slope_30d_pct,
        &direction,
        &direction_now,
        &lifecycle,
        thin_data,
        timeframe_hint_days,
    );

    SeriesSummary {
        points: n,
        span_days: round1(span_days),
        mean: round1(mean_v),
        median: round1(med_v),
        latest: round1(latest),
        min: at(min_i),
        max: ValueAt {
            value: round1(values[max_i]),
            date: dates[max_i].clone(),
        },
        peak: at(max_i),
        trough: at(min_i),
        direction,
        direction_now,
        slope_per_day: round3(slope),
        slope_now_per_day: round3(slope_now),
        slope_30d_pct: round1(slope_30d_pct),
        change_pct: round1(full_delta * 100.0),
        r2: round2(r2),
        r2_now: round2(r2_now),
        growth_pct,
        growth_3m,
        growth_12m,
        recent_change_pct: recent_change,
        mk_tau: round2(mk_tau),
        mk_p: round3(mk_p),
        volatility: round2(volatility),
        consistency: round2(consistency),
        thin_data,
        nonzero_share: round2(nonzero_share),
        lifecycle,
        level_shift,
        warnings,
        insight,
    }
}

fn max_value(values: &[f64]) -> f64 {
    values.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
}

#[allow(clippy::too_many_arguments)]
fn build_insight(
    mean_v: f64,
    latest: f64,
    growth_pct: Option<f64>,
    growth_3m: Option<f64>,
    growth_12m: Option<f64>,
    slope_30d_pct: f64,
    direction: &str,
    direction_now: &str,
    lifecycle: &Lifecycle,
    thin_data: bool,
    _hint_days: f64,
) -> String {
    let mut parts = vec![format!(
        "Average interest is {mean_v:.0}/100 and the latest point is {latest:.0}/100."
    )];
    if let Some(g) = growth_pct {
        parts.push(format!(
            "The trend is {direction} over the window (first vs last third: {g:+.0}%)."
        ));
    } else {
        parts.push(format!("The overall direction is {direction}."));
    }
    let mut growth_bits = Vec::new();
    if let Some(g) = growth_3m {
        growth_bits.push(format!("3-month growth {g:+.0}%"));
    }
    if let Some(g) = growth_12m {
        growth_bits.push(format!("12-month growth {g:+.0}%"));
    }
    if !growth_bits.is_empty() {
        parts.push(format!("{} aligns with the window.", growth_bits.join(" and ")));
    }
    parts.push(format!(
        "Right now it is {direction_now} ({slope_30d_pct:+.1}% per 30 days), lifecycle: {} ({}).",
        lifecycle.stage, lifecycle.action
    ));
    if thin_data {
        parts.push("Data is thin/noisy, so confidence is low.".into());
    }
    parts.join(" ")
}

pub fn parse_date(s: &str) -> Option<NaiveDate> {
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(d);
    }
    // Accept RFC3339 timestamps and take the date part.
    if s.len() >= 10
        && let Ok(d) = NaiveDate::parse_from_str(&s[..10], "%Y-%m-%d")
    {
        return Some(d);
    }
    None
}

/// Month-of-year seasonality from at least three full calendar years of data.
/// Returns a JSON-friendly object used by `seasonality`.
pub fn seasonality(dates: &[String], values: &[f64]) -> serde_json::Value {
    let n = dates.len().min(values.len());
    let (dates, values) = (&dates[..n], &values[..n]);
    let parsed: Vec<NaiveDate> = dates.iter().filter_map(|d| parse_date(d)).collect();
    if parsed.len() != n || n == 0 {
        return serde_json::json!({
            "seasonal": null,
            "reason": "No dated data points were returned."
        });
    }
    let years: std::collections::BTreeSet<i32> = parsed.iter().map(|d| d.year()).collect();
    let mut by_month: Vec<Vec<f64>> = vec![Vec::new(); 12];
    for (d, v) in parsed.iter().zip(values) {
        by_month[(d.month0()) as usize].push(*v);
    }
    let full_years: Vec<i32> = years
        .iter()
        .copied()
        .filter(|y| {
            (1..=12).all(|m| {
                by_month[m - 1].iter().enumerate().any(|_| true)
                    && parsed.iter().any(|d| d.year() == *y && d.month() as usize == m)
            })
        })
        .collect();
    let nonzero_years = years
        .iter()
        .filter(|y| {
            parsed
                .iter()
                .zip(values)
                .any(|(d, v)| d.year() == **y && *v > 0.0)
        })
        .count();
    if full_years.len() < 3 || nonzero_years < 3 {
        return serde_json::json!({
            "seasonal": null,
            "years_covered": full_years.len(),
            "reason": format!("Seasonality needs at least 3 full calendar years of non-zero data; only {} full year(s) and {} non-zero year(s) are available. Use timeframe 'today 5-y' or 'all'.", full_years.len(), nonzero_years),
        });
    }
    let month_means: Vec<f64> = by_month
        .iter()
        .map(|v| if v.is_empty() { 0.0 } else { mean(v) })
        .collect();
    let overall = mean(&month_means);
    if overall <= 1e-9 {
        return serde_json::json!({
            "seasonal": null,
            "years_covered": full_years.len(),
            "reason": "Monthly averages are all zero; no seasonal signal can be measured."
        });
    }
    let index: Vec<f64> = month_means.iter().map(|m| round1(m / overall * 100.0)).collect();
    let grand = mean(values);
    let ss_total: f64 = values.iter().map(|v| (v - grand).powi(2)).sum();
    let ss_between: f64 = by_month
        .iter()
        .enumerate()
        .filter(|(_, vals)| !vals.is_empty())
        .map(|(m, vals)| vals.len() as f64 * (month_means[m] - grand).powi(2))
        .sum();
    let strength = if ss_total > 1e-9 {
        (ss_between / ss_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut order: Vec<usize> = (0..12).collect();
    order.sort_by(|a, b| {
        index[*b]
            .partial_cmp(&index[*a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let month_names = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];

    // Peak = strongest month. If several strong months are adjacent, the peak window
    // starts at the first of the contiguous top months.
    let peak_month = order[0]; // 0-based
    let top_indices: Vec<usize> = order
        .iter()
        .copied()
        .filter(|m| index[*m] >= index[peak_month] * 0.92)
        .collect();
    let mut peak_start = peak_month;
    for m in &top_indices {
        let contiguous = (*m..=peak_month).all(|x| top_indices.contains(&x))
            || (*m..=*m).any(|x| top_indices.contains(&x));
        let _ = contiguous;
    }
    // Walk backwards from the strongest month while the previous month is also "top".
    for step in 1..=6 {
        let prev = (peak_month + 12 - step) % 12;
        if top_indices.contains(&prev) && index[prev] >= index[peak_month] * 0.94 {
            peak_start = prev;
        } else {
            break;
        }
    }
    let trough_months: Vec<usize> = order
        .iter()
        .rev()
        .take(2)
        .filter(|m| index[**m] <= 92.0)
        .copied()
        .collect();
    let weak = trough_months.first().copied().unwrap_or(order[11]);

    let today = chrono::Utc::now().date_naive();
    let (next_peak_year, expected_date, publish_by, days_until) = next_occurrence(today, peak_start);
    let in_peak_now = {
        let now_m = today.month0() as usize;
        let span = (peak_month + 12 - peak_start) % 12;
        let from_start = (now_m + 12 - peak_start) % 12;
        from_start <= span
    };
    let label = if strength >= 0.55 {
        "strongly seasonal"
    } else if strength >= 0.28 {
        "moderately seasonal"
    } else {
        "weakly seasonal"
    };
    let peak_names: Vec<&str> = order.iter().take(3).map(|m| month_names[*m]).collect();
    let insight = format!(
        "{label}: demand usually peaks in {} (index {} vs 100 average) and bottoms in {}. Seasonal strength {:.2} (share of variance explained by month). Next peak window starts {}; a good publish-by date is {} ({:+} days from today).{}",
        month_names[peak_month],
        index[peak_month],
        month_names[weak],
        strength,
        expected_date,
        publish_by,
        days_until,
        if in_peak_now {
            " The market is inside its peak window right now."
        } else {
            ""
        }
    );

    serde_json::json!({
        "seasonal": true,
        "years_covered": full_years.len(),
        "monthly_index": month_names.iter().enumerate().map(|(i, name)| serde_json::json!({"month": name, "index": index[i]})).collect::<Vec<_>>(),
        "peak_months": peak_names,
        "peak_month": month_names[peak_month],
        "peak_window_start": month_names[peak_start],
        "trough_months": trough_months.iter().map(|m| month_names[*m]).collect::<Vec<_>>(),
        "seasonal_strength": round2(strength),
        "label": label,
        "next_peak": {
            "year": next_peak_year,
            "expected_start": expected_date,
            "publish_by": publish_by,
            "days_until_start": days_until,
            "in_peak_now": in_peak_now
        },
        "insight": insight,
        "method": "monthly means across full calendar years, strength = between-month variance / total variance; publish-by is 6 weeks before the peak window",
    })
}

fn next_occurrence(today: NaiveDate, month0: usize) -> (i32, String, String, i64) {
    let mut year = today.year();
    let mut start = NaiveDate::from_ymd_opt(year, month0 as u32 + 1, 1).unwrap_or(today);
    if start < today - Duration::days(45) {
        year += 1;
        start = NaiveDate::from_ymd_opt(year, month0 as u32 + 1, 1).unwrap_or(today);
    }
    let publish = start - Duration::days(42);
    let days_until = (start - today).num_days();
    (
        year,
        start.format("%Y-%m-%d").to_string(),
        publish.format("%Y-%m-%d").to_string(),
        days_until,
    )
}

/// Damped Holt linear trend with optional month-of-year seasonal factors.
/// Forecasts `horizon_days` ahead from the last observation (step = median spacing,
/// capped at 60 points). Returns `None` for very short series.
pub fn forecast(dates: &[String], values: &[f64], horizon_days: i64) -> Option<ForecastResult> {
    let n = dates.len().min(values.len());
    let (dates, values) = (&dates[..n], &values[..n]);
    if n < 5 {
        return None;
    }
    let parsed: Vec<NaiveDate> = dates.iter().filter_map(|d| parse_date(d)).collect();
    if parsed.len() != n {
        return None;
    }
    let mut gaps: Vec<i64> = parsed
        .windows(2)
        .map(|w| (w[1] - w[0]).num_days())
        .filter(|g| *g > 0)
        .collect();
    gaps.sort_unstable();
    let step_days = gaps.get(gaps.len() / 2).copied().unwrap_or(7).clamp(1, 31);
    let target_steps = ((horizon_days + step_days - 1) / step_days).clamp(1, 60) as usize;
    // Cap at ~110 days for daily series so the fan chart stays readable.
    let span_days = (parsed[n - 1] - parsed[0]).num_days();

    let use_season = span_days >= 700 && step_days <= 8;
    let mut factors = [1.0_f64; 12];
    let mut adjusted: Vec<f64> = values.to_vec();
    if use_season {
        let mut sums = [0.0_f64; 12];
        let mut counts = [0usize; 12];
        for (d, v) in parsed.iter().zip(values) {
            sums[d.month0() as usize] += *v;
            counts[d.month0() as usize] += 1;
        }
        let mut raw = [0.0_f64; 12];
        let mut valid = [false; 12];
        for m in 0..12 {
            if counts[m] > 0 {
                raw[m] = sums[m] / counts[m] as f64;
                valid[m] = true;
            }
        }
        let valid_vals: Vec<f64> = (0..12).filter(|m| valid[*m]).map(|m| raw[m]).collect();
        let base = if valid_vals.is_empty() {
            0.0
        } else {
            mean(&valid_vals)
        };
        if base > 1e-6 {
            let mut filled = raw;
            // Fill missing months from the nearest valid month.
            for m in 0..12 {
                if !valid[m] {
                    filled[m] = base;
                }
            }
            for m in 0..12 {
                factors[m] = (filled[m] / base).clamp(0.5, 1.8);
            }
            adjusted = parsed
                .iter()
                .zip(values)
                .map(|(d, v)| *v / factors[d.month0() as usize])
                .collect();
        }
    }

    // Damped Holt linear trend.
    let alpha = 0.35_f64;
    let beta = 0.12_f64;
    let phi = 0.90_f64;
    let mut level = adjusted[0];
    let mut trend = if adjusted.len() > 1 {
        adjusted[1] - adjusted[0]
    } else {
        0.0
    };
    let mut residuals: Vec<f64> = Vec::new();
    for &y in adjusted.iter().skip(1) {
        let pred = level + phi * trend;
        residuals.push(y - pred);
        let new_level = alpha * y + (1.0 - alpha) * (level + phi * trend);
        let new_trend = beta * (new_level - level) + (1.0 - beta) * phi * trend;
        level = new_level;
        trend = new_trend;
    }
    let resid_std = stddev(&residuals).max(0.5);
    let last = parsed[n - 1];
    let mut points = Vec::with_capacity(target_steps);
    let mut phi_sum = 0.0;
    for h in 1..=target_steps {
        phi_sum += phi.powi(h as i32);
        let raw = level + phi_sum * trend;
        let date = last + Duration::days(step_days * h as i64);
        let factor = if use_season {
            factors[date.month0() as usize]
        } else {
            1.0
        };
        let val = (raw * factor).clamp(0.0, 100.0);
        let band = 1.28 * resid_std * (h as f64).sqrt() * factor;
        let lower = (val - band).clamp(0.0, 100.0);
        let upper = (val + band).min(100.0);
        points.push(ForecastPoint {
            date: date.format("%Y-%m-%d").to_string(),
            value: round1(val),
            lower: round1(lower),
            upper: round1(upper),
        });
    }
    let mean_abs_resid: f64 = mean(&residuals.iter().map(|r| r.abs()).collect::<Vec<_>>());
    let confidence = if resid_std <= 6.0 && mean_abs_resid <= 5.0 {
        "medium"
    } else {
        "low"
    };
    Some(ForecastResult {
        method: if use_season {
            "damped Holt linear trend on month-deseasonalised data (alpha 0.35, beta 0.12, phi 0.90) with month factors; 80% band from residual error".into()
        } else {
            "damped Holt linear trend (alpha 0.35, beta 0.12, phi 0.90); 80% band from residual error".into()
        },
        horizon_days,
        step_days,
        points,
        residual_std: round1(resid_std),
        confidence: confidence.into(),
        caveat: "Forecasts extrapolate Google's relative 0-100 index, not search volume. A structural break (news event, season change, algorithm or sampling change) invalidates the band. Use for planning ranges, not precise predictions.".into(),
    })
}

/// Merge level-shift artifacts that occur on the same date across keywords and flag
/// the known Google sampling step. Mutates summaries in place.
pub fn annotate_shared_shifts(summaries: &mut [(String, SeriesSummary)]) {
    const KNOWN_SOURCE_SHIFTS: &[(&str, &str)] = &[(
        "2026-07-12",
        "Observed shared step-down across unrelated keywords in the week of 2026-07-12; treat growth spanning it as a probable sampling artifact.",
    )];
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, s) in summaries.iter() {
        if let Some(ls) = &s.level_shift {
            *counts.entry(ls.date.clone()).or_insert(0) += 1;
        }
    }
    for (_, s) in summaries.iter_mut() {
        if let Some(ls) = &mut s.level_shift {
            let shared = counts.get(&ls.date).copied().unwrap_or(0) >= 2;
            let known = KNOWN_SOURCE_SHIFTS.iter().find(|(d, _)| {
                parse_date(d)
                    .zip(parse_date(&ls.date))
                    .map(|(a, b)| ((a - b).num_days()).abs() <= 7)
                    .unwrap_or(false)
            });
            if let Some((_, note)) = known {
                ls.likely_artifact = true;
                ls.note = Some(format!("known_source_shift: {note}"));
            } else if shared {
                ls.likely_artifact = true;
                ls.note = Some("A step on the same date appears in multiple keywords: likely a source/sampling artifact, not a real demand change.".into());
            }
            if ls.likely_artifact && !s.warnings.iter().any(|w| w.starts_with("likely_artifact")) {
                s.warnings.push(format!(
                    "likely_artifact: level shift on {} may distort growth figures.",
                    ls.date
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weekly_dates(n: usize) -> Vec<String> {
        let start = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        (0..n)
            .map(|i| {
                (start + Duration::days(i as i64 * 7))
                    .format("%Y-%m-%d")
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn ols_and_theil_sen_recover_line() {
        let xs: Vec<f64> = (0..20).map(|i| i as f64).collect();
        let ys: Vec<f64> = xs.iter().map(|x| 3.0 + 2.0 * x).collect();
        let (slope, intercept, r2) = ols(&xs, &ys);
        assert!((slope - 2.0).abs() < 1e-9);
        assert!((intercept - 3.0).abs() < 1e-9);
        assert!((r2 - 1.0).abs() < 1e-9);
        assert!((theil_sen(&xs, &ys) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn mann_kendall_detects_monotone_trend() {
        let rising: Vec<f64> = (0..20).map(|i| 10.0 + i as f64).collect();
        let (tau, z, p) = mann_kendall(&rising);
        assert!(tau > 0.9 && z > 3.0 && p < 0.01, "tau={tau} z={z} p={p}");
        let flat = vec![50.0; 20];
        let (tau, _, p) = mann_kendall(&flat);
        assert_eq!(tau, 0.0);
        assert_eq!(p, 1.0);
    }

    #[test]
    fn summary_rising_series_is_accelerating_and_not_thin() {
        let dates = weekly_dates(40);
        let values: Vec<f64> = (0..40).map(|i| 10.0 + i as f64 * 2.0).collect();
        let s = summarize(&dates, &values, 280.0);
        assert_eq!(s.direction, "rising");
        assert_eq!(s.direction_now, "rising");
        assert!(matches!(
            s.lifecycle.stage.as_str(),
            "accelerating" | "emerging" | "peaking"
        ));
        assert!(!s.thin_data);
        assert!(s.growth_3m.is_some());
        assert!(s.mk_p < 0.05);
        assert!(s.insight.contains("lifecycle"));
    }

    #[test]
    fn summary_declining_and_short_windows() {
        let dates = weekly_dates(40);
        let values: Vec<f64> = (0..40).map(|i| (100.0 - i as f64 * 2.2).max(2.0)).collect();
        let s = summarize(&dates, &values, 280.0);
        assert_eq!(s.direction_now, "falling");
        assert!(matches!(
            s.lifecycle.stage.as_str(),
            "declining" | "peaking" | "dormant" | "volatile"
        ));

        let short_dates = weekly_dates(10);
        let short_values: Vec<f64> = (0..10).map(|i| 30.0 + i as f64).collect();
        let s2 = summarize(&short_dates, &short_values, 70.0);
        assert_eq!(s2.lifecycle.stage, "unknown");
        assert!(s2.growth_3m.is_none());
    }

    #[test]
    fn thin_data_is_flagged_and_never_skipped() {
        let dates = weekly_dates(30);
        let mut values = vec![0.0; 30];
        values[5] = 12.0;
        values[17] = 20.0;
        values[29] = 4.0;
        let s = summarize(&dates, &values, 200.0);
        assert!(s.thin_data);
        assert_ne!(s.lifecycle.stage, "declining");
        assert!(s.warnings.iter().any(|w| w.starts_with("thin_data")));
    }

    #[test]
    fn level_shift_detected() {
        let dates = weekly_dates(30);
        let mut values: Vec<f64> = (0..30).map(|i| 60.0 + (i % 3) as f64).collect();
        for v in values.iter_mut().skip(15) {
            *v += 35.0;
        }
        let s = summarize(&dates, &values, 210.0);
        let ls = s.level_shift.expect("shift");
        assert_eq!(ls.direction, "up");
        assert!(ls.t_stat > 3.0);
        assert_eq!(ls.date, dates[15]);
    }

    #[test]
    fn shared_level_shift_flagged_as_artifact() {
        let dates = weekly_dates(30);
        let mut values: Vec<f64> = (0..30).map(|i| 60.0 + (i % 3) as f64).collect();
        for v in values.iter_mut().skip(12) {
            *v -= 30.0;
        }
        let mut summaries: Vec<(String, SeriesSummary)> = ["a", "b"]
            .iter()
            .map(|k| (k.to_string(), summarize(&dates, &values, 210.0)))
            .collect();
        annotate_shared_shifts(&mut summaries);
        let ls = summaries[0].1.level_shift.as_ref().unwrap();
        assert!(ls.likely_artifact);
        assert!(
            summaries[0]
                .1
                .warnings
                .iter()
                .any(|w| w.starts_with("likely_artifact"))
        );
    }

    #[test]
    fn seasonality_requires_three_years_and_finds_peak() {
        // 4 years of weekly data peaking in December.
        let start = NaiveDate::from_ymd_opt(2022, 1, 3).unwrap();
        let mut dates = Vec::new();
        let mut values = Vec::new();
        for w in 0..(4 * 52) {
            let d = start + Duration::days(w * 7);
            dates.push(d.format("%Y-%m-%d").to_string());
            let v = if d.month() == 12 {
                95.0
            } else if d.month() == 1 {
                20.0
            } else {
                50.0
            };
            values.push(v);
        }
        let s = seasonality(&dates, &values);
        assert_eq!(s["seasonal"], true);
        assert_eq!(s["peak_month"], "December");
        assert!(s["seasonal_strength"].as_f64().unwrap() > 0.5);
        assert_eq!(s["next_peak"]["publish_by"].as_str().unwrap().len(), 10);

        let short = seasonality(&dates[..100], &values[..100]);
        assert!(short["seasonal"].is_null());
    }

    #[test]
    fn forecast_is_bounded_and_trending() {
        let dates = weekly_dates(60);
        let values: Vec<f64> = (0..60).map(|i| 20.0 + i as f64 * 1.0).collect();
        let f = forecast(&dates, &values, 28).unwrap();
        assert_eq!(f.step_days, 7);
        assert_eq!(f.points.len(), 4);
        for w in f.points.windows(2) {
            assert!(w[1].value >= w[0].value - 1.0);
        }
        for p in &f.points {
            assert!(p.lower <= p.value && p.value <= p.upper);
            assert!(p.value >= 0.0 && p.value <= 100.0);
        }
        assert!(forecast(&dates[..3], &values[..3], 28).is_none());
    }

    #[test]
    fn round_helpers() {
        assert_eq!(round1(1.25), 1.3);
        assert_eq!(round2(0.1234), 0.12);
        assert_eq!(round3(-0.0004), -0.0);
    }
}
