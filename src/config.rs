use crate::monitor::{ALLOWED_INTERVALS, RECOMMENDED_INTERVAL_SECS};
use crate::zara::detect_inditex_brand;
use chrono::{Local, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_TARGET_SIZES: &[&str] = &["M"];
pub const MAX_PRICE_HISTORY_LEN: usize = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PricePoint {
    pub timestamp_epoch: u64,
    pub price_minor: u64,
    pub formatted: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchedItem {
    pub id: String,
    pub url: String,
    pub brand: String,
    pub label: String,
    pub custom_name: String,
    pub group_tag: String,
    pub pinned: bool,
    pub added_at_epoch: u64,
    pub color_hint: String,
    pub target_sizes: Vec<String>,
    pub paused: bool,
    pub purchased: bool,
    pub snoozed_until_epoch: Option<u64>,
    pub last_price_minor: Option<u64>,
    pub price_history: Vec<PricePoint>,
}

impl Default for WatchedItem {
    fn default() -> Self {
        Self {
            id: "item-1".to_string(),
            url: String::new(),
            brand: "Zara".to_string(),
            label: String::new(),
            custom_name: String::new(),
            group_tag: String::new(),
            pinned: false,
            added_at_epoch: 0,
            color_hint: String::new(),
            target_sizes: DEFAULT_TARGET_SIZES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            paused: false,
            purchased: false,
            snoozed_until_epoch: None,
            last_price_minor: None,
            price_history: Vec::new(),
        }
    }
}

impl WatchedItem {
    pub fn new(id: String, url: String, target_sizes: Vec<String>) -> Self {
        let brand = detect_inditex_brand(&url).unwrap_or("Zara").to_string();
        let added_at_epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            id,
            url: url.trim().to_string(),
            brand,
            added_at_epoch,
            target_sizes: normalize_target_sizes(&target_sizes),
            ..Self::default()
        }
    }

    pub fn is_snoozed(&self, now_epoch: u64) -> bool {
        self.snoozed_until_epoch
            .map(|until| until > now_epoch)
            .unwrap_or(false)
    }

    fn trim_price_history(&mut self) {
        let excess = self.price_history.len().saturating_sub(MAX_PRICE_HISTORY_LEN);
        if excess > 0 {
            self.price_history.drain(..excess);
        }
    }

    pub fn record_price(&mut self, price_minor: u64, formatted: String, now_epoch: u64) -> Option<u64> {
        if price_minor == 0 {
            return None;
        }
        let dropped_from = self
            .last_price_minor
            .filter(|&prev| prev > 0 && price_minor < prev);
        let should_push = self
            .price_history
            .last()
            .map(|last| last.price_minor != price_minor)
            .unwrap_or(true);
        if should_push {
            self.price_history.push(PricePoint {
                timestamp_epoch: now_epoch,
                price_minor,
                formatted,
            });
            self.trim_price_history();
        }
        self.last_price_minor = Some(price_minor);
        dropped_from
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Legacy single-product URL (migrated automatically into `watchlist`).
    pub product_url: String,
    pub target_sizes: Vec<String>,
    pub watchlist: Vec<WatchedItem>,
    pub active_item_id: Option<String>,
    pub language: String,
    pub theme: String,
    pub cutout_mode: String,
    pub watchlist_sort: String,
    pub onboarding_completed: bool,
    pub base_interval_secs: u64,
    pub sound_muted: bool,
    pub clipboard_watcher: bool,
    pub dnd_enabled: bool,
    pub dnd_start: String,
    pub dnd_end: String,
    pub launch_on_startup: bool,
    pub prevent_sleep: bool,
    pub auto_open_on_target: bool,
    pub auto_pause_on_target: bool,
    pub notify_price_drop: bool,
    pub start_minimized: bool,
    pub check_updates: bool,
    pub continuous_alarm: bool,
    pub notify_other_sizes: bool,
    pub fullscreen_red_alert: bool,
    pub store_location: String,
    pub store_radius_km: u32,
    pub ntfy_topic: String,
    pub webhook_url: String,
    pub github_repo: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            product_url: String::new(),
            target_sizes: DEFAULT_TARGET_SIZES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            watchlist: Vec::new(),
            active_item_id: None,
            language: detect_system_language().to_string(),
            theme: "plum".to_string(),
            cutout_mode: "strong".to_string(),
            watchlist_sort: "added_desc".to_string(),
            onboarding_completed: false,
            base_interval_secs: RECOMMENDED_INTERVAL_SECS,
            sound_muted: false,
            clipboard_watcher: true,
            dnd_enabled: false,
            dnd_start: "01:00".to_string(),
            dnd_end: "08:00".to_string(),
            launch_on_startup: false,
            prevent_sleep: true,
            auto_open_on_target: false,
            auto_pause_on_target: false,
            notify_price_drop: true,
            start_minimized: false,
            check_updates: true,
            continuous_alarm: true,
            notify_other_sizes: true,
            fullscreen_red_alert: true,
            store_location: String::new(),
            store_radius_km: 25,
            ntfy_topic: String::new(),
            webhook_url: String::new(),
            github_repo: String::new(),
        }
    }
}

/// Detects preferred UI language from the OS locale.
/// Returns `"tr"` when the user's system language is Turkish, otherwise `"en"`.
pub fn detect_system_language() -> &'static str {
    #[cfg(windows)]
    {
        let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        let primary = lang_id & 0x03FF;
        if primary == 0x1F {
            return "tr";
        }
        return "en";
    }

    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(var) {
                let lower = val.to_ascii_lowercase();
                if lower.starts_with("tr") {
                    return "tr";
                }
            }
        }
        "en"
    }
}

pub fn normalize_language(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tr" | "tr-tr" | "turkish" => "tr".to_string(),
        "en" | "en-us" | "en-gb" | "english" => "en".to_string(),
        _ => detect_system_language().to_string(),
    }
}

pub fn normalize_theme(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "obsidian" => "obsidian".to_string(),
        "porcelain" => "porcelain".to_string(),
        _ => "plum".to_string(),
    }
}

pub fn normalize_target_sizes(raw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let normalized = item.trim().to_ascii_uppercase();
        if normalized.is_empty() || normalized.len() > 24 {
            continue;
        }
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    out
}

pub fn normalize_watchlist_sort(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "added_asc" => "added_asc".to_string(),
        "price_asc" => "price_asc".to_string(),
        "price_desc" => "price_desc".to_string(),
        "stock" => "stock".to_string(),
        _ => "added_desc".to_string(),
    }
}

pub fn sanitize_short_text(raw: &str, max_chars: usize) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn parse_hhmm_minutes(raw: &str) -> Option<u32> {
    let mut parts = raw.trim().split(':');
    let h: u32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

pub fn normalize_hhmm(raw: &str, fallback: &str) -> String {
    if let Some(total) = parse_hhmm_minutes(raw) {
        return format!("{:02}:{:02}", total / 60, total % 60);
    }
    fallback.to_string()
}

pub fn is_dnd_active_at(enabled: bool, start: &str, end: &str, hour: u32, minute: u32) -> bool {
    if !enabled {
        return false;
    }
    let (Some(start_min), Some(end_min)) = (parse_hhmm_minutes(start), parse_hhmm_minutes(end))
    else {
        return false;
    };
    if start_min == end_min {
        return false;
    }
    let now_min = hour.min(23) * 60 + minute.min(59);
    if start_min < end_min {
        now_min >= start_min && now_min < end_min
    } else {
        now_min >= start_min || now_min < end_min
    }
}

/// Only Zara's `?ajax=true` product JSON is implemented and verified.
/// Other Inditex brands use a different API, so their links are rejected for now.
pub fn is_valid_zara_url(raw: &str) -> bool {
    detect_inditex_brand(raw) == Some("Zara")
}

pub fn app_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("zara-stock-checker"))
}

pub fn config_path() -> Option<PathBuf> {
    app_data_dir().map(|dir| dir.join("config.json"))
}

impl AppConfig {
    pub fn normalize(&mut self) {
        self.product_url = self.product_url.trim().to_string();
        if !self.product_url.is_empty() && !is_valid_zara_url(&self.product_url) {
            self.product_url.clear();
        }

        self.target_sizes = normalize_target_sizes(&self.target_sizes);
        self.language = normalize_language(&self.language);
        self.theme = normalize_theme(&self.theme);
        self.cutout_mode = match self.cutout_mode.trim().to_ascii_lowercase().as_str() {
            "original" => "original".to_string(),
            "balanced" => "balanced".to_string(),
            _ => "strong".to_string(),
        };
        self.watchlist_sort = normalize_watchlist_sort(&self.watchlist_sort);
        self.dnd_start = normalize_hhmm(&self.dnd_start, "01:00");
        self.dnd_end = normalize_hhmm(&self.dnd_end, "08:00");
        self.store_location = sanitize_short_text(&self.store_location, 64);
        self.store_radius_km = self.store_radius_km.clamp(5, 100);

        // Migrate legacy single-product config into watchlist
        if self.watchlist.is_empty() && is_valid_zara_url(&self.product_url) {
            let item = WatchedItem::new(
                "item-1".to_string(),
                self.product_url.clone(),
                self.target_sizes.clone(),
            );
            self.active_item_id = Some(item.id.clone());
            self.watchlist.push(item);
        }

        // Validate and clean watchlist entries
        let mut seen_ids = HashSet::with_capacity(self.watchlist.len());
        let mut next_id = 1usize;
        self.watchlist.retain_mut(|item| {
            let Some(brand @ "Zara") = detect_inditex_brand(&item.url) else {
                return false;
            };
            if item.url.len() != item.url.trim().len() {
                item.url = item.url.trim().to_owned();
            }
            if item.id.trim().is_empty() || !seen_ids.insert(item.id.clone()) {
                // Earlier candidates stay occupied throughout this pass.
                loop {
                    let candidate = format!("item-{next_id}");
                    next_id += 1;
                    if seen_ids.insert(candidate.clone()) {
                        item.id = candidate;
                        break;
                    }
                }
            }
            brand.clone_into(&mut item.brand);
            item.custom_name = sanitize_short_text(&item.custom_name, 80);
            item.group_tag = sanitize_short_text(&item.group_tag, 24);
            item.target_sizes = normalize_target_sizes(&item.target_sizes);
            item.trim_price_history();
            true
        });

        if let Some(ref active) = self.active_item_id {
            if !seen_ids.contains(active) {
                self.active_item_id = self.watchlist.first().map(|w| w.id.clone());
            }
        } else {
            self.active_item_id = self.watchlist.first().map(|w| w.id.clone());
        }

        // Keep legacy mirror synced for quick access
        if let Some((url, sizes)) = self
            .active_item()
            .map(|a| (a.url.clone(), a.target_sizes.clone()))
        {
            self.product_url = url;
            self.target_sizes = sizes;
        }

        if !ALLOWED_INTERVALS.contains(&self.base_interval_secs) {
            self.base_interval_secs = RECOMMENDED_INTERVAL_SECS;
        }

        self.ntfy_topic = self.ntfy_topic.trim().to_string();
        self.webhook_url = self.webhook_url.trim().to_string();
        self.github_repo = self.github_repo.trim().to_string();
    }

    pub fn is_dnd_active_now(&self) -> bool {
        let now = Local::now();
        is_dnd_active_at(
            self.dnd_enabled,
            &self.dnd_start,
            &self.dnd_end,
            now.hour(),
            now.minute(),
        )
    }

    pub fn next_unique_item_id(&self) -> String {
        let mut n = self.watchlist.len() + 1;
        loop {
            let candidate = format!("item-{n}");
            if !self.watchlist.iter().any(|w| w.id == candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    pub fn active_item(&self) -> Option<&WatchedItem> {
        let id = self.active_item_id.as_deref()?;
        self.watchlist.iter().find(|w| w.id == id)
    }

    pub fn active_item_mut(&mut self) -> Option<&mut WatchedItem> {
        let id = self.active_item_id.clone()?;
        self.watchlist.iter_mut().find(|w| w.id == id)
    }

    pub fn load() -> Self {
        match config_path() {
            Some(path) => Self::load_from(&path),
            None => Self::default(),
        }
    }

    fn backup_path(path: &Path) -> PathBuf {
        path.with_extension("json.bak")
    }

    pub fn load_from(path: &Path) -> Self {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                cfg.normalize();
                return cfg;
            }
        }
        let bak = Self::backup_path(path);
        if let Ok(raw_bak) = fs::read_to_string(&bak) {
            if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw_bak) {
                cfg.normalize();
                let _ = cfg.save_to(path);
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.clone().save_owned()
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.clone().save_owned_to(path)
    }

    pub fn save_owned(self) -> Result<(), String> {
        let path = config_path().ok_or("LOCALAPPDATA directory not found")?;
        self.save_owned_to(&path)
    }

    fn save_owned_to(mut self, path: &Path) -> Result<(), String> {
        self.normalize();

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config directory: {e}"))?;
        }

        let json = serde_json::to_string_pretty(&self)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;

        if path.exists() {
            let bak = Self::backup_path(path);
            let _ = fs::copy(path, &bak);
        }

        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json).map_err(|e| format!("Failed to write temp config: {e}"))?;

        if fs::rename(&tmp_path, path).is_err() {
            let _ = fs::remove_file(path);
            fs::rename(&tmp_path, path).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                format!("Failed to save config file: {e}")
            })?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn repairs_ids_in_order_and_keeps_latest_prices() {
        let mut cfg = AppConfig::default();
        for id in ["item-3", "", "item-3", "item-2", " ", "custom"] {
            cfg.watchlist.push(WatchedItem {
                id: id.into(),
                url: "  https://www.zara.com/test.html  ".into(),
                ..Default::default()
            });
        }
        cfg.active_item_id = Some("item-2".into());
        cfg.watchlist[0].price_history = (0..40)
            .map(|i| PricePoint { timestamp_epoch: i, price_minor: i, formatted: i.to_string() })
            .collect();
        cfg.normalize();
        let ids: Vec<_> = cfg.watchlist.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["item-3", "item-1", "item-2", "item-4", "item-5", "custom"]);
        assert_eq!(cfg.active_item_id.as_deref(), Some("item-2"));
        let history = &cfg.watchlist[0].price_history;
        assert_eq!(history.len(), MAX_PRICE_HISTORY_LEN);
        assert_eq!(history[0].price_minor, 10);
        assert_eq!(history.last().unwrap().price_minor, 39);
        let normalized = cfg.clone();
        cfg.normalize();
        assert_eq!(cfg, normalized);
    }

    fn unique_temp_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("zara-checker-config-test-{label}-{nanos}"))
            .join("config.json")
    }

    #[test]
    fn defaults_start_clean_for_first_launch() {
        let cfg = AppConfig::default();
        assert!(cfg.product_url.is_empty());
        assert!(cfg.watchlist.is_empty());
        assert_eq!(cfg.target_sizes, vec!["M".to_string()]);
        assert!(!cfg.onboarding_completed);
        assert!(cfg.language == "tr" || cfg.language == "en");
        assert!(cfg.notify_price_drop);
        assert!(!cfg.start_minimized);
        assert!(cfg.check_updates);
    }

    #[test]
    fn migrates_legacy_single_product_url_into_watchlist() {
        let mut cfg = AppConfig {
            product_url: "https://www.zara.com/tr/tr/test-p123.html".to_string(),
            target_sizes: vec!["s".to_string(), "M".to_string()],
            ..AppConfig::default()
        };
        cfg.normalize();
        assert_eq!(cfg.watchlist.len(), 1);
        assert_eq!(cfg.watchlist[0].brand, "Zara");
        assert_eq!(
            cfg.watchlist[0].target_sizes,
            vec!["S".to_string(), "M".to_string()]
        );
        assert_eq!(cfg.active_item_id.as_deref(), Some("item-1"));
    }

    #[test]
    fn price_drop_detection_ignores_zero_and_records_real_drops() {
        let mut item = WatchedItem::new(
            "item-1".to_string(),
            "https://www.zara.com/tr/tr/test.html".to_string(),
            vec!["M".to_string()],
        );
        assert_eq!(item.record_price(0, "—".to_string(), 1), None);
        assert_eq!(item.record_price(200000, "2.000,00 TL".to_string(), 10), None);
        assert_eq!(
            item.record_price(200000, "2.000,00 TL".to_string(), 20),
            None
        );
        assert_eq!(item.price_history.len(), 1);
        assert_eq!(
            item.record_price(149900, "1.499,00 TL".to_string(), 30),
            Some(200000)
        );
        assert_eq!(item.price_history.len(), 2);
    }

    #[test]
    fn validates_inditex_https_urls() {
        assert!(is_valid_zara_url("https://www.zara.com/tr/tr/a.html"));
        assert!(!is_valid_zara_url("https://www.bershka.com/tr/a.html"));
        assert!(!is_valid_zara_url("https://www.pullandbear.com/tr/a.html"));
        assert!(!is_valid_zara_url("http://www.zara.com/tr/tr/a.html"));
        assert!(!is_valid_zara_url("https://evil.zara.com.example/tr"));
        assert!(!is_valid_zara_url(""));
    }

    #[test]
    fn saves_atomically_and_reloads_round_trip() {
        let path = unique_temp_path("roundtrip");
        let item = WatchedItem::new(
            "item-1".to_string(),
            "https://www.zara.com/tr/tr/sample-jacket-p01234567.html?v1=999".to_string(),
            vec!["S".to_string(), "M".to_string()],
        );
        let cfg = AppConfig {
            watchlist: vec![item],
            active_item_id: Some("item-1".to_string()),
            language: "en".to_string(),
            onboarding_completed: true,
            base_interval_secs: 60,
            sound_muted: true,
            prevent_sleep: false,
            auto_open_on_target: true,
            auto_pause_on_target: true,
            ntfy_topic: "example-topic".to_string(),
            ..AppConfig::default()
        };

        cfg.save_to(&path).expect("save should succeed");
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.watchlist.len(), 1);
        assert_eq!(loaded.language, "en");
        assert_eq!(loaded.base_interval_secs, 60);

        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn cleared_watchlist_with_empty_legacy_url_stays_empty_after_reload() {
        let path = unique_temp_path("empty-reload");
        let cfg = AppConfig {
            product_url: String::new(),
            watchlist: Vec::new(),
            onboarding_completed: true,
            ..AppConfig::default()
        };
        cfg.save_to(&path).expect("save should succeed");
        let loaded = AppConfig::load_from(&path);
        assert!(loaded.watchlist.is_empty());
        assert!(loaded.product_url.is_empty());
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn normalize_resolves_duplicate_ids_without_collision() {
        let mut item1 = WatchedItem::new(
            "item-2".to_string(),
            "https://www.zara.com/tr/tr/a-p1.html".to_string(),
            vec!["M".to_string()],
        );
        let item2 = WatchedItem::new(
            "item-2".to_string(),
            "https://www.zara.com/tr/tr/b-p2.html".to_string(),
            vec!["M".to_string()],
        );
        item1.id = "item-2".to_string();
        let mut cfg = AppConfig {
            watchlist: vec![item1, item2],
            ..AppConfig::default()
        };
        cfg.normalize();
        assert_eq!(cfg.watchlist.len(), 2);
        assert_ne!(cfg.watchlist[0].id, cfg.watchlist[1].id);
        assert_eq!(cfg.next_unique_item_id(), "item-3");
    }

    #[test]
    fn recovers_watchlist_and_settings_from_backup_when_primary_is_corrupted() {
        let path = unique_temp_path("backup-recover");
        let item = WatchedItem::new(
            "item-1".to_string(),
            "https://www.zara.com/tr/tr/sample-p01234567.html?v1=999".to_string(),
            vec!["M".to_string()],
        );
        let cfg = AppConfig {
            watchlist: vec![item],
            active_item_id: Some("item-1".to_string()),
            theme: "obsidian".to_string(),
            cutout_mode: "balanced".to_string(),
            onboarding_completed: true,
            ..AppConfig::default()
        };
        cfg.save_to(&path).expect("first save");
        cfg.save_to(&path).expect("second save creates backup");

        // Corrupt primary config file
        fs::write(&path, "{broken json").expect("corrupt write");
        let loaded = AppConfig::load_from(&path);
        assert_eq!(loaded.watchlist.len(), 1);
        assert_eq!(loaded.theme, "obsidian");
        assert_eq!(loaded.cutout_mode, "balanced");

        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn dnd_schedule_handles_same_day_and_overnight_windows() {
        assert!(!is_dnd_active_at(false, "01:00", "08:00", 3, 0));
        assert!(is_dnd_active_at(true, "01:00", "08:00", 1, 0));
        assert!(is_dnd_active_at(true, "01:00", "08:00", 7, 59));
        assert!(!is_dnd_active_at(true, "01:00", "08:00", 8, 0));
        assert!(!is_dnd_active_at(true, "01:00", "08:00", 0, 59));
        assert!(is_dnd_active_at(true, "23:30", "07:30", 23, 45));
        assert!(is_dnd_active_at(true, "23:30", "07:30", 2, 15));
        assert!(!is_dnd_active_at(true, "23:30", "07:30", 7, 30));
        assert!(!is_dnd_active_at(true, "23:30", "07:30", 23, 29));
        assert!(!is_dnd_active_at(true, "08:00", "08:00", 8, 0));
    }

    #[test]
    fn normalizes_sort_hhmm_and_item_metadata() {
        assert_eq!(normalize_watchlist_sort("price_asc"), "price_asc");
        assert_eq!(normalize_watchlist_sort("invalid"), "added_desc");
        assert_eq!(normalize_hhmm("9:5", "01:00"), "09:05");
        assert_eq!(normalize_hhmm("25:99", "01:00"), "01:00");
        assert_eq!(sanitize_short_text("  Kışlık\nCeket  ", 80), "KışlıkCeket");
    }
}

#[cfg(test)]
#[test]
#[ignore = "manual timing of synthetic watchlists"]
fn benchmark_normalize_watchlist() {
    use std::time::Instant;
    for (len, duplicate) in [(100, false), (2000, false), (500, true)] {
        let mut cfg = AppConfig::default();
        cfg.watchlist = (1..=len)
            .map(|i| WatchedItem {
                id: if duplicate { String::new() } else { format!("item-{i}") },
                url: format!("https://www.zara.com/test-{i}.html"),
                ..Default::default()
            })
            .collect();
        let mut samples = Vec::new();
        for _ in 0..5 {
            let mut copy = cfg.clone();
            let start = Instant::now();
            copy.normalize();
            samples.push(start.elapsed());
            assert_eq!(copy.watchlist.len(), len);
            for (i, item) in copy.watchlist.iter().enumerate() {
                assert_eq!(item.id, format!("item-{}", i + 1));
            }
        }
        samples.sort();
        println!("items={len} missing_ids={duplicate} median={:?}", samples[2]);
    }
}
