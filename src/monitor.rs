use crate::zara::SizeInfo;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const RECOMMENDED_INTERVAL_SECS: u64 = 45;
pub const ALLOWED_INTERVALS: &[u64] = &[30, 45, 60, 90, 120];
pub const MAX_BACKOFF_SECS: u64 = 900;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StockDiff {
    pub trigger_target_red_alert: bool,
    pub target_currently_available: bool,
    pub newly_available_target_sizes: Vec<String>,
    pub newly_available_other_sizes: Vec<String>,
    pub all_available_other_sizes: Vec<String>,
}

/// Tracks previous availability per size so we alert immediately on first discovery
/// or any unavailable -> available transition, without repeatedly spamming while a
/// size remains steadily available across consecutive checks.
#[derive(Debug, Default)]
pub struct StockTracker {
    has_initialized: bool,
    prev_available: HashMap<String, bool>,
    prev_targets: HashSet<String>,
}

impl StockTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears tracked state so switching to a different product URL evaluates cleanly.
    pub fn reset(&mut self) {
        self.has_initialized = false;
        self.prev_available.clear();
        self.prev_targets.clear();
    }

    pub fn evaluate(&mut self, sizes: &[SizeInfo], target_sizes: &[String]) -> StockDiff {
        if sizes.is_empty() {
            return StockDiff {
                trigger_target_red_alert: false,
                target_currently_available: false,
                newly_available_target_sizes: Vec::new(),
                newly_available_other_sizes: Vec::new(),
                all_available_other_sizes: Vec::new(),
            };
        }

        let target_set: HashSet<String> = target_sizes
            .iter()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .collect();

        let mut trigger_target_red_alert = false;
        let mut target_currently_available = false;
        let mut newly_available_target_sizes = Vec::new();
        let mut newly_available_other_sizes = Vec::new();
        let mut all_available_other_sizes = Vec::new();
        let mut next_available: HashMap<String, bool> = HashMap::with_capacity(sizes.len());

        for size in sizes {
            let key = size.name.trim().to_ascii_uppercase();
            let is_target = target_set.contains(&key);
            let was_in_targets = self.prev_targets.contains(&key);
            let already_marked_available = next_available.get(&key).copied().unwrap_or(false);
            let was_available = self.prev_available.get(&key).copied().unwrap_or(false);
            let now_available = size.is_available;

            if is_target {
                target_currently_available |= now_available;
                if now_available
                    && !already_marked_available
                    && (!self.has_initialized || !was_available || !was_in_targets)
                {
                    trigger_target_red_alert = true;
                    newly_available_target_sizes.push(size.name.clone());
                }
            } else {
                if now_available && !already_marked_available {
                    all_available_other_sizes.push(size.name.clone());
                }
                if now_available
                    && !already_marked_available
                    && (!self.has_initialized || !was_available)
                {
                    newly_available_other_sizes.push(size.name.clone());
                }
            }

            let entry = next_available.entry(key).or_insert(false);
            *entry |= now_available;
        }

        // Replace previous map wholesale so sizes temporarily omitted by Zara when sold out
        // are treated as unavailable and will properly re-alert when they reappear in stock.
        self.prev_available = next_available;
        self.prev_targets = target_set;
        self.has_initialized = true;

        StockDiff {
            trigger_target_red_alert,
            target_currently_available,
            newly_available_target_sizes,
            newly_available_other_sizes,
            all_available_other_sizes,
        }
    }
}

/// Draws a smooth, bell-curved offset in `[-span, +span]` using a Bates(3) distribution
/// (mean of 3 independent uniforms), avoiding artificial rectangular jitter edges.
fn bates3_jitter_offset(rng: &mut impl Rng, span: i64) -> i64 {
    if span <= 0 {
        return 0;
    }
    let u = (rng.gen_range(-1.0_f64..=1.0_f64)
        + rng.gen_range(-1.0_f64..=1.0_f64)
        + rng.gen_range(-1.0_f64..=1.0_f64))
        / 3.0;
    (u * (span as f64)).round() as i64
}

/// Computes the next polling delay with Bates(3) human-like bell-curve jitter (±20%)
/// and exponential backoff when Zara rate-limits or errors occur.
pub fn compute_next_delay_secs(base_interval_secs: u64, consecutive_errors: u32) -> u64 {
    let clamped_base = base_interval_secs.clamp(25, 600);
    let mut rng = rand::thread_rng();

    if consecutive_errors == 0 {
        let jitter_span = ((clamped_base as f64) * 0.20).round() as i64;
        let offset = bates3_jitter_offset(&mut rng, jitter_span);
        return (clamped_base as i64 + offset).max(24) as u64;
    }

    // Exponential backoff: 120s -> 240s -> 480s -> 900s (capped), plus triangular positive jitter
    let shift = (consecutive_errors - 1).min(4);
    let backoff_base = (120u64.saturating_mul(1u64 << shift)).min(MAX_BACKOFF_SECS);
    let u = (rng.gen_range(0.0_f64..=1.0_f64) + rng.gen_range(0.0_f64..=1.0_f64)) * 0.5;
    let extra_jitter = (u * 25.0).round() as u64;
    (backoff_base + extra_jitter).min(MAX_BACKOFF_SECS)
}

/// Computes the global inter-request spacing across all eligible items,
/// integrating RFC 6298 congestion feedback while guaranteeing a safe floor (>= 15s).
pub fn compute_adaptive_delay_secs(
    base_interval_secs: u64,
    consecutive_errors: u32,
    eligible_items: usize,
    congestion_factor: f64,
) -> u64 {
    let delay = compute_next_delay_secs(base_interval_secs, consecutive_errors);
    if consecutive_errors > 0 {
        return delay;
    }
    let cf = congestion_factor.clamp(1.0, 1.75);
    let scaled = ((delay as f64) * cf).round() as u64;
    let divisor = eligible_items.max(1) as u64;
    (scaled / divisor).max(15)
}

/// Geometric per-item cooldown for HTTP 404/410 (removed/moved products):
/// 5m -> 10m -> 20m -> 40m -> 60m (capped), preventing dead links from wasting budget.
pub fn not_found_cooldown_secs(consecutive_404s: u32) -> u64 {
    if consecutive_404s == 0 {
        return 0;
    }
    let shift = (consecutive_404s - 1).min(4);
    (300u64.saturating_mul(1u64 << shift)).min(3600)
}

/// RFC 6298 EWMA/EWVAR latency estimator with AIMD proactive congestion control.
/// Detects edge/Akamai latency inflation early and widens spacing before 403/429 blocks occur.
#[derive(Debug, Clone)]
pub struct LatencyEstimator {
    srtt_ms: f64,
    rttvar_ms: f64,
    congestion_factor: f64,
    samples: u64,
}

impl Default for LatencyEstimator {
    fn default() -> Self {
        Self {
            srtt_ms: 0.0,
            rttvar_ms: 0.0,
            congestion_factor: 1.0,
            samples: 0,
        }
    }
}

impl LatencyEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn congestion_factor(&self) -> f64 {
        self.congestion_factor
    }

    pub fn srtt_ms(&self) -> Option<u64> {
        (self.samples > 0).then_some(self.srtt_ms.round() as u64)
    }

    pub fn record_success(&mut self, latency_ms: u64) -> f64 {
        let sample = (latency_ms as f64).clamp(20.0, 30_000.0);
        if self.samples == 0 {
            self.srtt_ms = sample;
            self.rttvar_ms = sample * 0.5;
            self.samples = 1;
            if sample > 2200.0 {
                self.congestion_factor = 1.20;
            }
            return self.congestion_factor;
        }

        let err = sample - self.srtt_ms;
        let anomaly_threshold = (self.srtt_ms + 2.5 * self.rttvar_ms).max(1200.0);

        if sample > anomaly_threshold {
            let excess = ((sample - anomaly_threshold) / self.srtt_ms.max(400.0)).clamp(0.1, 2.0);
            self.congestion_factor = (self.congestion_factor + 0.14 * excess).min(1.75);
        } else {
            self.congestion_factor = (1.0 + (self.congestion_factor - 1.0) * 0.82).max(1.0);
            if (self.congestion_factor - 1.0) < 0.01 {
                self.congestion_factor = 1.0;
            }
        }

        // RFC 6298 smoothing constants: alpha = 1/8, beta = 1/4
        self.srtt_ms += 0.125 * err;
        self.rttvar_ms += 0.25 * (err.abs() - self.rttvar_ms);
        self.samples = self.samples.saturating_add(1);
        self.congestion_factor
    }

    pub fn record_rate_limit(&mut self) -> f64 {
        self.congestion_factor = (self.congestion_factor + 0.35).min(1.75);
        self.congestion_factor
    }
}

#[derive(Debug, Clone)]
pub struct ItemScheduleInput {
    pub id: String,
    pub pinned: bool,
    pub is_active_view: bool,
    pub has_target_coming_or_back_soon: bool,
    pub has_any_low_stock: bool,
    pub all_targets_in_stock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerDecision {
    RunNow(String),
    WaitUntil(Instant),
    Empty,
}

#[derive(Debug, Clone, Default)]
struct ItemRuntimeStats {
    last_checked: Option<Instant>,
    last_stock_change: Option<Instant>,
    consecutive_404s: u32,
    cooldown_until: Option<Instant>,
}

/// Starvation-free Weighted Virtual Earliest-Deadline-First scheduler with a
/// Hawkes-style exponentially decaying restock-wave kernel and per-item 404 isolation.
#[derive(Debug, Default)]
pub struct AdaptiveScheduler {
    stats: HashMap<String, ItemRuntimeStats>,
}

impl AdaptiveScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bounded urgency weight in `[0.65, 2.50]`.
    pub fn urgency_weight(&self, item: &ItemScheduleInput, now: Instant) -> f64 {
        let mut w = 1.0_f64;

        if let Some(last_chg) = self.stats.get(&item.id).and_then(|s| s.last_stock_change) {
            let dt = now.saturating_duration_since(last_chg).as_secs_f64();
            if dt <= 1800.0 {
                w += 0.80 * (-dt / 600.0).exp();
            }
        }
        if item.has_target_coming_or_back_soon {
            w += 0.35;
        }
        if item.has_any_low_stock {
            w += 0.25;
        }
        if item.pinned {
            w += 0.30;
        }
        if item.is_active_view {
            w += 0.15;
        }
        if item.all_targets_in_stock {
            w -= 0.25;
        }

        w.clamp(0.65, 2.50)
    }

    pub fn select_next(&self, items: &[ItemScheduleInput], now: Instant) -> SchedulerDecision {
        if items.is_empty() {
            return SchedulerDecision::Empty;
        }

        let mut eligible: Vec<&ItemScheduleInput> = Vec::with_capacity(items.len());
        let mut earliest_cooldown: Option<Instant> = None;

        for item in items {
            let blocked_until = self
                .stats
                .get(&item.id)
                .and_then(|st| st.cooldown_until)
                .filter(|&until| until > now);
            if let Some(until) = blocked_until {
                earliest_cooldown = Some(match earliest_cooldown {
                    Some(prev) => prev.min(until),
                    None => until,
                });
            } else {
                eligible.push(item);
            }
        }

        if eligible.is_empty() {
            return match earliest_cooldown {
                Some(until) => SchedulerDecision::WaitUntil(until),
                None => SchedulerDecision::Empty,
            };
        }

        // Unchecked items run immediately (active view > pinned > urgency weight)
        let mut best_unchecked: Option<(&ItemScheduleInput, u8, u8, f64)> = None;
        for item in &eligible {
            let never_checked = self
                .stats
                .get(&item.id)
                .and_then(|st| st.last_checked)
                .is_none();
            if never_checked {
                let w = self.urgency_weight(item, now);
                let key = (item.is_active_view as u8, item.pinned as u8, w);
                let better = match best_unchecked {
                    None => true,
                    Some((_, av, pn, bw)) => {
                        (key.0, key.1) > (av, pn)
                            || ((key.0, key.1) == (av, pn) && key.2.total_cmp(&bw).is_gt())
                    }
                };
                if better {
                    best_unchecked = Some((item, key.0, key.1, key.2));
                }
            }
        }
        if let Some((item, _, _, _)) = best_unchecked {
            return SchedulerDecision::RunNow(item.id.clone());
        }

        // Starvation-free Weighted Virtual EDF: argmax_i (elapsed_i * urgency_weight_i)
        let mut best: Option<(&ItemScheduleInput, f64)> = None;
        for item in &eligible {
            let elapsed = self
                .stats
                .get(&item.id)
                .and_then(|st| st.last_checked)
                .map(|t| now.saturating_duration_since(t).as_secs_f64().max(0.001))
                .unwrap_or(1.0);
            let score = elapsed * self.urgency_weight(item, now);
            let better = match best {
                None => true,
                Some((_, best_score)) => score.total_cmp(&best_score).is_gt(),
            };
            if better {
                best = Some((item, score));
            }
        }

        match best {
            Some((item, _)) => SchedulerDecision::RunNow(item.id.clone()),
            None => SchedulerDecision::Empty,
        }
    }

    pub fn record_checked(&mut self, id: &str, now: Instant, stock_changed: bool) {
        let entry = self.stats.entry(id.to_string()).or_default();
        entry.last_checked = Some(now);
        entry.consecutive_404s = 0;
        entry.cooldown_until = None;
        if stock_changed {
            entry.last_stock_change = Some(now);
        }
    }

    pub fn record_transient_error(&mut self, id: &str, now: Instant) {
        let entry = self.stats.entry(id.to_string()).or_default();
        entry.last_checked = Some(now);
    }

    pub fn record_not_found(&mut self, id: &str, now: Instant) -> u64 {
        let entry = self.stats.entry(id.to_string()).or_default();
        entry.last_checked = Some(now);
        entry.consecutive_404s = entry.consecutive_404s.saturating_add(1);
        let cd_secs = not_found_cooldown_secs(entry.consecutive_404s);
        entry.cooldown_until = Some(now + Duration::from_secs(cd_secs));
        cd_secs
    }

    pub fn clear_cooldown(&mut self, id: &str) {
        if let Some(entry) = self.stats.get_mut(id) {
            entry.consecutive_404s = 0;
            entry.cooldown_until = None;
        }
    }

    pub fn retain_ids(&mut self, valid_ids: &HashSet<String>) {
        self.stats.retain(|id, _| valid_ids.contains(id));
    }

    pub fn eligible_count(&self, ids: &[String], now: Instant) -> usize {
        ids.iter()
            .filter(|id| {
                !self
                    .stats
                    .get(id.as_str())
                    .and_then(|st| st.cooldown_until)
                    .map(|until| until > now)
                    .unwrap_or(false)
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zara::SizeAvailability;

    fn mk_size(name: &str, avail: SizeAvailability) -> SizeInfo {
        let is_target_m = name.eq_ignore_ascii_case("M");
        SizeInfo {
            id: None,
            sku: None,
            name: name.to_string(),
            status_key: avail.status_key().to_string(),
            status_label: avail.label_tr().to_string(),
            is_available: avail.is_available(),
            is_target_m,
            availability: avail,
        }
    }

    #[test]
    fn alerts_immediately_if_target_size_is_in_stock_on_first_poll() {
        let targets = vec!["M".to_string(), "L".to_string()];
        let mut tracker = StockTracker::new();
        let diff = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::InStock),
                mk_size("L", SizeAvailability::OutOfStock),
            ],
            &targets,
        );
        assert!(diff.trigger_target_red_alert);
        assert!(diff.target_currently_available);
        assert_eq!(diff.newly_available_target_sizes, vec!["M".to_string()]);
        assert!(diff.newly_available_other_sizes.is_empty());

        // Second poll with M still in stock must NOT re-spam red alert
        let diff2 = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::LowOnStock),
                mk_size("L", SizeAvailability::OutOfStock),
            ],
            &targets,
        );
        assert!(!diff2.trigger_target_red_alert);
        assert!(diff2.target_currently_available);

        // Another target size (L) restocks -> MUST trigger red alert for L!
        let diff3 = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::LowOnStock),
                mk_size("L", SizeAvailability::InStock),
            ],
            &targets,
        );
        assert!(diff3.trigger_target_red_alert);
        assert_eq!(diff3.newly_available_target_sizes, vec!["L".to_string()]);

        // If M sells out and then restocks again, MUST alert again!
        let _ = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::OutOfStock),
                mk_size("L", SizeAvailability::OutOfStock),
            ],
            &targets,
        );
        let diff5 = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::LowOnStock),
                mk_size("L", SizeAvailability::OutOfStock),
            ],
            &targets,
        );
        assert!(diff5.trigger_target_red_alert);
        assert_eq!(diff5.newly_available_target_sizes, vec!["M".to_string()]);
    }

    #[test]
    fn empty_target_list_treats_all_sizes_as_standard_notifications() {
        let mut tracker = StockTracker::new();
        let diff = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::InStock),
                mk_size("M", SizeAvailability::InStock),
            ],
            &[],
        );
        assert!(!diff.trigger_target_red_alert);
        assert!(!diff.target_currently_available);
        assert_eq!(
            diff.newly_available_other_sizes,
            vec!["S".to_string(), "M".to_string()]
        );
    }

    #[test]
    fn re_alerts_when_size_is_temporarily_omitted_while_sold_out_then_returns() {
        let targets = vec!["M".to_string()];
        let mut tracker = StockTracker::new();
        let d1 = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::InStock),
                mk_size("L", SizeAvailability::InStock),
            ],
            &targets,
        );
        assert!(d1.trigger_target_red_alert);
        assert_eq!(d1.newly_available_other_sizes, vec!["L".to_string()]);

        // Zara omits M and L completely while sold out
        let d2 = tracker.evaluate(&[mk_size("S", SizeAvailability::ComingSoon)], &targets);
        assert!(!d2.trigger_target_red_alert);
        assert!(!d2.target_currently_available);

        // M and L reappear in stock -> MUST re-alert!
        let d3 = tracker.evaluate(
            &[
                mk_size("S", SizeAvailability::ComingSoon),
                mk_size("M", SizeAvailability::LowOnStock),
                mk_size("L", SizeAvailability::InStock),
            ],
            &targets,
        );
        assert!(d3.trigger_target_red_alert);
        assert!(d3.target_currently_available);
        assert_eq!(d3.newly_available_other_sizes, vec!["L".to_string()]);
    }

    #[test]
    fn reset_clears_previous_availability_for_url_switch() {
        let targets = vec!["M".to_string()];
        let mut tracker = StockTracker::new();
        let d1 = tracker.evaluate(&[mk_size("M", SizeAvailability::InStock)], &targets);
        assert!(d1.trigger_target_red_alert);

        let d2 = tracker.evaluate(&[mk_size("M", SizeAvailability::InStock)], &targets);
        assert!(!d2.trigger_target_red_alert);

        tracker.reset();
        let d3 = tracker.evaluate(&[mk_size("M", SizeAvailability::InStock)], &targets);
        assert!(d3.trigger_target_red_alert);
    }

    #[test]
    fn backoff_scales_and_caps_safely() {
        for _ in 0..30 {
            let normal_30 = compute_next_delay_secs(30, 0);
            assert!((24..=36).contains(&normal_30));

            let normal_45 = compute_next_delay_secs(45, 0);
            assert!((36..=54).contains(&normal_45));

            let err1 = compute_next_delay_secs(45, 1);
            assert!((120..=145).contains(&err1));

            let err2 = compute_next_delay_secs(45, 2);
            assert!((240..=265).contains(&err2));

            let err_high = compute_next_delay_secs(45, 10);
            assert!(err_high <= MAX_BACKOFF_SECS);
        }
    }

    #[test]
    fn alerts_when_already_available_size_is_newly_added_to_targets() {
        let mut tracker = StockTracker::new();
        let sizes = [
            mk_size("M", SizeAvailability::OutOfStock),
            mk_size("L", SizeAvailability::InStock),
        ];

        // Initially only M is targeted; L is reported as an "other" size
        let d1 = tracker.evaluate(&sizes, &["M".to_string()]);
        assert!(!d1.trigger_target_red_alert);
        assert_eq!(d1.newly_available_other_sizes, vec!["L".to_string()]);

        // User adds L to target sizes while L is still in stock -> must alert once
        let d2 = tracker.evaluate(&sizes, &["M".to_string(), "L".to_string()]);
        assert!(d2.trigger_target_red_alert);
        assert_eq!(d2.newly_available_target_sizes, vec!["L".to_string()]);

        // Subsequent poll with unchanged target sizes must not spam
        let d3 = tracker.evaluate(&sizes, &["M".to_string(), "L".to_string()]);
        assert!(!d3.trigger_target_red_alert);
    }

    #[test]
    fn latency_estimator_widens_spacing_on_spike_and_recovers_smoothly() {
        let mut est = LatencyEstimator::new();
        for _ in 0..8 {
            est.record_success(220);
        }
        assert_eq!(est.congestion_factor(), 1.0);
        assert!(est.srtt_ms().unwrap() < 260);

        let after_spike = est.record_success(2600);
        assert!(after_spike > 1.15);

        let mut cur = after_spike;
        for _ in 0..25 {
            cur = est.record_success(210);
        }
        assert!(cur <= 1.02);
    }

    #[test]
    fn adaptive_scheduler_prioritizes_hot_items_without_starving_cold_items() {
        let mut sched = AdaptiveScheduler::new();
        let t0 = Instant::now();
        let hot = ItemScheduleInput {
            id: "hot".to_string(),
            pinned: true,
            is_active_view: true,
            has_target_coming_or_back_soon: true,
            has_any_low_stock: true,
            all_targets_in_stock: false,
        };
        let cold = ItemScheduleInput {
            id: "cold".to_string(),
            pinned: false,
            is_active_view: false,
            has_target_coming_or_back_soon: false,
            has_any_low_stock: false,
            all_targets_in_stock: true,
        };
        let items = [cold.clone(), hot.clone()];

        // Initial unchecked order picks active/pinned hot item first
        assert_eq!(sched.select_next(&items, t0), SchedulerDecision::RunNow("hot".to_string()));
        sched.record_checked("hot", t0, true);
        // Unchecked cold item still runs before re-checking hot
        assert_eq!(sched.select_next(&items, t0 + Duration::from_secs(15)), SchedulerDecision::RunNow("cold".to_string()));
        sched.record_checked("cold", t0 + Duration::from_secs(15), false);

        // Simulate 12 cycles -> hot gets more polls, but cold is never starved
        let mut hot_runs = 0usize;
        let mut cold_runs = 0usize;
        let mut now = t0 + Duration::from_secs(30);
        for _ in 0..12 {
            if let SchedulerDecision::RunNow(id) = sched.select_next(&items, now) {
                if id == "hot" {
                    hot_runs += 1;
                    sched.record_checked("hot", now, false);
                } else {
                    cold_runs += 1;
                    sched.record_checked("cold", now, false);
                }
            }
            now += Duration::from_secs(20);
        }
        assert!(hot_runs > cold_runs);
        assert!(cold_runs >= 3);
    }

    #[test]
    fn not_found_cooldown_isolates_dead_item_and_scales_geometrically() {
        let mut sched = AdaptiveScheduler::new();
        let t0 = Instant::now();
        assert_eq!(sched.record_not_found("dead", t0), 300);
        assert_eq!(sched.record_not_found("dead", t0), 600);
        assert_eq!(sched.record_not_found("dead", t0), 1200);
        assert_eq!(sched.record_not_found("dead", t0), 2400);
        assert_eq!(sched.record_not_found("dead", t0), 3600);

        let dead = ItemScheduleInput {
            id: "dead".to_string(),
            pinned: true,
            is_active_view: true,
            has_target_coming_or_back_soon: false,
            has_any_low_stock: false,
            all_targets_in_stock: false,
        };
        let live = ItemScheduleInput {
            id: "live".to_string(),
            pinned: false,
            is_active_view: false,
            has_target_coming_or_back_soon: false,
            has_any_low_stock: false,
            all_targets_in_stock: false,
        };
        assert_eq!(
            sched.select_next(&[dead.clone(), live], t0 + Duration::from_secs(10)),
            SchedulerDecision::RunNow("live".to_string())
        );
        assert!(matches!(
            sched.select_next(&[dead.clone()], t0 + Duration::from_secs(10)),
            SchedulerDecision::WaitUntil(_)
        ));
        sched.clear_cooldown("dead");
        assert_eq!(
            sched.select_next(&[dead], t0 + Duration::from_secs(10)),
            SchedulerDecision::RunNow("dead".to_string())
        );
    }
}
