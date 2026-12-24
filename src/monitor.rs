use crate::zara::SizeInfo;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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

/// Computes the next polling delay with human-like random jitter (±20%)
/// and exponential backoff when Zara rate-limits or errors occur.
pub fn compute_next_delay_secs(base_interval_secs: u64, consecutive_errors: u32) -> u64 {
    let clamped_base = base_interval_secs.clamp(25, 600);
    let mut rng = rand::thread_rng();

    if consecutive_errors == 0 {
        let jitter_span = ((clamped_base as f64) * 0.20).round() as i64;
        let offset = rng.gen_range(-jitter_span..=jitter_span);
        let result = (clamped_base as i64 + offset).max(24) as u64;
        return result;
    }

    // Exponential backoff: 120s -> 240s -> 480s -> 900s (capped), plus small positive jitter
    let shift = (consecutive_errors - 1).min(4);
    let backoff_base = (120u64.saturating_mul(1u64 << shift)).min(MAX_BACKOFF_SECS);
    let extra_jitter = rng.gen_range(0..=25);
    (backoff_base + extra_jitter).min(MAX_BACKOFF_SECS)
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
}
