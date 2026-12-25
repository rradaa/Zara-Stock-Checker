$ErrorActionPreference = 'Stop'

function Replace-Once {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Old,
        [Parameter(Mandatory)][string]$New
    )
    $full = (Resolve-Path $Path).Path
    $raw = [System.IO.File]::ReadAllText($full, [System.Text.Encoding]::UTF8)
    $nl = if ($raw.Contains("`r`n")) { "`r`n" } else { "`n" }
    $normRaw = $raw.Replace("`r`n", "`n")
    $normOld = $Old.Replace("`r`n", "`n")
    $normNew = $New.Replace("`r`n", "`n")
    $idx = $normRaw.IndexOf($normOld, [System.StringComparison]::Ordinal)
    if ($idx -lt 0) {
        $preview = $normOld.Substring(0, [Math]::Min(100, $normOld.Length))
        throw "Replace-Once: hedef blok bulunamadi -> $Path`nOnizleme: $preview"
    }
    $second = $normRaw.IndexOf($normOld, $idx + $normOld.Length, [System.StringComparison]::Ordinal)
    if ($second -ge 0) {
        throw "Replace-Once: hedef blok birden fazla kez bulundu -> $Path"
    }
    $updated = $normRaw.Substring(0, $idx) + $normNew + $normRaw.Substring($idx + $normOld.Length)
    if ($nl -eq "`r`n") { $updated = $updated.Replace("`n", "`r`n") }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($full, $updated, $utf8NoBom)
    Write-Host "OK: $Path" -ForegroundColor Green
}

# 1. Cargo.toml
Replace-Once -Path "Cargo.toml" -Old @'
version = "1.0.4"
'@ -New @'
version = "1.0.5"
'@

Replace-Once -Path "Cargo.toml" -Old @'
    "Win32_System_Power",
    "Win32_System_Threading",
'@ -New @'
    "Win32_System_Power",
    "Win32_System_Registry",
    "Win32_System_Threading",
'@

# 2. src/power.rs
Replace-Once -Path "src/power.rs" -Old @'
#[cfg(windows)]
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
};

/// Prevents or re-enables Windows system sleep for the calling thread.
///
/// Must always be called from the main `tao` event-loop thread so execution
/// state remains tied to the application's UI lifetime and resets cleanly on exit.
pub fn apply_sleep_prevention(prevent_sleep: bool) {
    #[cfg(windows)]
    unsafe {
        let flags = if prevent_sleep {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        let _ = SetThreadExecutionState(flags);
    }

    #[cfg(not(windows))]
    {
        let _ = prevent_sleep;
    }
}
'@ -New @'
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
#[cfg(windows)]
use windows_sys::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
};
#[cfg(windows)]
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

#[cfg(windows)]
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const STARTUP_VALUE_NAME: &str = "ZaraStockChecker";

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Prevents or re-enables Windows system sleep for the calling thread.
///
/// Must always be called from the main `tao` event-loop thread so execution
/// state remains tied to the application's UI lifetime and resets cleanly on exit.
pub fn apply_sleep_prevention(prevent_sleep: bool) {
    #[cfg(windows)]
    unsafe {
        let flags = if prevent_sleep {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        let _ = SetThreadExecutionState(flags);
    }

    #[cfg(not(windows))]
    {
        let _ = prevent_sleep;
    }
}

/// Checks whether the current user's Windows Run registry entry exists for this app.
pub fn is_launch_on_startup_enabled() -> bool {
    #[cfg(windows)]
    unsafe {
        let subkey = to_wide_null(RUN_SUBKEY);
        let value_name = to_wide_null(STARTUP_VALUE_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let res = RegQueryValueExW(
            hkey,
            value_name.as_ptr(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let _ = RegCloseKey(hkey);
        res == ERROR_SUCCESS
    }

    #[cfg(not(windows))]
    {
        false
    }
}

/// Adds or removes the app executable from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    unsafe {
        let subkey = to_wide_null(RUN_SUBKEY);
        let value_name = to_wide_null(STARTUP_VALUE_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        let open_rc = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if open_rc != ERROR_SUCCESS {
            return Err(format!("Windows Registry open failed (code {open_rc})"));
        }

        let result = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("Executable path unavailable: {e}"))?;
            let command = format!("\"{}\"", exe.display());
            let wide_cmd = to_wide_null(&command);
            let byte_len = (wide_cmd.len() * std::mem::size_of::<u16>()) as u32;
            let set_rc = RegSetValueExW(
                hkey,
                value_name.as_ptr(),
                0,
                REG_SZ,
                wide_cmd.as_ptr() as *const u8,
                byte_len,
            );
            if set_rc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("Windows Registry write failed (code {set_rc})"))
            }
        } else {
            let del_rc = RegDeleteValueW(hkey, value_name.as_ptr());
            if del_rc == ERROR_SUCCESS || del_rc == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("Windows Registry delete failed (code {del_rc})"))
            }
        };

        let _ = RegCloseKey(hkey);
        result
    }

    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Launch on startup is only supported on Windows".to_string())
    }
}
'@

# 3. src/config.rs
Replace-Once -Path "src/config.rs" -Old @'
use crate::monitor::{ALLOWED_INTERVALS, RECOMMENDED_INTERVAL_SECS};
use crate::zara::detect_inditex_brand;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
'@ -New @'
use crate::monitor::{ALLOWED_INTERVALS, RECOMMENDED_INTERVAL_SECS};
use crate::zara::detect_inditex_brand;
use chrono::{Local, Timelike};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
'@

Replace-Once -Path "src/config.rs" -Old @'
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchedItem {
    pub id: String,
    pub url: String,
    pub brand: String,
    pub label: String,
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
        Self {
            id,
            url: url.trim().to_string(),
            brand,
            target_sizes: normalize_target_sizes(&target_sizes),
            ..Self::default()
        }
    }
'@ -New @'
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
'@

Replace-Once -Path "src/config.rs" -Old @'
    pub language: String,
    pub theme: String,
    pub cutout_mode: String,
    pub onboarding_completed: bool,
    pub base_interval_secs: u64,
    pub sound_muted: bool,
    pub prevent_sleep: bool,
    pub auto_open_on_target: bool,
    pub auto_pause_on_target: bool,
    pub notify_price_drop: bool,
    pub start_minimized: bool,
    pub check_updates: bool,
    pub continuous_alarm: bool,
    pub notify_other_sizes: bool,
    pub fullscreen_red_alert: bool,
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
            onboarding_completed: false,
            base_interval_secs: RECOMMENDED_INTERVAL_SECS,
            sound_muted: false,
            prevent_sleep: true,
            auto_open_on_target: false,
            auto_pause_on_target: false,
            notify_price_drop: true,
            start_minimized: false,
            check_updates: true,
            continuous_alarm: true,
            notify_other_sizes: true,
            fullscreen_red_alert: true,
            ntfy_topic: String::new(),
            webhook_url: String::new(),
            github_repo: String::new(),
        }
    }
}
'@ -New @'
    pub language: String,
    pub theme: String,
    pub cutout_mode: String,
    pub watchlist_sort: String,
    pub onboarding_completed: bool,
    pub base_interval_secs: u64,
    pub sound_muted: bool,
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
'@

Replace-Once -Path "src/config.rs" -Old @'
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
'@ -New @'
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
'@

Replace-Once -Path "src/config.rs" -Old @'
        self.cutout_mode = match self.cutout_mode.trim().to_ascii_lowercase().as_str() {
            "original" => "original".to_string(),
            "balanced" => "balanced".to_string(),
            _ => "strong".to_string(),
        };

        // Migrate legacy single-product config into watchlist
'@ -New @'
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
'@

Replace-Once -Path "src/config.rs" -Old @'
            item.brand = detect_inditex_brand(&item.url)
                .unwrap_or("Zara")
                .to_string();
            item.target_sizes = normalize_target_sizes(&item.target_sizes);
            while item.price_history.len() > MAX_PRICE_HISTORY_LEN {
'@ -New @'
            item.brand = detect_inditex_brand(&item.url)
                .unwrap_or("Zara")
                .to_string();
            item.custom_name = sanitize_short_text(&item.custom_name, 80);
            item.group_tag = sanitize_short_text(&item.group_tag, 24);
            item.target_sizes = normalize_target_sizes(&item.target_sizes);
            while item.price_history.len() > MAX_PRICE_HISTORY_LEN {
'@

Replace-Once -Path "src/config.rs" -Old @'
    pub fn next_unique_item_id(&self) -> String {
'@ -New @'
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
'@

Replace-Once -Path "src/config.rs" -Old @'
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
'@ -New @'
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
'@

# 4. src/zara.rs
Replace-Once -Path "src/zara.rs" -Old @'
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductSnapshot {
    pub product_url: String,
    pub product_id: Option<u64>,
    pub name: String,
    pub display_reference: String,
    pub color_name: String,
    pub color_variants: Vec<ColorVariant>,
    pub price_minor: Option<u64>,
    pub price_formatted: String,
    pub image_url: Option<String>,
    pub image_urls: Vec<String>,
    pub sizes: Vec<SizeInfo>,
    pub fetched_at: DateTime<Local>,
}
'@ -New @'
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductSnapshot {
    pub product_url: String,
    pub product_id: Option<u64>,
    pub store_id: Option<String>,
    pub name: String,
    pub display_reference: String,
    pub color_name: String,
    pub color_variants: Vec<ColorVariant>,
    pub price_minor: Option<u64>,
    pub price_formatted: String,
    pub image_url: Option<String>,
    pub image_urls: Vec<String>,
    pub sizes: Vec<SizeInfo>,
    pub fetched_at: DateTime<Local>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSizeStock {
    pub size_name: String,
    pub sku: Option<u64>,
    pub status_key: String,
    pub units: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhysicalStoreStock {
    pub store_id: String,
    pub name: String,
    pub address: String,
    pub city: String,
    pub distance_km: Option<f64>,
    pub lat: Option<f64>,
    pub lng: Option<f64>,
    pub size_stocks: Vec<StoreSizeStock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreStockResult {
    pub item_id: String,
    pub location_label: String,
    pub checked_at: String,
    pub stores: Vec<PhysicalStoreStock>,
    pub stock_verified: bool,
    pub notice: Option<String>,
}
'@

Replace-Once -Path "src/zara.rs" -Old @'
    Ok(ProductSnapshot {
        product_url: product_url.to_string(),
        product_id: selected_color.product_id.or(product.id),
        name: product
'@ -New @'
    Ok(ProductSnapshot {
        product_url: product_url.to_string(),
        product_id: selected_color.product_id.or(product.id),
        store_id: extract_store_id(json_str, product_url),
        name: product
'@

Replace-Once -Path "src/zara.rs" -Old @'
pub struct ZaraClient {
    client: Client,
}
'@ -New @'
pub fn extract_store_id(json_str: &str, product_url: &str) -> Option<String> {
    static STORE_ID_RE: OnceLock<Regex> = OnceLock::new();
    let re = STORE_ID_RE.get_or_init(|| {
        Regex::new(r#"["']?storeId["']?\s*[:=]\s*["']?(\d{4,10})["']?"#)
            .expect("valid storeId regex")
    });
    if let Some(caps) = re.captures(json_str) {
        if let Some(m) = caps.get(1) {
            return Some(m.as_str().to_string());
        }
    }
    let lower = product_url.to_ascii_lowercase();
    if lower.contains("zara.com/tr/") {
        Some("11766".to_string())
    } else if lower.contains("zara.com/es/") {
        Some("10701".to_string())
    } else if lower.contains("zara.com/uk/") || lower.contains("zara.com/gb/") {
        Some("10706".to_string())
    } else if lower.contains("zara.com/us/") {
        Some("11719".to_string())
    } else if lower.contains("zara.com/de/") {
        Some("10705".to_string())
    } else if lower.contains("zara.com/fr/") {
        Some("10702".to_string())
    } else if lower.contains("zara.com/it/") {
        Some("10704".to_string())
    } else if lower.contains("zara.com/nl/") {
        Some("10709".to_string())
    } else if lower.contains("zara.com/pt/") {
        Some("10703".to_string())
    } else {
        None
    }
}

pub fn extract_country_and_locale(product_url: &str) -> (String, String) {
    if let Ok(u) = Url::parse(product_url) {
        let segs: Vec<&str> = u.path().split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2 && segs[0].len() == 2 && segs[1].len() == 2 {
            let cc = segs[0].to_ascii_uppercase();
            let prefix = format!("/{}/{}", segs[0].to_ascii_lowercase(), segs[1].to_ascii_lowercase());
            return (cc, prefix);
        }
    }
    ("TR".to_string(), "/tr/tr".to_string())
}

pub fn haversine_km(lat1: f64, lng1: f64, lat2: f64, lng2: f64) -> f64 {
    let r = 6371.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlng = (lng2 - lng1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlng / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).sqrt());
    (r * c * 10.0).round() / 10.0
}

pub fn parse_coords_query(raw: &str) -> Option<(f64, f64)> {
    let cleaned = raw.trim().replace(';', ",");
    let parts: Vec<&str> = if cleaned.contains(',') {
        cleaned.split(',').map(str::trim).collect()
    } else {
        cleaned.split_whitespace().collect()
    };
    if parts.len() != 2 {
        return None;
    }
    let lat: f64 = parts[0].parse().ok()?;
    let lng: f64 = parts[1].parse().ok()?;
    if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lng) {
        Some((lat, lng))
    } else {
        None
    }
}

fn fold_location_key(raw: &str) -> String {
    raw.trim()
        .to_lowercase()
        .replace('İ', "i")
        .replace('ı', "i")
        .replace('ğ', "g")
        .replace('ü', "u")
        .replace('ş', "s")
        .replace('ö', "o")
        .replace('ç', "c")
        .replace('\u{0307}', "")
}

pub fn builtin_city_coords(raw: &str) -> Option<(f64, f64, &'static str)> {
    let key = fold_location_key(raw);
    match key.as_str() {
        "istanbul" => Some((41.0082, 28.9784, "İstanbul")),
        "kadikoy" => Some((40.9909, 29.0293, "Kadıköy, İstanbul")),
        "besiktas" => Some((41.0422, 29.0083, "Beşiktaş, İstanbul")),
        "sisli" | "nisantasi" => Some((41.0522, 28.9946, "Şişli, İstanbul")),
        "ankara" => Some((39.9334, 32.8597, "Ankara")),
        "izmir" => Some((38.4237, 27.1428, "İzmir")),
        "bursa" => Some((40.1885, 29.0610, "Bursa")),
        "antalya" => Some((36.8969, 30.7133, "Antalya")),
        "adana" => Some((37.0000, 35.3213, "Adana")),
        "eskisehir" => Some((39.7767, 30.5206, "Eskişehir")),
        "gaziantep" => Some((37.0662, 37.3833, "Gaziantep")),
        "konya" => Some((37.8746, 32.4932, "Konya")),
        "mersin" => Some((36.8121, 34.6415, "Mersin")),
        "kayseri" => Some((38.7312, 35.4787, "Kayseri")),
        "trabzon" => Some((41.0027, 39.7168, "Trabzon")),
        "samsun" => Some((41.2867, 36.3300, "Samsun")),
        "bodrum" => Some((37.0344, 27.4305, "Bodrum")),
        "london" | "londra" => Some((51.5074, -0.1278, "London")),
        "madrid" => Some((40.4168, -3.7038, "Madrid")),
        "barcelona" => Some((41.3874, 2.1686, "Barcelona")),
        "paris" => Some((48.8566, 2.3522, "Paris")),
        "berlin" => Some((52.5200, 13.4050, "Berlin")),
        "milan" | "milano" => Some((45.4642, 9.1900, "Milan")),
        "new york" => Some((40.7128, -74.0060, "New York")),
        _ => None,
    }
}

fn json_val_to_string(v: &serde_json::Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    } else if let Some(n) = v.as_u64() {
        return Some(n.to_string());
    } else if let Some(n) = v.as_i64() {
        return Some(n.to_string());
    }
    None
}

fn json_val_to_f64(v: &serde_json::Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

pub fn parse_physical_stores_json(
    raw: &str,
    origin_lat: f64,
    origin_lng: f64,
    radius_km: u32,
) -> Vec<PhysicalStoreStock> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let arr = val
        .as_array()
        .or_else(|| val.get("stores").and_then(|v| v.as_array()))
        .or_else(|| val.get("physicalStores").and_then(|v| v.as_array()))
        .or_else(|| val.get("data").and_then(|v| v.as_array()))
        .or_else(|| {
            val.get("storeLocator")
                .and_then(|v| v.get("stores"))
                .and_then(|v| v.as_array())
        });
    let Some(items) = arr else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let max_km = radius_km.clamp(5, 100) as f64;
    for entry in items {
        let id = entry
            .get("id")
            .or_else(|| entry.get("storeId"))
            .or_else(|| entry.get("physicalStoreId"))
            .and_then(json_val_to_string)
            .unwrap_or_default();
        let name = entry
            .get("name")
            .or_else(|| entry.get("commercialName"))
            .or_else(|| entry.get("shortName"))
            .and_then(json_val_to_string)
            .unwrap_or_default();
        if id.is_empty() && name.is_empty() {
            continue;
        }
        let lat = entry
            .get("latitude")
            .or_else(|| entry.get("lat"))
            .or_else(|| entry.get("coordinates").and_then(|c| c.get("lat").or_else(|| c.get("latitude"))))
            .or_else(|| entry.get("location").and_then(|c| c.get("latitude").or_else(|| c.get("lat"))))
            .and_then(json_val_to_f64);
        let lng = entry
            .get("longitude")
            .or_else(|| entry.get("lng").or_else(|| entry.get("lon")))
            .or_else(|| entry.get("coordinates").and_then(|c| c.get("lng").or_else(|| c.get("longitude"))))
            .or_else(|| entry.get("location").and_then(|c| c.get("longitude").or_else(|| c.get("lng"))))
            .and_then(json_val_to_f64);

        let distance_km = match (lat, lng) {
            (Some(la), Some(lo)) => Some(haversine_km(origin_lat, origin_lng, la, lo)),
            _ => entry.get("distance").and_then(json_val_to_f64).map(|d| {
                if d > 500.0 {
                    ((d / 1000.0) * 10.0).round() / 10.0
                } else {
                    (d * 10.0).round() / 10.0
                }
            }),
        };

        if let Some(dkm) = distance_km {
            if dkm > max_km {
                continue;
            }
        }

        let address = entry
            .get("addressLines")
            .and_then(|v| v.as_array())
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(|l| l.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .or_else(|| {
                entry
                    .get("address")
                    .and_then(|a| {
                        a.as_str().map(|s| s.trim().to_string()).or_else(|| {
                            a.get("addressLines")
                                .and_then(|v| v.as_array())
                                .map(|lines| {
                                    lines
                                        .iter()
                                        .filter_map(|l| l.as_str().map(str::trim))
                                        .filter(|s| !s.is_empty())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                })
                        })
                    })
            })
            .unwrap_or_default();

        let city = entry
            .get("city")
            .or_else(|| entry.get("municipality"))
            .or_else(|| entry.get("address").and_then(|a| a.get("city")))
            .and_then(json_val_to_string)
            .unwrap_or_default();

        out.push(PhysicalStoreStock {
            store_id: id,
            name: if name.is_empty() {
                "Zara".to_string()
            } else {
                name
            },
            address,
            city,
            distance_km,
            lat,
            lng,
            size_stocks: Vec::new(),
        });
    }

    out.sort_by(|a, b| {
        let da = a.distance_km.unwrap_or(9999.0);
        let db = b.distance_km.unwrap_or(9999.0);
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    });
    out.truncate(15);
    out
}

pub fn merge_store_availability_json(
    raw: &str,
    stores: &mut [PhysicalStoreStock],
    sizes: &[SizeInfo],
) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let arr = val
        .as_array()
        .or_else(|| val.get("stocks").and_then(|v| v.as_array()))
        .or_else(|| val.get("physicalStores").and_then(|v| v.as_array()))
        .or_else(|| val.get("availabilities").and_then(|v| v.as_array()))
        .or_else(|| val.get("stores").and_then(|v| v.as_array()));
    let Some(entries) = arr else {
        return false;
    };

    let mut matched_any = false;
    for entry in entries {
        let sid = entry
            .get("physicalStoreId")
            .or_else(|| entry.get("storeId"))
            .or_else(|| entry.get("id"))
            .and_then(json_val_to_string);
        let Some(store_id) = sid else {
            continue;
        };
        let Some(target_store) = stores.iter_mut().find(|s| s.store_id == store_id) else {
            continue;
        };
        let sku_list = entry
            .get("skus")
            .or_else(|| entry.get("sizes"))
            .or_else(|| entry.get("products"))
            .or_else(|| entry.get("stock"))
            .and_then(|v| v.as_array());
        let Some(items) = sku_list else {
            continue;
        };
        for item in items {
            let sku_num = item
                .get("sku")
                .or_else(|| item.get("id"))
                .or_else(|| item.get("sizeId"))
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
            let matched_size = sku_num.and_then(|sk| {
                sizes
                    .iter()
                    .find(|sz| sz.sku == Some(sk) || sz.id == Some(sk))
            });
            let size_name = matched_size
                .map(|sz| sz.name.clone())
                .or_else(|| item.get("name").and_then(json_val_to_string))
                .unwrap_or_default();
            if size_name.is_empty() {
                continue;
            }
            let units = item
                .get("units")
                .or_else(|| item.get("quantity"))
                .or_else(|| item.get("stock"))
                .and_then(|v| v.as_u64())
                .map(|u| u as u32);
            let raw_avail = item
                .get("availability")
                .or_else(|| item.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let status_key = if !raw_avail.is_empty() {
                SizeAvailability::from_raw(raw_avail).status_key().to_string()
            } else if let Some(u) = units {
                if u == 0 {
                    "out_of_stock".to_string()
                } else if u <= 2 {
                    "low_on_stock".to_string()
                } else {
                    "in_stock".to_string()
                }
            } else {
                "unknown".to_string()
            };
            target_store.size_stocks.push(StoreSizeStock {
                size_name,
                sku: sku_num,
                status_key,
                units,
            });
            matched_any = true;
        }
    }
    matched_any
}

pub struct ZaraClient {
    client: Client,
}
'@

Replace-Once -Path "src/zara.rs" -Old @'
        Err(FetchError::ChallengeFailed(
            "Doğrulama tamamlanamadı".to_string(),
        ))
    }
}
'@ -New @'
        Err(FetchError::ChallengeFailed(
            "Doğrulama tamamlanamadı".to_string(),
        ))
    }

    async fn get_json_with_akamai(&self, url: &Url, referer: &str) -> Result<String, FetchError> {
        let origin = format!(
            "{}://{}",
            url.scheme(),
            url.host_str().unwrap_or("www.zara.com")
        );
        for attempt in 0..=1 {
            let resp = self
                .client
                .get(url.clone())
                .header(header::ACCEPT, "application/json, text/plain, */*")
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::REFERER, referer)
                .header("Sec-Fetch-Dest", "empty")
                .header("Sec-Fetch-Mode", "cors")
                .header("Sec-Fetch-Site", "same-origin")
                .send()
                .await
                .map_err(|e| FetchError::Network(e.to_string()))?;

            let status = resp.status().as_u16();
            let body = resp
                .text()
                .await
                .map_err(|e| FetchError::Network(e.to_string()))?;

            if status == 401 || status == 403 || status == 429 || status == 503 {
                return Err(FetchError::RateLimitedOrBlocked {
                    status,
                    detail: "Erişim kısıtlandı".to_string(),
                });
            }
            if status >= 400 {
                return Err(FetchError::Network(format!("HTTP {status}")));
            }
            let trimmed = body.trim_start();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                return Ok(trimmed.to_string());
            }
            if let Some(challenge) = parse_akamai_interstitial(&body) {
                if attempt >= 1 {
                    return Err(FetchError::ChallengeFailed("Akamai challenge".to_string()));
                }
                let verify_url = format!("{origin}/_sec/verify?provider=interstitial");
                let payload = serde_json::json!({
                    "bm-verify": challenge.bm_verify,
                    "pow": challenge.pow,
                });
                let verify_resp = self
                    .client
                    .post(&verify_url)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ORIGIN, &origin)
                    .header(header::REFERER, url.as_str())
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| FetchError::ChallengeFailed(e.to_string()))?;
                if !verify_resp.status().is_success() {
                    return Err(FetchError::RateLimitedOrBlocked {
                        status: verify_resp.status().as_u16(),
                        detail: "Güvenlik doğrulaması reddedildi".to_string(),
                    });
                }
                let _ = verify_resp.bytes().await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                continue;
            }
            return Err(FetchError::ParseError("JSON dışı yanıt".to_string()));
        }
        Err(FetchError::ChallengeFailed("Doğrulama başarısız".to_string()))
    }

    pub async fn resolve_location(&self, query: &str) -> Result<(f64, f64, String), FetchError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(FetchError::InvalidUrl("Empty location".to_string()));
        }
        if let Some((lat, lng)) = parse_coords_query(trimmed) {
            return Ok((lat, lng, format!("{lat:.4}, {lng:.4}")));
        }
        if let Some((lat, lng, canonical)) = builtin_city_coords(trimmed) {
            return Ok((lat, lng, canonical.to_string()));
        }

        let mut geo_url = Url::parse("https://nominatim.openstreetmap.org/search")
            .map_err(|e| FetchError::Network(e.to_string()))?;
        geo_url
            .query_pairs_mut()
            .append_pair("format", "json")
            .append_pair("limit", "1")
            .append_pair("q", trimmed);

        let resp = self
            .client
            .get(geo_url)
            .header(header::USER_AGENT, "ZaraStockChecker/1.0.5 (desktop-app)")
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| FetchError::Network(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(FetchError::Network(format!("Geocoding HTTP {}", resp.status())));
        }
        let arr: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| FetchError::ParseError(e.to_string()))?;
        let first = arr
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| FetchError::ParseError("Location not found".to_string()))?;
        let lat = first
            .get("lat")
            .and_then(json_val_to_f64)
            .ok_or_else(|| FetchError::ParseError("Invalid latitude".to_string()))?;
        let lng = first
            .get("lon")
            .and_then(json_val_to_f64)
            .ok_or_else(|| FetchError::ParseError("Invalid longitude".to_string()))?;
        let label = first
            .get("display_name")
            .and_then(|v| v.as_str())
            .map(|s| s.split(',').take(2).collect::<Vec<_>>().join(","))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| trimmed.to_string());
        Ok((lat, lng, label))
    }

    pub async fn fetch_nearby_store_stock(
        &self,
        item_id: &str,
        snapshot: &ProductSnapshot,
        location_query: &str,
        radius_km: u32,
        lang: &str,
    ) -> Result<StoreStockResult, FetchError> {
        let (lat, lng, location_label) = self.resolve_location(location_query).await?;
        let (country_code, locale_prefix) = extract_country_and_locale(&snapshot.product_url);
        let origin = Url::parse(&snapshot.product_url)
            .ok()
            .map(|u| format!("{}://{}", u.scheme(), u.host_str().unwrap_or("www.zara.com")))
            .unwrap_or_else(|| "https://www.zara.com".to_string());

        let mut stores = Vec::new();

        if let Ok(mut loc_url) = Url::parse(&format!("{origin}{locale_prefix}/stores-locator/search"))
        {
            loc_url
                .query_pairs_mut()
                .append_pair("lat", &format!("{lat:.6}"))
                .append_pair("lng", &format!("{lng:.6}"))
                .append_pair("isDonationOnly", "false")
                .append_pair("ajax", "true");
            if let Ok(raw) = self.get_json_with_akamai(&loc_url, &snapshot.product_url).await {
                stores = parse_physical_stores_json(&raw, lat, lng, radius_km);
            }
        }

        if stores.is_empty() {
            if let Some(ref sid) = snapshot.store_id {
                if let Ok(mut bam_url) =
                    Url::parse(&format!("{origin}/itxrest/1/bam/store/{sid}/physical-store"))
                {
                    bam_url
                        .query_pairs_mut()
                        .append_pair("countryCode", &country_code)
                        .append_pair("latitude", &format!("{lat:.6}"))
                        .append_pair("longitude", &format!("{lng:.6}"))
                        .append_pair("min", "10000")
                        .append_pair("receiveEcommerce", "true");
                    if let Ok(raw) = self.get_json_with_akamai(&bam_url, &snapshot.product_url).await
                    {
                        stores = parse_physical_stores_json(&raw, lat, lng, radius_km);
                    }
                }
            }
        }

        let mut stock_verified = false;
        let skus: Vec<String> = snapshot
            .sizes
            .iter()
            .filter_map(|s| s.sku.or(s.id).map(|v| v.to_string()))
            .collect();
        if !stores.is_empty() && !skus.is_empty() {
            if let Some(ref sid) = snapshot.store_id {
                let store_ids: Vec<String> = stores
                    .iter()
                    .filter(|s| !s.store_id.is_empty())
                    .take(10)
                    .map(|s| s.store_id.clone())
                    .collect();
                if !store_ids.is_empty() {
                    if let Ok(mut avail_url) = Url::parse(&format!(
                        "{origin}/itxrest/1/bam/store/{sid}/physical-store/product/availability"
                    )) {
                        avail_url
                            .query_pairs_mut()
                            .append_pair("physicalStoreIds", &store_ids.join(","))
                            .append_pair("skus", &skus.join(","))
                            .append_pair("datatype", "json");
                        if let Ok(raw) =
                            self.get_json_with_akamai(&avail_url, &snapshot.product_url).await
                        {
                            stock_verified =
                                merge_store_availability_json(&raw, &mut stores, &snapshot.sizes);
                        }
                    }
                }
            }
        }

        let notice = if stores.is_empty() {
            Some(if lang == "tr" {
                "Seçilen konum ve yarıçapta mağaza verisi alınamadı (Zara bölge erişimi kısıtlı olabilir). Ürünü Zara'da açarak 'Mağazada Stok' menüsünü doğrudan kontrol edebilirsiniz.".to_string()
            } else {
                "No nearby store data could be retrieved for this area (Zara may require an interactive session). You can open the product on Zara to check In-Store Availability directly.".to_string()
            })
        } else if !stock_verified {
            Some(if lang == "tr" {
                "Yakındaki Zara mağazaları listelendi. Canlı raf stoğu Zara tarayıcı oturumu gerektirdiği için beden stoğunu 'Zara'da Aç' ile doğrudan görebilirsiniz.".to_string()
            } else {
                "Nearby Zara stores found. Live shelf stock requires a Zara browser session — click 'Open on Zara' to verify in-store sizes directly.".to_string()
            })
        } else {
            None
        };

        Ok(StoreStockResult {
            item_id: item_id.to_string(),
            location_label,
            checked_at: Local::now().format("%H:%M:%S").to_string(),
            stores,
            stock_verified,
            notice,
        })
    }
}
'@

Replace-Once -Path "src/zara.rs" -Old @'
        assert!(snap.sizes[0].is_available && snap.sizes[0].is_target_m);
    }
}
'@ -New @'
        assert!(snap.sizes[0].is_available && snap.sizes[0].is_target_m);
    }

    #[test]
    fn parses_location_coords_and_builtin_cities() {
        assert_eq!(parse_coords_query("41.0082, 28.9784"), Some((41.0082, 28.9784)));
        assert_eq!(parse_coords_query("99.0, 28.0"), None);
        assert_eq!(builtin_city_coords("İstanbul").map(|x| x.2), Some("İstanbul"));
        assert_eq!(builtin_city_coords("kadıköy").map(|x| x.2), Some("Kadıköy, İstanbul"));
        assert!(haversine_km(41.0082, 28.9784, 40.9909, 29.0293) < 6.0);
    }

    #[test]
    fn parses_physical_stores_and_merges_sku_stock() {
        let stores_json = r#"{
            "stores": [
                {
                    "id": 3925,
                    "name": "ZARA ISTANBUL CEVAHIR",
                    "city": "Istanbul",
                    "addressLines": ["Buyukdere Cad. No:22"],
                    "latitude": 41.0628,
                    "longitude": 28.9927
                },
                {
                    "id": 9999,
                    "name": "ZARA FAR AWAY",
                    "city": "Ankara",
                    "latitude": 39.9334,
                    "longitude": 32.8597
                }
            ]
        }"#;
        let mut stores = parse_physical_stores_json(stores_json, 41.0082, 28.9784, 25);
        assert_eq!(stores.len(), 1);
        assert_eq!(stores[0].store_id, "3925");
        assert!(stores[0].distance_km.unwrap() < 10.0);

        let sizes = vec![SizeInfo {
            id: Some(3),
            sku: Some(607617922),
            name: "M".to_string(),
            availability: SizeAvailability::OutOfStock,
            status_key: "out_of_stock".to_string(),
            status_label: "Tükendi".to_string(),
            is_available: false,
            is_target_m: true,
        }];
        let avail_json = r#"{
            "physicalStores": [
                {
                    "physicalStoreId": "3925",
                    "skus": [
                        { "sku": 607617922, "availability": "in_stock", "units": 4 }
                    ]
                }
            ]
        }"#;
        assert!(merge_store_availability_json(avail_json, &mut stores, &sizes));
        assert_eq!(stores[0].size_stocks.len(), 1);
        assert_eq!(stores[0].size_stocks[0].size_name, "M");
        assert_eq!(stores[0].size_stocks[0].status_key, "in_stock");
        assert_eq!(stores[0].size_stocks[0].units, Some(4));
    }
}
'@

# 5. src/main.rs
Replace-Once -Path "src/main.rs" -Old @'
use zara_stock_checker::config::{
    app_data_dir, is_valid_zara_url, normalize_language, normalize_target_sizes, AppConfig,
    PricePoint, WatchedItem,
};
'@ -New @'
use zara_stock_checker::config::{
    app_data_dir, is_valid_zara_url, normalize_hhmm, normalize_language, normalize_target_sizes,
    normalize_watchlist_sort, sanitize_short_text, AppConfig, PricePoint, WatchedItem,
};
'@

Replace-Once -Path "src/main.rs" -Old @'
use zara_stock_checker::zara::{
    build_ajax_url, detect_inditex_brand, extract_v1_param, parse_product_json, ColorVariant,
    ProductSnapshot, SizeInfo, ZaraClient,
};
'@ -New @'
use zara_stock_checker::zara::{
    build_ajax_url, detect_inditex_brand, extract_v1_param, parse_product_json, ColorVariant,
    ProductSnapshot, SizeInfo, StoreStockResult, ZaraClient,
};
'@

Replace-Once -Path "src/main.rs" -Old @'
    ToggleItemPause {
        id: String,
    },
    SnoozeItem {
        id: String,
        minutes: u64,
    },
    CancelItemSnooze {
        id: String,
    },
    MarkPurchased {
        id: String,
    },
    ClearCache,
'@ -New @'
    SetWatchlistSort {
        sort: String,
    },
    ToggleItemPin {
        id: String,
    },
    UpdateItemMeta {
        id: String,
        custom_name: String,
        group_tag: String,
    },
    SaveDnd {
        enabled: bool,
        start: String,
        end: String,
    },
    ToggleLaunchOnStartup,
    CheckNearbyStores {
        location: String,
        radius_km: u32,
    },
    ToggleItemPause {
        id: String,
    },
    SnoozeItem {
        id: String,
        minutes: u64,
    },
    CancelItemSnooze {
        id: String,
    },
    MarkPurchased {
        id: String,
    },
    ClearCache,
'@

Replace-Once -Path "src/main.rs" -Old @'
#[derive(Debug, Clone, Serialize)]
struct WatchlistItemUi {
    id: String,
    url: String,
    brand: String,
    name: String,
    reference: String,
    color_name: String,
    price_formatted: String,
    price_history: Vec<PricePoint>,
    target_sizes: Vec<String>,
    paused: bool,
    purchased: bool,
    snoozed_remaining_secs: Option<u64>,
    image_count: usize,
    image_proxy_seq: u64,
    in_stock_count: usize,
}

#[derive(Debug, Clone, Serialize)]
struct UiStatePayload {
    app_version: String,
    update_available_tag: Option<String>,
    update_available_url: Option<String>,
    update_download_url: Option<String>,
    update_installing: bool,
    language: String,
    theme: String,
    cutout_mode: String,
    onboarding_completed: bool,
    status_label: String,
    global_paused: bool,
    is_checking: bool,
    sound_muted: bool,
    alarm_ringing: bool,
    prevent_sleep: bool,
    auto_open_on_target: bool,
    auto_pause_on_target: bool,
    notify_price_drop: bool,
    start_minimized: bool,
    check_updates: bool,
    continuous_alarm: bool,
    notify_other_sizes: bool,
    fullscreen_red_alert: bool,
    ntfy_topic: String,
    webhook_url: String,
    github_repo: String,
    engine_key: String,
    active_item_id: Option<String>,
    watchlist: Vec<WatchlistItemUi>,
    product_url: String,
    product_brand: String,
    product_name: String,
    product_reference: String,
    product_color: String,
    color_variants: Vec<ColorVariant>,
    product_price: String,
'@ -New @'
#[derive(Debug, Clone, Serialize)]
struct WatchlistItemUi {
    id: String,
    url: String,
    brand: String,
    name: String,
    custom_name: String,
    original_name: String,
    group_tag: String,
    pinned: bool,
    added_at_epoch: u64,
    reference: String,
    color_name: String,
    price_minor: Option<u64>,
    price_formatted: String,
    price_history: Vec<PricePoint>,
    target_sizes: Vec<String>,
    paused: bool,
    purchased: bool,
    snoozed_remaining_secs: Option<u64>,
    image_count: usize,
    image_proxy_seq: u64,
    in_stock_count: usize,
}

#[derive(Debug, Clone, Serialize)]
struct UiStatePayload {
    app_version: String,
    update_available_tag: Option<String>,
    update_available_url: Option<String>,
    update_download_url: Option<String>,
    update_installing: bool,
    language: String,
    theme: String,
    cutout_mode: String,
    watchlist_sort: String,
    onboarding_completed: bool,
    status_label: String,
    global_paused: bool,
    is_checking: bool,
    sound_muted: bool,
    dnd_enabled: bool,
    dnd_start: String,
    dnd_end: String,
    dnd_active_now: bool,
    launch_on_startup: bool,
    alarm_ringing: bool,
    prevent_sleep: bool,
    auto_open_on_target: bool,
    auto_pause_on_target: bool,
    notify_price_drop: bool,
    start_minimized: bool,
    check_updates: bool,
    continuous_alarm: bool,
    notify_other_sizes: bool,
    fullscreen_red_alert: bool,
    store_location: String,
    store_radius_km: u32,
    store_stock_loading: bool,
    store_stock_result: Option<StoreStockResult>,
    store_stock_error: Option<String>,
    ntfy_topic: String,
    webhook_url: String,
    github_repo: String,
    engine_key: String,
    active_item_id: Option<String>,
    watchlist: Vec<WatchlistItemUi>,
    product_url: String,
    product_brand: String,
    product_name: String,
    product_custom_name: String,
    product_original_name: String,
    product_group_tag: String,
    product_pinned: bool,
    product_reference: String,
    product_color: String,
    color_variants: Vec<ColorVariant>,
    product_price: String,
'@

Replace-Once -Path "src/main.rs" -Old @'
    snapshots: HashMap<String, ProductSnapshot>,
    image_count_by_item: HashMap<String, usize>,
    attempted_image_urls: HashMap<String, Vec<String>>,
    image_seq_by_item: HashMap<String, u64>,
    image_seq_counter: u64,
    update_available: Option<(String, String, Option<String>)>,
    update_installing: bool,
'@ -New @'
    snapshots: HashMap<String, ProductSnapshot>,
    store_stock_loading: bool,
    store_stock_results: HashMap<String, StoreStockResult>,
    store_stock_error: Option<String>,
    image_count_by_item: HashMap<String, usize>,
    attempted_image_urls: HashMap<String, Vec<String>>,
    image_seq_by_item: HashMap<String, u64>,
    image_seq_counter: u64,
    update_available: Option<(String, String, Option<String>)>,
    update_installing: bool,
'@

Replace-Once -Path "src/main.rs" -Old @'
            snapshots: HashMap::new(),
            image_count_by_item: HashMap::new(),
'@ -New @'
            snapshots: HashMap::new(),
            store_stock_loading: false,
            store_stock_results: HashMap::new(),
            store_stock_error: None,
            image_count_by_item: HashMap::new(),
'@

Replace-Once -Path "src/main.rs" -Old @'
                WatchlistItemUi {
                    id: item.id.clone(),
                    url: item.url.clone(),
                    brand: item.brand.clone(),
                    name: snap
                        .map(|s| s.name.clone())
                        .or_else(|| (!item.label.is_empty()).then_some(item.label.clone()))
                        .unwrap_or_else(|| {
                            tr(lang, "Yükleniyor...", "Loading...").to_string()
                        }),
                    reference: snap
                        .map(|s| s.display_reference.clone())
                        .unwrap_or_else(|| "—".to_string()),
                    color_name: snap
                        .map(|s| s.color_name.clone())
                        .unwrap_or_else(|| "—".to_string()),
                    price_formatted: snap
                        .map(|s| s.price_formatted.clone())
                        .unwrap_or_else(|| "—".to_string()),
                    price_history: item.price_history.clone(),
'@ -New @'
                let original_name = snap
                    .map(|s| s.name.clone())
                    .or_else(|| (!item.label.is_empty()).then_some(item.label.clone()))
                    .unwrap_or_else(|| tr(lang, "Yükleniyor...", "Loading...").to_string());
                let display_name = if !item.custom_name.is_empty() {
                    item.custom_name.clone()
                } else {
                    original_name.clone()
                };
                WatchlistItemUi {
                    id: item.id.clone(),
                    url: item.url.clone(),
                    brand: item.brand.clone(),
                    name: display_name,
                    custom_name: item.custom_name.clone(),
                    original_name,
                    group_tag: item.group_tag.clone(),
                    pinned: item.pinned,
                    added_at_epoch: item.added_at_epoch,
                    reference: snap
                        .map(|s| s.display_reference.clone())
                        .unwrap_or_else(|| "—".to_string()),
                    color_name: snap
                        .map(|s| s.color_name.clone())
                        .unwrap_or_else(|| "—".to_string()),
                    price_minor: snap.and_then(|s| s.price_minor).or(item.last_price_minor),
                    price_formatted: snap
                        .map(|s| s.price_formatted.clone())
                        .unwrap_or_else(|| "—".to_string()),
                    price_history: item.price_history.clone(),
'@

Replace-Once -Path "src/main.rs" -Old @'
        let (
            product_url,
            product_brand,
            product_name,
            product_reference,
            product_color,
            product_price,
            target_sizes,
            image_urls,
            image_count,
            image_proxy_seq,
            sizes,
        ) = if let Some(item) = active_item {
            let cached_len = self
                .image_count_by_item
                .get(&item.id)
                .copied()
                .unwrap_or(0);
            let seq = self.image_seq_by_item.get(&item.id).copied().unwrap_or(0);
            if let Some(snap) = active_snap {
                (
                    item.url.clone(),
                    item.brand.clone(),
                    snap.name.clone(),
                    snap.display_reference.clone(),
                    snap.color_name.clone(),
                    snap.price_formatted.clone(),
                    item.target_sizes.clone(),
                    snap.image_urls.clone(),
                    if cached_len > 0 {
                        cached_len
                    } else {
                        snap.image_urls.len()
                    },
                    seq,
                    snap.sizes.clone(),
                )
            } else {
                (
                    item.url.clone(),
                    item.brand.clone(),
                    tr(lang, "Ürün yükleniyor...", "Loading product...").to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    item.target_sizes.clone(),
                    Vec::new(),
                    cached_len,
                    seq,
                    Vec::new(),
                )
            }
        } else {
            (
                String::new(),
                "Zara".to_string(),
                tr(lang, "Henüz ürün seçilmedi", "No product selected").to_string(),
                "—".to_string(),
                "—".to_string(),
                "—".to_string(),
                self.config.target_sizes.clone(),
                Vec::new(),
                0,
                0,
                Vec::new(),
            )
        };
'@ -New @'
        let (
            product_url,
            product_brand,
            product_name,
            product_custom_name,
            product_original_name,
            product_group_tag,
            product_pinned,
            product_reference,
            product_color,
            product_price,
            target_sizes,
            image_urls,
            image_count,
            image_proxy_seq,
            sizes,
        ) = if let Some(item) = active_item {
            let cached_len = self
                .image_count_by_item
                .get(&item.id)
                .copied()
                .unwrap_or(0);
            let seq = self.image_seq_by_item.get(&item.id).copied().unwrap_or(0);
            if let Some(snap) = active_snap {
                let display_name = if !item.custom_name.is_empty() {
                    item.custom_name.clone()
                } else {
                    snap.name.clone()
                };
                (
                    item.url.clone(),
                    item.brand.clone(),
                    display_name,
                    item.custom_name.clone(),
                    snap.name.clone(),
                    item.group_tag.clone(),
                    item.pinned,
                    snap.display_reference.clone(),
                    snap.color_name.clone(),
                    snap.price_formatted.clone(),
                    item.target_sizes.clone(),
                    snap.image_urls.clone(),
                    if cached_len > 0 {
                        cached_len
                    } else {
                        snap.image_urls.len()
                    },
                    seq,
                    snap.sizes.clone(),
                )
            } else {
                let orig = if !item.label.is_empty() {
                    item.label.clone()
                } else {
                    tr(lang, "Ürün yükleniyor...", "Loading product...").to_string()
                };
                let display_name = if !item.custom_name.is_empty() {
                    item.custom_name.clone()
                } else {
                    orig.clone()
                };
                (
                    item.url.clone(),
                    item.brand.clone(),
                    display_name,
                    item.custom_name.clone(),
                    orig,
                    item.group_tag.clone(),
                    item.pinned,
                    "—".to_string(),
                    "—".to_string(),
                    "—".to_string(),
                    item.target_sizes.clone(),
                    Vec::new(),
                    cached_len,
                    seq,
                    Vec::new(),
                )
            }
        } else {
            (
                String::new(),
                "Zara".to_string(),
                tr(lang, "Henüz ürün seçilmedi", "No product selected").to_string(),
                String::new(),
                String::new(),
                String::new(),
                false,
                "—".to_string(),
                "—".to_string(),
                "—".to_string(),
                self.config.target_sizes.clone(),
                Vec::new(),
                0,
                0,
                Vec::new(),
            )
        };
'@

Replace-Once -Path "src/main.rs" -Old @'
            cutout_mode: self.config.cutout_mode.clone(),
            onboarding_completed: self.config.onboarding_completed,
            status_label,
            global_paused: self.global_paused,
            is_checking: self.is_checking,
            sound_muted: self.config.sound_muted,
            alarm_ringing: self.alarm.is_ringing(),
            prevent_sleep: self.config.prevent_sleep,
            auto_open_on_target: self.config.auto_open_on_target,
            auto_pause_on_target: self.config.auto_pause_on_target,
            notify_price_drop: self.config.notify_price_drop,
            start_minimized: self.config.start_minimized,
            check_updates: self.config.check_updates,
            continuous_alarm: self.config.continuous_alarm,
            notify_other_sizes: self.config.notify_other_sizes,
            fullscreen_red_alert: self.config.fullscreen_red_alert,
            ntfy_topic: self.config.ntfy_topic.clone(),
            webhook_url: self.config.webhook_url.clone(),
            github_repo: self.config.github_repo.clone(),
            engine_key: self.engine_key.clone(),
            active_item_id: self.config.active_item_id.clone(),
            watchlist,
            product_url,
            product_brand,
            product_name: product_name.clone(),
            product_reference,
'@ -New @'
            cutout_mode: self.config.cutout_mode.clone(),
            watchlist_sort: self.config.watchlist_sort.clone(),
            onboarding_completed: self.config.onboarding_completed,
            status_label,
            global_paused: self.global_paused,
            is_checking: self.is_checking,
            sound_muted: self.config.sound_muted,
            dnd_enabled: self.config.dnd_enabled,
            dnd_start: self.config.dnd_start.clone(),
            dnd_end: self.config.dnd_end.clone(),
            dnd_active_now: self.config.is_dnd_active_now(),
            launch_on_startup: self.config.launch_on_startup,
            alarm_ringing: self.alarm.is_ringing(),
            prevent_sleep: self.config.prevent_sleep,
            auto_open_on_target: self.config.auto_open_on_target,
            auto_pause_on_target: self.config.auto_pause_on_target,
            notify_price_drop: self.config.notify_price_drop,
            start_minimized: self.config.start_minimized,
            check_updates: self.config.check_updates,
            continuous_alarm: self.config.continuous_alarm,
            notify_other_sizes: self.config.notify_other_sizes,
            fullscreen_red_alert: self.config.fullscreen_red_alert,
            store_location: self.config.store_location.clone(),
            store_radius_km: self.config.store_radius_km,
            store_stock_loading: self.store_stock_loading,
            store_stock_result: self
                .config
                .active_item_id
                .as_deref()
                .and_then(|id| self.store_stock_results.get(id))
                .cloned(),
            store_stock_error: self.store_stock_error.clone(),
            ntfy_topic: self.config.ntfy_topic.clone(),
            webhook_url: self.config.webhook_url.clone(),
            github_repo: self.config.github_repo.clone(),
            engine_key: self.engine_key.clone(),
            active_item_id: self.config.active_item_id.clone(),
            watchlist,
            product_url,
            product_brand,
            product_name: product_name.clone(),
            product_custom_name,
            product_original_name,
            product_group_tag,
            product_pinned,
            product_reference,
'@

Replace-Once -Path "src/main.rs" -Old @'
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                loop {
                    ticker.tick().await;
                    let mut expired_snooze = false;
                    let should_tick = {
                        let mut s = lock_state(&tick_state);
                        let now = now_epoch_secs();
                        for item in s.config.watchlist.iter_mut() {
                            if let Some(until) = item.snoozed_until_epoch {
                                if now >= until {
                                    item.snoozed_until_epoch = None;
                                    expired_snooze = true;
                                }
                            }
                        }
                        s.has_active_runnable_items() && !s.is_checking
                    };
                    if expired_snooze {
                        tick_wake.notify_one();
                    }
                    if should_tick || expired_snooze {
                        let _ = tick_proxy.send_event(UserEvent::SyncUi);
                    }
                }
            });
'@ -New @'
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                let mut last_dnd_active = lock_state(&tick_state).config.is_dnd_active_now();
                loop {
                    ticker.tick().await;
                    let mut expired_snooze = false;
                    let mut dnd_changed = false;
                    let should_tick = {
                        let mut s = lock_state(&tick_state);
                        let now = now_epoch_secs();
                        for item in s.config.watchlist.iter_mut() {
                            if let Some(until) = item.snoozed_until_epoch {
                                if now >= until {
                                    item.snoozed_until_epoch = None;
                                    expired_snooze = true;
                                }
                            }
                        }
                        let dnd_now = s.config.is_dnd_active_now();
                        if dnd_now != last_dnd_active {
                            last_dnd_active = dnd_now;
                            dnd_changed = true;
                            if dnd_now && s.alarm.is_ringing() {
                                s.alarm.stop();
                            }
                        }
                        s.has_active_runnable_items() && !s.is_checking
                    };
                    if expired_snooze {
                        tick_wake.notify_one();
                    }
                    if should_tick || expired_snooze || dnd_changed {
                        let _ = tick_proxy.send_event(UserEvent::SyncUi);
                    }
                }
            });
'@

Replace-Once -Path "src/main.rs" -Old @'
                            sound_muted = s.config.sound_muted;
                            continuous_alarm = s.config.continuous_alarm;
'@ -New @'
                            sound_muted = s.config.sound_muted || s.config.is_dnd_active_now();
                            continuous_alarm = s.config.continuous_alarm;
'@

Replace-Once -Path "src/main.rs" -Old @'
                            sound_muted = s.config.sound_muted;
                            ntfy_topic = s.config.ntfy_topic.clone();
'@ -New @'
                            sound_muted = s.config.sound_muted || s.config.is_dnd_active_now();
                            ntfy_topic = s.config.ntfy_topic.clone();
'@

Replace-Once -Path "src/main.rs" -Old @'
fn main() {
    let mut config = AppConfig::load();
    config.normalize();
'@ -New @'
fn main() {
    let mut config = AppConfig::load();
    config.normalize();
    config.launch_on_startup = power::is_launch_on_startup_enabled();
'@

Replace-Once -Path "src/main.rs" -Old @'
    let ipc_proxy = proxy.clone();
    let ipc_wake = Arc::clone(&wake_notify);
    let ipc_rt = rt_handle.clone();
'@ -New @'
    let ipc_proxy = proxy.clone();
    let ipc_wake = Arc::clone(&wake_notify);
    let ipc_rt = rt_handle.clone();
    let store_client: Arc<tokio::sync::Mutex<Option<ZaraClient>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let ipc_store_client = Arc::clone(&store_client);
'@

Replace-Once -Path "src/main.rs" -Old @'
                IpcCommand::RemoveProduct { id } => {
                    let mut was_red = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        s.config.watchlist.retain(|w| w.id != id);
                        s.snapshots.remove(&id);
'@ -New @'
                IpcCommand::SetWatchlistSort { sort } => {
                    let mut s = lock_state(&ipc_state);
                    s.config.watchlist_sort = normalize_watchlist_sort(&sort);
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleItemPin { id } => {
                    let mut s = lock_state(&ipc_state);
                    if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                        item.pinned = !item.pinned;
                        persist_config_snapshot(&s);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::UpdateItemMeta {
                    id,
                    custom_name,
                    group_tag,
                } => {
                    let mut s = lock_state(&ipc_state);
                    let lang = s.lang().to_string();
                    if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                        item.custom_name = sanitize_short_text(&custom_name, 80);
                        item.group_tag = sanitize_short_text(&group_tag, 24);
                        s.set_toast(tr(&lang, "Ürün bilgileri güncellendi", "Product details updated"));
                        persist_config_snapshot(&s);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SaveDnd {
                    enabled,
                    start,
                    end,
                } => {
                    let mut s = lock_state(&ipc_state);
                    s.config.dnd_enabled = enabled;
                    s.config.dnd_start = normalize_hhmm(&start, "01:00");
                    s.config.dnd_end = normalize_hhmm(&end, "08:00");
                    if s.config.is_dnd_active_now() && s.alarm.is_ringing() {
                        s.alarm.stop();
                    }
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleLaunchOnStartup => {
                    let (next, lang) = {
                        let s = lock_state(&ipc_state);
                        (!s.config.launch_on_startup, s.lang().to_string())
                    };
                    match power::set_launch_on_startup(next) {
                        Ok(()) => {
                            let mut s = lock_state(&ipc_state);
                            s.config.launch_on_startup = next;
                            s.set_toast(if next {
                                tr(&lang, "Windows açılışında başlatma açıldı", "Launch on startup enabled")
                            } else {
                                tr(&lang, "Windows açılışında başlatma kapatıldı", "Launch on startup disabled")
                            });
                            persist_config_snapshot(&s);
                        }
                        Err(err) => {
                            let mut s = lock_state(&ipc_state);
                            s.set_toast(format!("{}: {err}", tr(&lang, "Başlangıç ayarı hatası", "Startup error")));
                        }
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CheckNearbyStores {
                    location,
                    radius_km,
                } => {
                    let clean_loc = sanitize_short_text(&location, 64);
                    let radius = radius_km.clamp(5, 100);
                    let prep = {
                        let mut s = lock_state(&ipc_state);
                        let lang = s.lang().to_string();
                        s.config.store_location = clean_loc.clone();
                        s.config.store_radius_km = radius;
                        persist_config_snapshot(&s);
                        if clean_loc.is_empty() {
                            s.set_toast(tr(&lang, "Şehir, semt veya enlem,boylam girin", "Enter a city, district, or lat,lng"));
                            None
                        } else if s.store_stock_loading {
                            None
                        } else if let Some(active_id) = s.config.active_item_id.clone() {
                            if let Some(snap) = s.snapshots.get(&active_id).cloned() {
                                s.store_stock_loading = true;
                                s.store_stock_error = None;
                                Some((active_id, snap, lang))
                            } else {
                                s.set_toast(tr(
                                    &lang,
                                    "Ürün verisi henüz yükleniyor, birkaç saniye sonra tekrar deneyin",
                                    "Product data is still loading, please try again shortly",
                                ));
                                None
                            }
                        } else {
                            None
                        }
                    };
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    if let Some((item_id, snap, lang)) = prep {
                        let st = Arc::clone(&ipc_state);
                        let px = ipc_proxy.clone();
                        let sc = Arc::clone(&ipc_store_client);
                        ipc_rt.spawn(async move {
                            let res = {
                                let mut guard = sc.lock().await;
                                if guard.is_none() {
                                    *guard = ZaraClient::new().ok();
                                }
                                if let Some(ref client) = *guard {
                                    client
                                        .fetch_nearby_store_stock(&item_id, &snap, &clean_loc, radius, &lang)
                                        .await
                                } else {
                                    Err(zara_stock_checker::zara::FetchError::Network(
                                        "HTTP client unavailable".to_string(),
                                    ))
                                }
                            };
                            {
                                let mut s = lock_state(&st);
                                s.store_stock_loading = false;
                                match res {
                                    Ok(store_res) => {
                                        s.store_stock_error = None;
                                        s.store_stock_results.insert(item_id, store_res);
                                    }
                                    Err(err) => {
                                        s.store_stock_error = Some(err.display_localized(&lang));
                                    }
                                }
                            }
                            let _ = px.send_event(UserEvent::SyncUi);
                        });
                    }
                }
                IpcCommand::RemoveProduct { id } => {
                    let mut was_red = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        s.config.watchlist.retain(|w| w.id != id);
                        s.snapshots.remove(&id);
                        s.store_stock_results.remove(&id);
'@

# 6. assets/index.html
Replace-Once -Path "assets/index.html" -Old @'
    button, input { font: inherit; color: inherit; }
    button { cursor: pointer; border: none; background: none; }
'@ -New @'
    button, input, select { font: inherit; color: inherit; }
    button { cursor: pointer; border: none; background: none; }
    select option { background: var(--surface); color: var(--text); }
'@

Replace-Once -Path "assets/index.html" -Old @'
    .sidebar-head span { font-size: 13px; font-weight: 600; }
    .add-box {
      padding: 12px 14px;
      border-bottom: 1px solid var(--border);
      display: flex;
      flex-direction: column;
      gap: 8px;
      animation: panelIn 180ms ease-out;
    }
    .watchlist-scroll {
'@ -New @'
    .sidebar-head span { font-size: 13px; font-weight: 600; }
    .sidebar-controls {
      padding: 10px 12px;
      border-bottom: 1px solid var(--border);
      display: flex;
      flex-direction: column;
      gap: 7px;
      flex-shrink: 0;
    }
    .sidebar-search-row {
      display: flex;
      gap: 6px;
      align-items: center;
    }
    .sidebar-search-row .input { height: 31px; padding: 0 10px; font-size: 12px; }
    .select-sm {
      height: 31px;
      padding: 0 8px;
      border-radius: var(--radius-sm);
      background: var(--bg);
      border: 1px solid var(--border);
      color: var(--text);
      font-size: 11.5px;
      outline: none;
      cursor: pointer;
    }
    .select-sm:focus { border-color: var(--primary); }
    .group-filter-bar {
      display: flex;
      align-items: center;
      gap: 5px;
      overflow-x: auto;
      padding-bottom: 2px;
    }
    .group-chip {
      height: 23px;
      padding: 0 9px;
      border-radius: 999px;
      border: 1px solid var(--border);
      background: var(--bg);
      color: var(--muted);
      font-size: 11px;
      white-space: nowrap;
      flex-shrink: 0;
      transition: border-color var(--ease), color var(--ease), background var(--ease);
    }
    .group-chip:hover { color: var(--text); border-color: var(--border-strong); }
    .group-chip.active {
      border-color: var(--primary);
      background: var(--target-pill-bg);
      color: var(--primary);
      font-weight: 600;
    }
    .add-box {
      padding: 12px 14px;
      border-bottom: 1px solid var(--border);
      display: flex;
      flex-direction: column;
      gap: 8px;
      animation: panelIn 180ms ease-out;
    }
    .watchlist-scroll {
'@

Replace-Once -Path "assets/index.html" -Old @'
    .watch-flag { font-size: 10.5px; color: var(--muted); }
    .watch-name {
'@ -New @'
    .watch-item-badges { display: inline-flex; align-items: center; gap: 5px; min-width: 0; }
    .watch-pin {
      display: inline-flex;
      align-items: center;
      color: var(--primary);
      font-size: 10px;
      font-weight: 600;
      letter-spacing: 0.03em;
    }
    .watch-tag {
      font-size: 10px;
      padding: 1px 6px;
      border-radius: 999px;
      border: 1px solid var(--border);
      background: var(--surface-elevated);
      color: var(--muted);
      max-width: 84px;
      overflow: hidden;
      text-overflow: ellipsis;
      white-space: nowrap;
    }
    .watch-flag { font-size: 10.5px; color: var(--muted); }
    .watch-name {
'@

Replace-Once -Path "assets/index.html" -Old @'
    .cutout-img {
      max-width: 100%;
      max-height: 100%;
      object-fit: contain;
      display: block;
      filter: drop-shadow(0 18px 28px rgba(0, 0, 0, 0.44));
      animation: fadeScale 240ms cubic-bezier(0.22, 1, 0.36, 1);
    }
'@ -New @'
    .cutout-img {
      max-width: 100%;
      max-height: 100%;
      object-fit: contain;
      display: block;
      cursor: zoom-in;
      filter: drop-shadow(0 18px 28px rgba(0, 0, 0, 0.44));
      animation: fadeScale 240ms cubic-bezier(0.22, 1, 0.36, 1);
    }
    .stage-zoom-btn {
      position: absolute;
      top: 10px;
      right: 10px;
      width: 30px;
      height: 30px;
      border-radius: 999px;
      background: var(--stage-ctrl-bg);
      border: 1px solid var(--border);
      color: var(--muted);
      display: inline-flex;
      align-items: center;
      justify-content: center;
      transition: color var(--ease), border-color var(--ease), background var(--ease);
    }
    .stage-zoom-btn:hover { color: var(--text); border-color: var(--border-strong); background: var(--surface-elevated); }
    .product-title-row {
      display: flex;
      align-items: flex-start;
      justify-content: space-between;
      gap: 8px;
    }
    .product-orig-name {
      font-size: 11.5px;
      color: var(--muted);
      margin-top: 2px;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .meta-edit-box {
      margin-top: 10px;
      padding: 10px 11px;
      border-radius: var(--radius-sm);
      background: var(--bg);
      border: 1px solid var(--border);
      display: flex;
      flex-direction: column;
      gap: 8px;
      animation: panelIn 160ms ease-out;
    }
    .meta-edit-box .input { height: 32px; font-size: 12px; }
    .btn-secondary.active-pin { border-color: var(--primary); color: var(--primary); }
'@

Replace-Once -Path "assets/index.html" -Old @'
    .tab-bar {
      position: relative;
      display: flex;
      align-items: center;
      gap: 4px;
      padding: 0 18px;
      height: 50px;
      border-bottom: 1px solid var(--border);
      flex-shrink: 0;
    }
    .tab-btn {
      position: relative;
      height: 100%;
      padding: 0 13px;
      font-size: 13px;
      font-weight: 500;
      color: var(--muted);
      transition: color var(--ease);
    }
'@ -New @'
    .tab-bar {
      position: relative;
      display: flex;
      align-items: center;
      gap: 2px;
      padding: 0 16px;
      height: 50px;
      border-bottom: 1px solid var(--border);
      flex-shrink: 0;
      overflow-x: auto;
      scrollbar-width: none;
    }
    .tab-bar::-webkit-scrollbar { display: none; }
    .tab-btn {
      position: relative;
      height: 100%;
      padding: 0 11px;
      font-size: 13px;
      font-weight: 500;
      color: var(--muted);
      white-space: nowrap;
      flex-shrink: 0;
      transition: color var(--ease);
    }
'@

Replace-Once -Path "assets/index.html" -Old @'
    .toast {
      position: fixed;
      bottom: 50px;
      right: 26px;
      z-index: 50;
      max-width: 380px;
      padding: 11px 16px;
      border-radius: var(--radius-md);
      background: var(--surface-elevated);
      border: 1px solid var(--border-strong);
      font-size: 13px;
      font-weight: 500;
      box-shadow: 0 12px 30px rgba(0, 0, 0, 0.45);
      animation: panelIn 180ms ease-out;
    }
'@ -New @'
    .dnd-times-row {
      display: grid;
      grid-template-columns: 1fr 1fr auto;
      gap: 8px;
      align-items: end;
      padding: 10px 12px;
      border-radius: var(--radius-md);
      background: var(--bg);
      border: 1px solid var(--border);
    }
    .dnd-times-row .input { height: 32px; padding: 0 8px; font-size: 12px; }
    .dnd-times-row .field-label { margin-bottom: 4px; font-size: 11px; }

    .stores-toolbar {
      display: flex;
      gap: 8px;
      align-items: center;
      margin-bottom: 10px;
    }
    .stores-toolbar .input { height: 36px; flex: 1; }
    .stores-toolbar .select-sm { height: 36px; }
    .store-quick-cities {
      display: flex;
      flex-wrap: wrap;
      gap: 6px;
      margin-bottom: 14px;
    }
    .store-notice {
      padding: 10px 12px;
      border-radius: var(--radius-sm);
      background: var(--bg);
      border: 1px solid var(--border-strong);
      color: var(--muted);
      font-size: 12px;
      line-height: 1.45;
      margin-bottom: 12px;
    }
    .store-list {
      display: flex;
      flex-direction: column;
      gap: 9px;
    }
    .store-card {
      padding: 12px 14px;
      border-radius: var(--radius-md);
      background: var(--bg);
      border: 1px solid var(--border);
      display: flex;
      flex-direction: column;
      gap: 7px;
    }
    .store-card-head {
      display: flex;
      align-items: baseline;
      justify-content: space-between;
      gap: 10px;
    }
    .store-name { font-size: 13px; font-weight: 600; color: var(--text); }
    .store-dist { font-size: 11.5px; color: var(--primary); font-weight: 600; flex-shrink: 0; }
    .store-addr { font-size: 11.5px; color: var(--muted); }
    .store-sizes-row { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 2px; }
    .store-card-foot {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      margin-top: 2px;
    }

    .drop-overlay {
      position: fixed;
      inset: 0;
      z-index: 55;
      background: var(--backdrop);
      backdrop-filter: blur(4px);
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 28px;
      pointer-events: none;
    }
    .drop-card {
      width: min(460px, 100%);
      padding: 36px 28px;
      border-radius: 20px;
      background: var(--surface);
      border: 1.5px dashed var(--primary);
      text-align: center;
      display: flex;
      flex-direction: column;
      align-items: center;
      gap: 10px;
      animation: fadeScale 150ms ease-out;
    }
    .drop-card strong { font-size: 16px; color: var(--text); }
    .drop-card span { font-size: 12.5px; color: var(--muted); }

    .lightbox-overlay {
      position: fixed;
      inset: 0;
      z-index: 58;
      background: rgba(8, 6, 8, 0.90);
      backdrop-filter: blur(6px);
      display: flex;
      flex-direction: column;
      animation: fadeScale 160ms ease-out;
    }
    .lightbox-bar {
      height: 54px;
      padding: 0 20px;
      display: flex;
      align-items: center;
      justify-content: space-between;
      border-bottom: 1px solid var(--border);
      flex-shrink: 0;
    }
    .lightbox-title {
      font-size: 13px;
      font-weight: 500;
      color: var(--text);
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
      max-width: 55%;
    }
    .lightbox-tools { display: flex; align-items: center; gap: 8px; }
    .lightbox-stage {
      flex: 1;
      min-height: 0;
      position: relative;
      display: flex;
      align-items: center;
      justify-content: center;
      overflow: hidden;
      user-select: none;
    }
    .lightbox-img {
      max-width: 88vw;
      max-height: 82vh;
      object-fit: contain;
      transform-origin: center center;
      transition: transform 90ms ease-out;
      filter: drop-shadow(0 24px 44px rgba(0, 0, 0, 0.55));
      cursor: zoom-in;
      -webkit-user-drag: none;
    }
    .lightbox-img.zoomed { cursor: grab; }
    .lightbox-img.dragging { cursor: grabbing; transition: none; }
    .lightbox-nav-btn {
      position: absolute;
      top: 50%;
      transform: translateY(-50%);
      width: 40px;
      height: 40px;
      border-radius: 999px;
      background: var(--stage-ctrl-bg);
      border: 1px solid var(--border-strong);
      color: var(--text);
      font-size: 20px;
      display: inline-flex;
      align-items: center;
      justify-content: center;
    }
    .lightbox-nav-btn:hover { background: var(--surface-elevated); }
    .lightbox-nav-prev { left: 20px; }
    .lightbox-nav-next { right: 20px; }

    .toast {
      position: fixed;
      bottom: 50px;
      right: 26px;
      z-index: 50;
      max-width: 380px;
      padding: 11px 16px;
      border-radius: var(--radius-md);
      background: var(--surface-elevated);
      border: 1px solid var(--border-strong);
      font-size: 13px;
      font-weight: 500;
      box-shadow: 0 12px 30px rgba(0, 0, 0, 0.45);
      animation: panelIn 180ms ease-out;
    }
'@

Replace-Once -Path "assets/index.html" -Old @'
        <div class="add-box" id="add-box" hidden>
          <input type="url" class="input mono" id="add-url-input" placeholder="https://www.zara.com/..." />
          <div class="btn-row">
            <button type="button" class="btn btn-primary btn-sm" id="btn-add-confirm">Add</button>
            <button type="button" class="btn btn-ghost btn-sm" id="btn-add-cancel">Cancel</button>
          </div>
        </div>
        <div class="watchlist-scroll" id="watchlist-scroll"></div>
'@ -New @'
        <div class="add-box" id="add-box" hidden>
          <input type="url" class="input mono" id="add-url-input" placeholder="https://www.zara.com/..." />
          <div class="btn-row">
            <button type="button" class="btn btn-primary btn-sm" id="btn-add-confirm">Add</button>
            <button type="button" class="btn btn-ghost btn-sm" id="btn-add-cancel">Cancel</button>
          </div>
        </div>
        <div class="sidebar-controls">
          <div class="sidebar-search-row">
            <input type="search" class="input" id="wl-search-input" placeholder="Search..." />
            <select class="select-sm" id="wl-sort-select" aria-label="Sort">
              <option value="added_desc" id="opt-sort-newest">Newest</option>
              <option value="added_asc" id="opt-sort-oldest">Oldest</option>
              <option value="price_asc" id="opt-sort-pasc">Price ↑</option>
              <option value="price_desc" id="opt-sort-pdesc">Price ↓</option>
              <option value="stock" id="opt-sort-stock">In Stock</option>
            </select>
          </div>
          <div class="group-filter-bar" id="group-filter-bar" hidden></div>
        </div>
        <div class="watchlist-scroll" id="watchlist-scroll"></div>
'@

Replace-Once -Path "assets/index.html" -Old @'
        <div class="stage" id="product-stage">
          <img id="product-img" class="cutout-img" alt="" referrerpolicy="no-referrer" hidden />
          <div class="product-placeholder" id="product-placeholder">
            <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M20.38 3.46L16 2a4 4 0 0 1-8 0L3.62 3.46a2 2 0 0 0-1.34 2.23l.58 3.47a1 1 0 0 0 .99.84H6v10c0 1.1.9 2 2 2h8a2 2 0 0 0 2-2V10h2.15a1 1 0 0 0 .99-.84l.58-3.47a2 2 0 0 0-1.34-2.23z"/></svg>
            <span id="placeholder-text">Only plain white-background photos are loaded and cleaned here.</span>
          </div>
          <div class="stage-nav" id="stage-nav" hidden>
            <button type="button" class="stage-arrow" id="btn-img-prev" aria-label="Previous image">‹</button>
            <span class="stage-counter tabular" id="stage-counter">1 / 1</span>
            <button type="button" class="stage-arrow" id="btn-img-next" aria-label="Next image">›</button>
          </div>
        </div>

        <div>
          <h1 class="product-title" id="product-name">No product selected</h1>
          <div class="product-meta tabular">
            <span id="product-brand">—</span>
            <span>·</span>
            <span class="mono" id="product-ref">—</span>
            <span>·</span>
            <span id="product-color">—</span>
            <span>·</span>
            <span class="product-price" id="product-price">—</span>
          </div>
          <div class="color-variants" id="color-variants" hidden>
            <div class="color-swatches" id="color-swatches"></div>
            <span class="color-variant-hint" id="color-variant-hint"></span>
          </div>
          <div class="item-actions">
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-pause">Pause</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-snooze">Snooze 30m</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-purchased">Purchased</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-copy-link">Copy</button>
            <button type="button" class="btn btn-ghost btn-sm" id="btn-item-remove">Remove</button>
            <button type="button" class="icon-btn" id="btn-open-external" style="width:30px;height:30px" title="Open">
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>
            </button>
          </div>
        </div>
'@ -New @'
        <div class="stage" id="product-stage">
          <img id="product-img" class="cutout-img" alt="" referrerpolicy="no-referrer" hidden />
          <button type="button" class="stage-zoom-btn" id="btn-stage-zoom" title="Zoom" hidden>
            <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/><line x1="11" y1="8" x2="11" y2="14"/><line x1="8" y1="11" x2="14" y2="11"/></svg>
          </button>
          <div class="product-placeholder" id="product-placeholder">
            <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M20.38 3.46L16 2a4 4 0 0 1-8 0L3.62 3.46a2 2 0 0 0-1.34 2.23l.58 3.47a1 1 0 0 0 .99.84H6v10c0 1.1.9 2 2 2h8a2 2 0 0 0 2-2V10h2.15a1 1 0 0 0 .99-.84l.58-3.47a2 2 0 0 0-1.34-2.23z"/></svg>
            <span id="placeholder-text">Only plain white-background photos are loaded and cleaned here.</span>
          </div>
          <div class="stage-nav" id="stage-nav" hidden>
            <button type="button" class="stage-arrow" id="btn-img-prev" aria-label="Previous image">‹</button>
            <span class="stage-counter tabular" id="stage-counter">1 / 1</span>
            <button type="button" class="stage-arrow" id="btn-img-next" aria-label="Next image">›</button>
          </div>
        </div>

        <div>
          <div class="product-title-row">
            <div style="min-width:0; flex:1;">
              <h1 class="product-title" id="product-name">No product selected</h1>
              <div class="product-orig-name" id="product-orig-name" hidden></div>
            </div>
            <button type="button" class="icon-btn" id="btn-edit-meta" style="width:28px;height:28px;flex-shrink:0" title="Rename / Tag" disabled>
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.121 2.121 0 0 1 3 3L7 19l-4 1 1-4L16.5 3.5z"/></svg>
            </button>
          </div>
          <div class="meta-edit-box" id="meta-edit-box" hidden>
            <input type="text" class="input" id="meta-name-input" maxlength="80" placeholder="Custom name (optional)" />
            <input type="text" class="input" id="meta-tag-input" maxlength="24" placeholder="Group / tag (e.g. Winter, Gift)" />
            <div class="btn-row">
              <button type="button" class="btn btn-primary btn-sm" id="btn-meta-save">Save</button>
              <button type="button" class="btn btn-ghost btn-sm" id="btn-meta-cancel">Cancel</button>
            </div>
          </div>
          <div class="product-meta tabular">
            <span id="product-brand">—</span>
            <span>·</span>
            <span class="mono" id="product-ref">—</span>
            <span>·</span>
            <span id="product-color">—</span>
            <span>·</span>
            <span class="product-price" id="product-price">—</span>
            <span class="watch-tag" id="product-tag-badge" hidden></span>
          </div>
          <div class="color-variants" id="color-variants" hidden>
            <div class="color-swatches" id="color-swatches"></div>
            <span class="color-variant-hint" id="color-variant-hint"></span>
          </div>
          <div class="item-actions">
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-pin">Pin</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-pause">Pause</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-snooze">Snooze 30m</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-item-purchased">Purchased</button>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-copy-link">Copy</button>
            <button type="button" class="btn btn-ghost btn-sm" id="btn-item-remove">Remove</button>
            <button type="button" class="icon-btn" id="btn-open-external" style="width:30px;height:30px" title="Open">
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>
            </button>
          </div>
        </div>
'@

Replace-Once -Path "assets/index.html" -Old @'
        <nav class="tab-bar" role="tablist">
          <button type="button" class="tab-btn active" data-tab="sizes" id="tab-btn-sizes">Sizes</button>
          <button type="button" class="tab-btn" data-tab="prices" id="tab-btn-prices">Prices</button>
          <button type="button" class="tab-btn" data-tab="schedule" id="tab-btn-schedule">Schedule</button>
          <button type="button" class="tab-btn" data-tab="activity" id="tab-btn-activity">Activity</button>
          <span class="tab-indicator" id="tab-indicator"></span>
        </nav>
'@ -New @'
        <nav class="tab-bar" role="tablist">
          <button type="button" class="tab-btn active" data-tab="sizes" id="tab-btn-sizes">Sizes</button>
          <button type="button" class="tab-btn" data-tab="prices" id="tab-btn-prices">Prices</button>
          <button type="button" class="tab-btn" data-tab="stores" id="tab-btn-stores">Stores</button>
          <button type="button" class="tab-btn" data-tab="schedule" id="tab-btn-schedule">Schedule</button>
          <button type="button" class="tab-btn" data-tab="activity" id="tab-btn-activity">Activity</button>
          <span class="tab-indicator" id="tab-indicator"></span>
        </nav>
'@

Replace-Once -Path "assets/index.html" -Old @'
          <!-- Price History Tab -->
          <div class="tab-panel" id="panel-prices" hidden>
            <p class="section-hint" id="prices-hint">Recorded price changes for the selected product</p>
            <div class="diag-list tabular" id="prices-list"></div>
          </div>

          <!-- Schedule & Health Tab -->
'@ -New @'
          <!-- Price History Tab -->
          <div class="tab-panel" id="panel-prices" hidden>
            <p class="section-hint" id="prices-hint">Recorded price changes for the selected product</p>
            <div class="diag-list tabular" id="prices-list"></div>
          </div>

          <!-- Physical Stores Tab -->
          <div class="tab-panel" id="panel-stores" hidden>
            <p class="section-hint" id="stores-hint">Search nearby physical Zara stores for the selected product</p>
            <div class="stores-toolbar">
              <input type="text" class="input" id="store-loc-input" placeholder="City, district or lat,lng (e.g. İstanbul, Kadıköy)" />
              <select class="select-sm tabular" id="store-radius-select">
                <option value="10">10 km</option>
                <option value="25" selected>25 km</option>
                <option value="50">50 km</option>
                <option value="100">100 km</option>
              </select>
              <button type="button" class="btn btn-primary btn-sm" id="btn-check-stores" style="height:36px;padding:0 14px">Search</button>
            </div>
            <div class="store-quick-cities">
              <button type="button" class="group-chip" data-quick-city="İstanbul">İstanbul</button>
              <button type="button" class="group-chip" data-quick-city="Ankara">Ankara</button>
              <button type="button" class="group-chip" data-quick-city="İzmir">İzmir</button>
              <button type="button" class="group-chip" data-quick-city="Bursa">Bursa</button>
              <button type="button" class="group-chip" data-quick-city="Antalya">Antalya</button>
            </div>
            <div id="stores-results"></div>
          </div>

          <!-- Schedule & Health Tab -->
'@

Replace-Once -Path "assets/index.html" -Old @'
      <span class="footer-right tabular">
        <span class="update-link" id="update-banner" hidden></span>
        <span id="footer-state">Idle</span>
        <span>·</span>
        <span id="engine-text">Direct</span>
      </span>
'@ -New @'
      <span class="footer-right tabular">
        <span class="update-link" id="update-banner" hidden></span>
        <span id="footer-dnd" hidden></span>
        <span id="footer-state">Idle</span>
        <span>·</span>
        <span id="engine-text">Direct</span>
      </span>
'@

Replace-Once -Path "assets/index.html" -Old @'
          <h2 id="st-heading">Settings</h2>
          <span class="mono" id="st-version" style="font-size:11.5px; color:var(--muted);">v1.0.4</span>
'@ -New @'
          <h2 id="st-heading">Settings</h2>
          <span class="mono" id="st-version" style="font-size:11.5px; color:var(--muted);">v1.0.5</span>
'@

Replace-Once -Path "assets/index.html" -Old @'
          <div class="toggle-item" id="tg-minimized"><div class="toggle-copy"><strong id="tg-min-t">Start minimized to tray</strong><span id="tg-min-d">Launch quietly in Windows system tray</span></div><span class="switch" id="sw-minimized"></span></div>
          <div class="toggle-item" id="tg-updates"><div class="toggle-copy"><strong id="tg-upd-t">Automatic update check</strong><span id="tg-upd-d">Check GitHub Releases for new versions</span></div><span class="switch" id="sw-updates"></span></div>
        </div>
      </div>
'@ -New @'
          <div class="toggle-item" id="tg-dnd"><div class="toggle-copy"><strong id="tg-dnd-t">Do Not Disturb schedule</strong><span id="tg-dnd-d">Mute sounds automatically during quiet hours</span></div><span class="switch" id="sw-dnd"></span></div>
          <div class="dnd-times-row" id="dnd-times-row" hidden>
            <div><label class="field-label" for="dnd-start-input" id="dnd-lbl-start">From</label><input type="time" class="input tabular" id="dnd-start-input" value="01:00" /></div>
            <div><label class="field-label" for="dnd-end-input" id="dnd-lbl-end">Until</label><input type="time" class="input tabular" id="dnd-end-input" value="08:00" /></div>
            <button type="button" class="btn btn-secondary btn-sm" id="btn-save-dnd" style="height:32px">Save</button>
          </div>
          <div class="toggle-item" id="tg-startup"><div class="toggle-copy"><strong id="tg-start-t">Launch on Windows startup</strong><span id="tg-start-d">Start automatically when signing in to Windows</span></div><span class="switch" id="sw-startup"></span></div>
          <div class="toggle-item" id="tg-minimized"><div class="toggle-copy"><strong id="tg-min-t">Start minimized to tray</strong><span id="tg-min-d">Launch quietly in Windows system tray</span></div><span class="switch" id="sw-minimized"></span></div>
          <div class="toggle-item" id="tg-updates"><div class="toggle-copy"><strong id="tg-upd-t">Automatic update check</strong><span id="tg-upd-d">Check GitHub Releases for new versions</span></div><span class="switch" id="sw-updates"></span></div>
        </div>
      </div>
'@

Replace-Once -Path "assets/index.html" -Old @'
  <div class="toast" id="toast" hidden></div>
'@ -New @'
  <div class="drop-overlay" id="drop-overlay" hidden>
    <div class="drop-card">
      <svg width="34" height="34" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" style="color:var(--primary)"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>
      <strong id="drop-title">Drop Zara product link here</strong>
      <span id="drop-sub">Adds the product directly to your watchlist</span>
    </div>
  </div>

  <div class="lightbox-overlay" id="lightbox-overlay" hidden>
    <div class="lightbox-bar">
      <span class="lightbox-title" id="lb-title">—</span>
      <div class="lightbox-tools tabular">
        <span id="lb-counter" style="font-size:12px;color:var(--muted)">1 / 1</span>
        <button type="button" class="btn btn-secondary btn-sm" id="btn-lb-out">−</button>
        <button type="button" class="btn btn-secondary btn-sm" id="btn-lb-reset">100%</button>
        <button type="button" class="btn btn-secondary btn-sm" id="btn-lb-in">+</button>
        <button type="button" class="icon-btn" id="btn-lb-close" style="width:30px;height:30px">✕</button>
      </div>
    </div>
    <div class="lightbox-stage" id="lb-stage">
      <button type="button" class="lightbox-nav-btn lightbox-nav-prev" id="btn-lb-prev" hidden>‹</button>
      <img id="lb-img" class="lightbox-img" alt="" referrerpolicy="no-referrer" />
      <button type="button" class="lightbox-nav-btn lightbox-nav-next" id="btn-lb-next" hidden>›</button>
    </div>
  </div>

  <div class="toast" id="toast" hidden></div>
'@

Replace-Once -Path "assets/index.html" -Old @'
      var currentGalleryIdx = 0;
      var currentImageKey = '';
      var dismissedUpdateTag = '';
'@ -New @'
      var currentGalleryIdx = 0;
      var currentImageKey = '';
      var dismissedUpdateTag = '';
      var wlSearchQuery = '';
      var wlGroupFilter = '';
      var internalDrag = false;
      var dragDepth = 0;
      var lbOpen = false;
      var lbZoom = 1;
      var lbPanX = 0;
      var lbPanY = 0;
      var lbDragging = false;
      var lbDragMoved = false;
      var lbStartX = 0;
      var lbStartY = 0;
      var lbOrigX = 0;
      var lbOrigY = 0;
'@

Replace-Once -Path "assets/index.html" -Old @'
          tabSizes: 'Sizes',
          tabPrices: 'Prices',
          tabSchedule: 'Schedule',
          tabActivity: 'Activity',
'@ -New @'
          tabSizes: 'Sizes',
          tabPrices: 'Prices',
          tabStores: 'Stores',
          tabSchedule: 'Schedule',
          tabActivity: 'Activity',
          searchPlaceholder: 'Search products…',
          sortNewest: 'Newest',
          sortOldest: 'Oldest',
          sortPriceAsc: 'Price ↑',
          sortPriceDesc: 'Price ↓',
          sortStock: 'In Stock',
          groupAll: 'All',
          noFilterMatch: 'No products match this filter.',
          pin: 'Pin',
          unpin: 'Unpin',
          pinnedBadge: 'PIN',
          editMetaTitle: 'Rename / Tag',
          customNamePh: 'Custom product name (leave empty for original)',
          groupTagPh: 'Group / tag (e.g. Winter, Gift)',
          zoomTitle: 'Zoom image',
          dropTitle: 'Drop Zara product link here',
          dropSub: 'Adds the product directly to your watchlist',
          dropInvalid: 'Drop a valid https://www.zara.com/... product link',
          tgDndT: 'Do Not Disturb schedule',
          tgDndD: 'Mute sounds automatically during quiet hours',
          dndFrom: 'From',
          dndUntil: 'Until',
          dndActiveFooter: 'DND {s}–{e}',
          tgStartT: 'Launch on Windows startup',
          tgStartD: 'Start automatically when signing in to Windows',
          storesHint: 'On-demand check for nearby physical Zara stores',
          storeLocPh: 'City, district or lat,lng (e.g. İstanbul, Kadıköy)',
          storeSearchBtn: 'Search',
          storeSearching: 'Searching nearby Zara stores…',
          storeEmptyPrompt: 'Enter a city or district above and click Search.',
          storeNoResults: 'No stores found within the selected radius.',
          storeOpenMaps: 'Maps',
          storeOpenZara: 'Open on Zara',
          storeCheckedMeta: '{loc} · {time}',
          storeUnits: '{n} left',
'@

Replace-Once -Path "assets/index.html" -Old @'
          tabSizes: 'Bedenler',
          tabPrices: 'Fiyatlar',
          tabSchedule: 'Zamanlama',
          tabActivity: 'Hareketler',
'@ -New @'
          tabSizes: 'Bedenler',
          tabPrices: 'Fiyatlar',
          tabStores: 'Mağazalar',
          tabSchedule: 'Zamanlama',
          tabActivity: 'Hareketler',
          searchPlaceholder: 'Ürün ara…',
          sortNewest: 'En Yeni',
          sortOldest: 'En Eski',
          sortPriceAsc: 'Fiyat ↑',
          sortPriceDesc: 'Fiyat ↓',
          sortStock: 'Stokta',
          groupAll: 'Tümü',
          noFilterMatch: 'Filtreyle eşleşen ürün yok.',
          pin: 'Sabitle',
          unpin: 'Sabitlemeyi Kaldır',
          pinnedBadge: 'SABİT',
          editMetaTitle: 'İsim / Etiket Düzenle',
          customNamePh: 'Özel ürün ismi (boş bırakılırsa orijinal)',
          groupTagPh: 'Grup / etiket (örn. Kışlık, Hediye)',
          zoomTitle: 'Görseli büyüt',
          dropTitle: 'Zara ürün linkini buraya bırakın',
          dropSub: 'Ürün doğrudan takip listenize eklenir',
          dropInvalid: 'Geçerli bir https://www.zara.com/... linki bırakın',
          tgDndT: 'Rahatsız Etme zamanlayıcısı',
          tgDndD: 'Belirlenen saatlerde sesi otomatik kapatır',
          dndFrom: 'Başlangıç',
          dndUntil: 'Bitiş',
          dndActiveFooter: 'Sessiz {s}–{e}',
          tgStartT: 'Windows açılışında başlat',
          tgStartD: 'Bilgisayar açıldığında otomatik başlar',
          storesHint: 'Seçili ürün için yakındaki fiziksel Zara mağazalarını sorgular',
          storeLocPh: 'Şehir, semt veya enlem,boylam (örn. İstanbul, Kadıköy)',
          storeSearchBtn: 'Mağazaları Ara',
          storeSearching: 'Yakındaki Zara mağazaları aranıyor…',
          storeEmptyPrompt: 'Yukarıya bir şehir veya semt yazıp Mağazaları Ara tuşuna basın.',
          storeNoResults: 'Seçilen yarıçapta mağaza bulunamadı.',
          storeOpenMaps: 'Haritada Aç',
          storeOpenZara: "Zara'da Aç",
          storeCheckedMeta: '{loc} · {time}',
          storeUnits: '{n} adet',
'@

Replace-Once -Path "assets/index.html" -Old @'
        if (currentGalleryIdx >= list.length) currentGalleryIdx = 0;
        nav.hidden = (list.length <= 1);
        document.getElementById('stage-counter').textContent = (currentGalleryIdx + 1) + ' / ' + list.length;
        var key = itemId + ':' + seq + ':' + mode + ':' + currentGalleryIdx + ':' + list.length;
        if (key === currentImageKey && !imgEl.hidden) return;
        currentImageKey = key;
        imgEl.src = list[currentGalleryIdx];
        imgEl.hidden = false;
        placeholder.hidden = true;
      }
'@ -New @'
        if (currentGalleryIdx >= list.length) currentGalleryIdx = 0;
        nav.hidden = (list.length <= 1);
        document.getElementById('stage-counter').textContent = (currentGalleryIdx + 1) + ' / ' + list.length;
        document.getElementById('btn-stage-zoom').hidden = false;
        var key = itemId + ':' + seq + ':' + mode + ':' + currentGalleryIdx + ':' + list.length;
        if (key === currentImageKey && !imgEl.hidden) return;
        currentImageKey = key;
        imgEl.src = list[currentGalleryIdx];
        imgEl.hidden = false;
        placeholder.hidden = true;
        if (lbOpen) syncLightboxImage();
      }
'@

Replace-Once -Path "assets/index.html" -Old @'
        if (!itemId || !seq || count === 0) {
          imgEl.hidden = true; placeholder.hidden = false; nav.hidden = true;
          return;
        }
        prepareGallery(itemId, seq, count);
        var g = galleries[itemId + ':' + seq + ':' + mode];
        var list = g && g.urls.length ? g.urls : (g && g.ready && g.raw ? [g.raw] : []);
        if (!list.length) {
          imgEl.hidden = true; placeholder.hidden = false; nav.hidden = true;
          return;
        }
'@ -New @'
        var zoomBtn = document.getElementById('btn-stage-zoom');
        if (!itemId || !seq || count === 0) {
          imgEl.hidden = true; placeholder.hidden = false; nav.hidden = true; zoomBtn.hidden = true;
          return;
        }
        prepareGallery(itemId, seq, count);
        var g = galleries[itemId + ':' + seq + ':' + mode];
        var list = g && g.urls.length ? g.urls : (g && g.ready && g.raw ? [g.raw] : []);
        if (!list.length) {
          imgEl.hidden = true; placeholder.hidden = false; nav.hidden = true; zoomBtn.hidden = true;
          return;
        }
'@

Replace-Once -Path "assets/index.html" -Old @'
      function switchTab(name) {
        ['sizes', 'prices', 'schedule', 'activity'].forEach(function (k) {
'@ -New @'
      function switchTab(name) {
        ['sizes', 'prices', 'stores', 'schedule', 'activity'].forEach(function (k) {
'@

Replace-Once -Path "assets/index.html" -Old @'
      var lastPricesKey = '';
      var lastLogsKey = '';
'@ -New @'
      var lastPricesKey = '';
      var lastStoresKey = '';
      var lastLogsKey = '';
'@

Replace-Once -Path "assets/index.html" -Old @'
        document.getElementById('tab-btn-sizes').textContent = t('tabSizes');
        document.getElementById('tab-btn-prices').textContent = t('tabPrices');
        document.getElementById('tab-btn-schedule').textContent = t('tabSchedule');
        document.getElementById('tab-btn-activity').textContent = t('tabActivity');
        document.getElementById('sizes-hint').textContent = t('sizesHint');
        document.getElementById('prices-hint').textContent = t('pricesHint');
        document.getElementById('schedule-hint').textContent = t('scheduleHint');
'@ -New @'
        document.getElementById('wl-search-input').placeholder = t('searchPlaceholder');
        document.getElementById('opt-sort-newest').textContent = t('sortNewest');
        document.getElementById('opt-sort-oldest').textContent = t('sortOldest');
        document.getElementById('opt-sort-pasc').textContent = t('sortPriceAsc');
        document.getElementById('opt-sort-pdesc').textContent = t('sortPriceDesc');
        document.getElementById('opt-sort-stock').textContent = t('sortStock');
        document.getElementById('btn-edit-meta').title = t('editMetaTitle');
        document.getElementById('meta-name-input').placeholder = t('customNamePh');
        document.getElementById('meta-tag-input').placeholder = t('groupTagPh');
        document.getElementById('btn-meta-save').textContent = t('save');
        document.getElementById('btn-meta-cancel').textContent = t('cancel');
        document.getElementById('btn-stage-zoom').title = t('zoomTitle');
        document.getElementById('drop-title').textContent = t('dropTitle');
        document.getElementById('drop-sub').textContent = t('dropSub');

        document.getElementById('tab-btn-sizes').textContent = t('tabSizes');
        document.getElementById('tab-btn-prices').textContent = t('tabPrices');
        document.getElementById('tab-btn-stores').textContent = t('tabStores');
        document.getElementById('tab-btn-schedule').textContent = t('tabSchedule');
        document.getElementById('tab-btn-activity').textContent = t('tabActivity');
        document.getElementById('sizes-hint').textContent = t('sizesHint');
        document.getElementById('prices-hint').textContent = t('pricesHint');
        document.getElementById('stores-hint').textContent = t('storesHint');
        document.getElementById('store-loc-input').placeholder = t('storeLocPh');
        document.getElementById('btn-check-stores').textContent = t('storeSearchBtn');
        document.getElementById('schedule-hint').textContent = t('scheduleHint');
'@

Replace-Once -Path "assets/index.html" -Old @'
        document.getElementById('tg-min-t').textContent = t('tgMinT'); document.getElementById('tg-min-d').textContent = t('tgMinD');
        document.getElementById('tg-upd-t').textContent = t('tgUpdT'); document.getElementById('tg-upd-d').textContent = t('tgUpdD');
'@ -New @'
        document.getElementById('tg-dnd-t').textContent = t('tgDndT'); document.getElementById('tg-dnd-d').textContent = t('tgDndD');
        document.getElementById('dnd-lbl-start').textContent = t('dndFrom');
        document.getElementById('dnd-lbl-end').textContent = t('dndUntil');
        document.getElementById('btn-save-dnd').textContent = t('save');
        document.getElementById('tg-start-t').textContent = t('tgStartT'); document.getElementById('tg-start-d').textContent = t('tgStartD');
        document.getElementById('tg-min-t').textContent = t('tgMinT'); document.getElementById('tg-min-d').textContent = t('tgMinD');
        document.getElementById('tg-upd-t').textContent = t('tgUpdT'); document.getElementById('tg-upd-d').textContent = t('tgUpdD');
'@

Replace-Once -Path "assets/index.html" -Old @'
        // Watchlist (rebuild only when content, selection, or language changes)
        var wl = state.watchlist || [];
        var wlKey = curLang + '|' + (state.active_item_id || '') + '|' + wl.map(function (it) {
          return it.id + ':' + it.brand + ':' + it.name + ':' + (it.color_name || '') + ':' + (it.price_formatted || '') + ':' + (it.paused ? 1 : 0) + ':' + (it.purchased ? 1 : 0) + ':' + (it.snoozed_remaining_secs ? 1 : 0);
        }).join('\n');
        if (wlKey !== lastWatchlistKey) {
          lastWatchlistKey = wlKey;
          var wlBox = document.getElementById('watchlist-scroll');
          wlBox.innerHTML = '';
          if (wl.length === 0) {
            var emp = document.createElement('div');
            emp.className = 'empty-list';
            emp.textContent = t('emptyWatchlist');
            wlBox.appendChild(emp);
          } else {
            wl.forEach(function (item) {
              var b = document.createElement('button');
              b.type = 'button';
              b.className = 'watch-item' + (item.id === state.active_item_id ? ' active' : '');
              b.addEventListener('click', function () {
                currentGalleryIdx = 0;
                currentImageKey = '';
                send({ cmd: 'select_product', id: item.id });
              });
              var top = document.createElement('div');
              top.className = 'watch-item-top';
              var br = document.createElement('span');
              br.className = 'watch-brand';
              br.textContent = item.brand;
              top.appendChild(br);
              if (item.purchased || item.paused || item.snoozed_remaining_secs) {
                var fl = document.createElement('span');
                fl.className = 'watch-flag';
                fl.textContent = item.purchased ? t('purchasedTag') : (item.snoozed_remaining_secs ? t('snoozedTag') : t('pausedTag'));
                top.appendChild(fl);
              }
              var nm = document.createElement('div');
              nm.className = 'watch-name';
              nm.textContent = item.name;
              var mt = document.createElement('div');
              mt.className = 'watch-meta tabular';
              var c1 = document.createElement('span'); c1.textContent = item.color_name || '—';
              var c2 = document.createElement('span'); c2.textContent = item.price_formatted || '—';
              mt.appendChild(c1); mt.appendChild(c2);
              b.appendChild(top); b.appendChild(nm); b.appendChild(mt);
              wlBox.appendChild(b);
            });
          }
        }
'@ -New @'
        // Watchlist (sort + search + group filter + pinned items always on top)
        var wl = state.watchlist || [];
        var sortMode = state.watchlist_sort || 'added_desc';
        var sortSel = document.getElementById('wl-sort-select');
        if (sortSel && sortSel.value !== sortMode) sortSel.value = sortMode;

        var tagsSet = [];
        wl.forEach(function (it) {
          var tg = (it.group_tag || '').trim();
          if (tg && tagsSet.indexOf(tg) === -1) tagsSet.push(tg);
        });
        if (wlGroupFilter && tagsSet.indexOf(wlGroupFilter) === -1) wlGroupFilter = '';

        var wlKey = curLang + '|' + sortMode + '|' + wlSearchQuery + '|' + wlGroupFilter + '|' + (state.active_item_id || '') + '|' + wl.map(function (it) {
          return [it.id, it.brand, it.name, it.custom_name || '', it.group_tag || '', it.pinned ? 1 : 0, it.added_at_epoch || 0, it.price_minor || 0, it.in_stock_count || 0, it.color_name || '', it.price_formatted || '', it.paused ? 1 : 0, it.purchased ? 1 : 0, it.snoozed_remaining_secs ? 1 : 0].join(':');
        }).join('\n');
        if (wlKey !== lastWatchlistKey) {
          lastWatchlistKey = wlKey;

          var gfBar = document.getElementById('group-filter-bar');
          gfBar.innerHTML = '';
          if (tagsSet.length > 0) {
            gfBar.hidden = false;
            var allBtn = document.createElement('button');
            allBtn.type = 'button';
            allBtn.className = 'group-chip' + (wlGroupFilter === '' ? ' active' : '');
            allBtn.textContent = t('groupAll');
            allBtn.addEventListener('click', function () {
              wlGroupFilter = '';
              lastWatchlistKey = '';
              if (currentState) renderState(currentState);
            });
            gfBar.appendChild(allBtn);
            tagsSet.forEach(function (tg) {
              var ch = document.createElement('button');
              ch.type = 'button';
              ch.className = 'group-chip' + (wlGroupFilter === tg ? ' active' : '');
              ch.textContent = tg;
              ch.addEventListener('click', function () {
                wlGroupFilter = (wlGroupFilter === tg) ? '' : tg;
                lastWatchlistKey = '';
                if (currentState) renderState(currentState);
              });
              gfBar.appendChild(ch);
            });
          } else {
            gfBar.hidden = true;
          }

          var q = wlSearchQuery.trim().toLowerCase();
          var indexed = wl.map(function (it, idx) { return { item: it, idx: idx }; });
          var filtered = indexed.filter(function (entry) {
            var it = entry.item;
            if (wlGroupFilter && (it.group_tag || '').trim() !== wlGroupFilter) return false;
            if (!q) return true;
            var hay = [it.name, it.original_name, it.custom_name, it.group_tag, it.color_name, it.reference, it.brand].join(' ').toLowerCase();
            return hay.indexOf(q) !== -1;
          });
          filtered.sort(function (a, b) {
            var ia = a.item, ib = b.item;
            if (!!ia.pinned !== !!ib.pinned) return ia.pinned ? -1 : 1;
            if (sortMode === 'price_asc') {
              var pa = (typeof ia.price_minor === 'number' && ia.price_minor > 0) ? ia.price_minor : Number.MAX_SAFE_INTEGER;
              var pb = (typeof ib.price_minor === 'number' && ib.price_minor > 0) ? ib.price_minor : Number.MAX_SAFE_INTEGER;
              if (pa !== pb) return pa - pb;
            } else if (sortMode === 'price_desc') {
              var pa2 = (typeof ia.price_minor === 'number' && ia.price_minor > 0) ? ia.price_minor : -1;
              var pb2 = (typeof ib.price_minor === 'number' && ib.price_minor > 0) ? ib.price_minor : -1;
              if (pa2 !== pb2) return pb2 - pa2;
            } else if (sortMode === 'stock') {
              var sa = ia.in_stock_count || 0;
              var sb = ib.in_stock_count || 0;
              if (sa !== sb) return sb - sa;
            } else if (sortMode === 'added_asc') {
              var ta = ia.added_at_epoch || a.idx;
              var tb = ib.added_at_epoch || b.idx;
              if (ta !== tb) return ta - tb;
              return a.idx - b.idx;
            } else {
              var ta2 = ia.added_at_epoch || a.idx;
              var tb2 = ib.added_at_epoch || b.idx;
              if (ta2 !== tb2) return tb2 - ta2;
              return b.idx - a.idx;
            }
            return a.idx - b.idx;
          });

          var wlBox = document.getElementById('watchlist-scroll');
          wlBox.innerHTML = '';
          if (wl.length === 0) {
            var emp = document.createElement('div');
            emp.className = 'empty-list';
            emp.textContent = t('emptyWatchlist');
            wlBox.appendChild(emp);
          } else if (filtered.length === 0) {
            var nom = document.createElement('div');
            nom.className = 'empty-list';
            nom.textContent = t('noFilterMatch');
            wlBox.appendChild(nom);
          } else {
            filtered.forEach(function (entry) {
              var item = entry.item;
              var b = document.createElement('button');
              b.type = 'button';
              b.className = 'watch-item' + (item.id === state.active_item_id ? ' active' : '');
              b.addEventListener('click', function () {
                currentGalleryIdx = 0;
                currentImageKey = '';
                document.getElementById('meta-edit-box').hidden = true;
                send({ cmd: 'select_product', id: item.id });
              });
              var top = document.createElement('div');
              top.className = 'watch-item-top';
              var leftB = document.createElement('span');
              leftB.className = 'watch-item-badges';
              var br = document.createElement('span');
              br.className = 'watch-brand';
              br.textContent = item.brand;
              leftB.appendChild(br);
              if (item.pinned) {
                var pn = document.createElement('span');
                pn.className = 'watch-pin';
                pn.textContent = '· ' + t('pinnedBadge');
                leftB.appendChild(pn);
              }
              if (item.group_tag) {
                var tg = document.createElement('span');
                tg.className = 'watch-tag';
                tg.textContent = item.group_tag;
                leftB.appendChild(tg);
              }
              top.appendChild(leftB);
              if (item.purchased || item.paused || item.snoozed_remaining_secs) {
                var fl = document.createElement('span');
                fl.className = 'watch-flag';
                fl.textContent = item.purchased ? t('purchasedTag') : (item.snoozed_remaining_secs ? t('snoozedTag') : t('pausedTag'));
                top.appendChild(fl);
              }
              var nm = document.createElement('div');
              nm.className = 'watch-name';
              nm.textContent = item.name;
              var mt = document.createElement('div');
              mt.className = 'watch-meta tabular';
              var c1 = document.createElement('span'); c1.textContent = item.color_name || '—';
              var c2 = document.createElement('span'); c2.textContent = item.price_formatted || '—';
              mt.appendChild(c1); mt.appendChild(c2);
              b.appendChild(top); b.appendChild(nm); b.appendChild(mt);
              wlBox.appendChild(b);
            });
          }
        }
'@

Replace-Once -Path "assets/index.html" -Old @'
        // Active product header
        document.getElementById('product-name').textContent = state.product_name || t('noProduct');
        document.getElementById('product-brand').textContent = state.product_brand || '—';
        document.getElementById('product-ref').textContent = state.product_reference || '—';
        document.getElementById('product-color').textContent = state.product_color || '—';
        document.getElementById('product-price').textContent = state.product_price || '—';

        var activeObj = wl.find(function (x) { return x.id === state.active_item_id; });
        var hasActive = !!activeObj;
        document.getElementById('btn-item-pause').disabled = !hasActive;
        document.getElementById('btn-item-snooze').disabled = !hasActive;
        document.getElementById('btn-item-purchased').disabled = !hasActive || activeObj.purchased;
        document.getElementById('btn-copy-link').disabled = !hasActive;
        document.getElementById('btn-item-remove').disabled = !hasActive;
        document.getElementById('btn-open-external').disabled = !hasActive;
        if (activeObj) {
          document.getElementById('btn-item-pause').textContent = activeObj.paused ? t('resume') : t('pause');
          document.getElementById('btn-item-snooze').textContent = activeObj.snoozed_remaining_secs
            ? t('cancelSnooze') + ' (' + Math.ceil(activeObj.snoozed_remaining_secs / 60) + 'm)'
            : t('snooze30');
        } else {
          document.getElementById('btn-item-pause').textContent = t('pause');
          document.getElementById('btn-item-snooze').textContent = t('snooze30');
        }
'@ -New @'
        // Active product header
        document.getElementById('product-name').textContent = state.product_name || t('noProduct');
        var origEl = document.getElementById('product-orig-name');
        if (state.product_custom_name && state.product_original_name && state.product_custom_name !== state.product_original_name) {
          origEl.textContent = state.product_original_name;
          origEl.hidden = false;
        } else {
          origEl.hidden = true;
        }
        document.getElementById('product-brand').textContent = state.product_brand || '—';
        document.getElementById('product-ref').textContent = state.product_reference || '—';
        document.getElementById('product-color').textContent = state.product_color || '—';
        document.getElementById('product-price').textContent = state.product_price || '—';
        var tagBadge = document.getElementById('product-tag-badge');
        if (state.product_group_tag) {
          tagBadge.textContent = state.product_group_tag;
          tagBadge.hidden = false;
        } else {
          tagBadge.hidden = true;
        }

        var activeObj = wl.find(function (x) { return x.id === state.active_item_id; });
        var hasActive = !!activeObj;
        document.getElementById('btn-edit-meta').disabled = !hasActive;
        if (!hasActive) document.getElementById('meta-edit-box').hidden = true;
        var pinBtn = document.getElementById('btn-item-pin');
        pinBtn.disabled = !hasActive;
        pinBtn.textContent = (activeObj && activeObj.pinned) ? t('unpin') : t('pin');
        pinBtn.classList.toggle('active-pin', !!(activeObj && activeObj.pinned));
        document.getElementById('btn-item-pause').disabled = !hasActive;
        document.getElementById('btn-item-snooze').disabled = !hasActive;
        document.getElementById('btn-item-purchased').disabled = !hasActive || activeObj.purchased;
        document.getElementById('btn-copy-link').disabled = !hasActive;
        document.getElementById('btn-item-remove').disabled = !hasActive;
        document.getElementById('btn-open-external').disabled = !hasActive;
        if (activeObj) {
          document.getElementById('btn-item-pause').textContent = activeObj.paused ? t('resume') : t('pause');
          document.getElementById('btn-item-snooze').textContent = activeObj.snoozed_remaining_secs
            ? t('cancelSnooze') + ' (' + Math.ceil(activeObj.snoozed_remaining_secs / 60) + 'm)'
            : t('snooze30');
        } else {
          document.getElementById('btn-item-pause').textContent = t('pause');
          document.getElementById('btn-item-snooze').textContent = t('snooze30');
        }
'@

Replace-Once -Path "assets/index.html" -Old @'
        // Schedule & Diagnostics
'@ -New @'
        // Physical Stores Tab
        var locInput = document.getElementById('store-loc-input');
        if (document.activeElement !== locInput && !locInput.value && state.store_location) {
          locInput.value = state.store_location;
        }
        var radSel = document.getElementById('store-radius-select');
        if (document.activeElement !== radSel && state.store_radius_km) {
          radSel.value = String(state.store_radius_km);
        }
        document.getElementById('btn-check-stores').disabled = !hasActive || !!state.store_stock_loading;

        var sRes = state.store_stock_result || null;
        var sKey = curLang + '|' + (state.active_item_id || '') + '|' + (state.store_stock_loading ? 1 : 0) + '|' + (state.store_stock_error || '') + '|' + (sRes ? (sRes.checked_at + ':' + sRes.stores.length + ':' + (sRes.notice || '')) : 'none');
        if (sKey !== lastStoresKey) {
          lastStoresKey = sKey;
          var sBox = document.getElementById('stores-results');
          sBox.innerHTML = '';
          if (state.store_stock_loading) {
            var ld = document.createElement('div');
            ld.className = 'empty-box';
            ld.textContent = t('storeSearching');
            sBox.appendChild(ld);
          } else if (state.store_stock_error) {
            var er = document.createElement('div');
            er.className = 'store-notice';
            er.style.color = 'var(--error)';
            er.textContent = state.store_stock_error;
            sBox.appendChild(er);
          } else if (!sRes) {
            var ep = document.createElement('div');
            ep.className = 'empty-box';
            ep.textContent = t('storeEmptyPrompt');
            sBox.appendChild(ep);
          } else {
            var metaLine = document.createElement('p');
            metaLine.className = 'section-hint tabular';
            metaLine.style.marginBottom = '10px';
            metaLine.textContent = t('storeCheckedMeta').replace('{loc}', sRes.location_label).replace('{time}', sRes.checked_at);
            sBox.appendChild(metaLine);
            if (sRes.notice) {
              var nt = document.createElement('div');
              nt.className = 'store-notice';
              nt.textContent = sRes.notice;
              sBox.appendChild(nt);
            }
            if (!sRes.stores || sRes.stores.length === 0) {
              var nr = document.createElement('div');
              nr.className = 'empty-box';
              nr.textContent = t('storeNoResults');
              sBox.appendChild(nr);
            } else {
              var listEl = document.createElement('div');
              listEl.className = 'store-list';
              sRes.stores.forEach(function (st) {
                var card = document.createElement('div');
                card.className = 'store-card';
                var hd = document.createElement('div');
                hd.className = 'store-card-head';
                var nm = document.createElement('span'); nm.className = 'store-name'; nm.textContent = st.name;
                hd.appendChild(nm);
                if (typeof st.distance_km === 'number') {
                  var ds = document.createElement('span'); ds.className = 'store-dist tabular'; ds.textContent = st.distance_km.toFixed(1) + ' km';
                  hd.appendChild(ds);
                }
                card.appendChild(hd);
                var addrText = [st.address, st.city].filter(Boolean).join(' · ');
                if (addrText) {
                  var ad = document.createElement('div'); ad.className = 'store-addr'; ad.textContent = addrText;
                  card.appendChild(ad);
                }
                if (st.size_stocks && st.size_stocks.length > 0) {
                  var srow = document.createElement('div');
                  srow.className = 'store-sizes-row';
                  st.size_stocks.forEach(function (ss) {
                    var pill = document.createElement('span');
                    pill.className = 'size-status ' + (ss.status_key || 'unknown');
                    pill.textContent = ss.size_name + (typeof ss.units === 'number' && ss.units > 0 ? (' · ' + t('storeUnits').replace('{n}', ss.units)) : (' · ' + t('status_' + (ss.status_key || 'unknown'))));
                    srow.appendChild(pill);
                  });
                  card.appendChild(srow);
                }
                var ft = document.createElement('div');
                ft.className = 'store-card-foot';
                var btnRow = document.createElement('div');
                btnRow.style.display = 'flex';
                btnRow.style.gap = '6px';
                if (typeof st.lat === 'number' && typeof st.lng === 'number') {
                  var mb = document.createElement('button');
                  mb.type = 'button';
                  mb.className = 'btn btn-secondary btn-sm';
                  mb.textContent = t('storeOpenMaps');
                  mb.addEventListener('click', function () {
                    send({ cmd: 'open_external_url', url: 'https://www.google.com/maps/search/?api=1&query=' + st.lat + ',' + st.lng });
                  });
                  btnRow.appendChild(mb);
                }
                var zb = document.createElement('button');
                zb.type = 'button';
                zb.className = 'btn btn-ghost btn-sm';
                zb.textContent = t('storeOpenZara');
                zb.addEventListener('click', function () { send({ cmd: 'open_product' }); });
                btnRow.appendChild(zb);
                ft.appendChild(btnRow);
                card.appendChild(ft);
                listEl.appendChild(card);
              });
              sBox.appendChild(listEl);
            }
          }
        }

        // Schedule & Diagnostics
'@

Replace-Once -Path "assets/index.html" -Old @'
        // Footer
        document.getElementById('footer-state').textContent = state.status_label || t('waitingMeta');
'@ -New @'
        // Footer
        var dndFoot = document.getElementById('footer-dnd');
        if (state.dnd_active_now) {
          dndFoot.textContent = t('dndActiveFooter').replace('{s}', state.dnd_start || '01:00').replace('{e}', state.dnd_end || '08:00') + ' ·';
          dndFoot.hidden = false;
        } else {
          dndFoot.hidden = true;
        }
        document.getElementById('footer-state').textContent = state.status_label || t('waitingMeta');
'@

Replace-Once -Path "assets/index.html" -Old @'
        document.getElementById('sw-minimized').classList.toggle('on', !!state.start_minimized);
        document.getElementById('sw-updates').classList.toggle('on', !!state.check_updates);
'@ -New @'
        document.getElementById('sw-dnd').classList.toggle('on', !!state.dnd_enabled);
        document.getElementById('dnd-times-row').hidden = !state.dnd_enabled;
        var dndS = document.getElementById('dnd-start-input');
        if (document.activeElement !== dndS && state.dnd_start) dndS.value = state.dnd_start;
        var dndE = document.getElementById('dnd-end-input');
        if (document.activeElement !== dndE && state.dnd_end) dndE.value = state.dnd_end;
        document.getElementById('sw-startup').classList.toggle('on', !!state.launch_on_startup);
        document.getElementById('sw-minimized').classList.toggle('on', !!state.start_minimized);
        document.getElementById('sw-updates').classList.toggle('on', !!state.check_updates);
'@

Replace-Once -Path "assets/index.html" -Old @'
      // Item actions
      document.getElementById('btn-item-pause').addEventListener('click', function () {
'@ -New @'
      // Watchlist search & sort
      document.getElementById('wl-search-input').addEventListener('input', function () {
        wlSearchQuery = this.value || '';
        lastWatchlistKey = '';
        if (currentState) renderState(currentState);
      });
      document.getElementById('wl-sort-select').addEventListener('change', function () {
        send({ cmd: 'set_watchlist_sort', sort: this.value });
      });

      // Rename / Group tag inline editor
      document.getElementById('btn-edit-meta').addEventListener('click', function () {
        if (!currentState || !currentState.active_item_id) return;
        var box = document.getElementById('meta-edit-box');
        box.hidden = !box.hidden;
        if (!box.hidden) {
          document.getElementById('meta-name-input').value = currentState.product_custom_name || '';
          document.getElementById('meta-tag-input').value = currentState.product_group_tag || '';
          document.getElementById('meta-name-input').focus();
        }
      });
      document.getElementById('btn-meta-cancel').addEventListener('click', function () {
        document.getElementById('meta-edit-box').hidden = true;
      });
      document.getElementById('btn-meta-save').addEventListener('click', function () {
        if (!currentState || !currentState.active_item_id) return;
        send({
          cmd: 'update_item_meta',
          id: currentState.active_item_id,
          custom_name: document.getElementById('meta-name-input').value.trim(),
          group_tag: document.getElementById('meta-tag-input').value.trim()
        });
        document.getElementById('meta-edit-box').hidden = true;
      });
      ['meta-name-input', 'meta-tag-input'].forEach(function (id) {
        document.getElementById(id).addEventListener('keydown', function (e) {
          if (e.key === 'Enter') { e.preventDefault(); document.getElementById('btn-meta-save').click(); }
        });
      });

      // Physical store lookup
      function triggerStoreSearch() {
        var loc = document.getElementById('store-loc-input').value.trim();
        var rad = parseInt(document.getElementById('store-radius-select').value, 10) || 25;
        send({ cmd: 'check_nearby_stores', location: loc, radius_km: rad });
      }
      document.getElementById('btn-check-stores').addEventListener('click', triggerStoreSearch);
      document.getElementById('store-loc-input').addEventListener('keydown', function (e) {
        if (e.key === 'Enter') { e.preventDefault(); triggerStoreSearch(); }
      });
      document.querySelectorAll('[data-quick-city]').forEach(function (btn) {
        btn.addEventListener('click', function () {
          document.getElementById('store-loc-input').value = btn.getAttribute('data-quick-city');
          triggerStoreSearch();
        });
      });

      // Image Zoom Lightbox
      function applyLightboxTransform() {
        var im = document.getElementById('lb-img');
        im.style.transform = 'translate(' + lbPanX + 'px, ' + lbPanY + 'px) scale(' + lbZoom + ')';
        im.classList.toggle('zoomed', lbZoom > 1.01);
        document.getElementById('btn-lb-reset').textContent = Math.round(lbZoom * 100) + '%';
      }
      function setLightboxZoom(next) {
        lbZoom = Math.max(1, Math.min(3.5, Math.round(next * 100) / 100));
        if (lbZoom <= 1.01) { lbPanX = 0; lbPanY = 0; }
        applyLightboxTransform();
      }
      function syncLightboxImage() {
        if (!currentState) return;
        var g = activeGallery(currentState);
        var list = g && g.urls.length ? g.urls : (g && g.ready && g.raw ? [g.raw] : []);
        if (!list.length) { closeLightbox(); return; }
        if (currentGalleryIdx >= list.length) currentGalleryIdx = 0;
        document.getElementById('lb-img').src = list[currentGalleryIdx];
        document.getElementById('lb-title').textContent = currentState.product_name || '—';
        document.getElementById('lb-counter').textContent = (currentGalleryIdx + 1) + ' / ' + list.length;
        document.getElementById('btn-lb-prev').hidden = (list.length <= 1);
        document.getElementById('btn-lb-next').hidden = (list.length <= 1);
      }
      function openLightbox() {
        if (!currentState) return;
        var g = activeGallery(currentState);
        var list = g && g.urls.length ? g.urls : (g && g.ready && g.raw ? [g.raw] : []);
        if (!list.length) return;
        lbOpen = true;
        lbZoom = 1; lbPanX = 0; lbPanY = 0;
        syncLightboxImage();
        applyLightboxTransform();
        document.getElementById('lightbox-overlay').hidden = false;
      }
      function closeLightbox() {
        lbOpen = false;
        lbDragging = false;
        document.getElementById('lightbox-overlay').hidden = true;
      }
      document.getElementById('product-img').addEventListener('click', openLightbox);
      document.getElementById('btn-stage-zoom').addEventListener('click', openLightbox);
      document.getElementById('btn-lb-close').addEventListener('click', closeLightbox);
      document.getElementById('btn-lb-in').addEventListener('click', function () { setLightboxZoom(lbZoom + 0.5); });
      document.getElementById('btn-lb-out').addEventListener('click', function () { setLightboxZoom(lbZoom - 0.5); });
      document.getElementById('btn-lb-reset').addEventListener('click', function () { setLightboxZoom(1); });
      document.getElementById('btn-lb-prev').addEventListener('click', function () { stepGallery(-1); setLightboxZoom(1); syncLightboxImage(); });
      document.getElementById('btn-lb-next').addEventListener('click', function () { stepGallery(1); setLightboxZoom(1); syncLightboxImage(); });
      document.getElementById('lb-stage').addEventListener('click', function (e) {
        if (e.target === this) closeLightbox();
      });
      document.getElementById('lb-stage').addEventListener('wheel', function (e) {
        if (!lbOpen) return;
        e.preventDefault();
        setLightboxZoom(lbZoom + (e.deltaY < 0 ? 0.25 : -0.25));
      }, { passive: false });
      var lbImgEl = document.getElementById('lb-img');
      lbImgEl.addEventListener('mousedown', function (e) {
        lbDragMoved = false;
        if (lbZoom <= 1.01) return;
        lbDragging = true;
        lbStartX = e.clientX; lbStartY = e.clientY;
        lbOrigX = lbPanX; lbOrigY = lbPanY;
        lbImgEl.classList.add('dragging');
      });
      window.addEventListener('mousemove', function (e) {
        if (!lbDragging) return;
        var dx = e.clientX - lbStartX, dy = e.clientY - lbStartY;
        if (Math.abs(dx) > 3 || Math.abs(dy) > 3) lbDragMoved = true;
        lbPanX = lbOrigX + dx; lbPanY = lbOrigY + dy;
        applyLightboxTransform();
      });
      window.addEventListener('mouseup', function () {
        if (!lbDragging) return;
        lbDragging = false;
        lbImgEl.classList.remove('dragging');
      });
      lbImgEl.addEventListener('click', function () {
        if (lbDragMoved) { lbDragMoved = false; return; }
        setLightboxZoom(lbZoom > 1.01 ? 1 : 2);
      });

      // Drag & Drop Zara URL from browser
      function extractUrlFromDrop(dt) {
        if (!dt) return '';
        var uriList = dt.getData('text/uri-list') || '';
        if (uriList) {
          var lines = uriList.split(/\r?\n/).filter(function (l) { return l.trim() && l.trim().charAt(0) !== '#'; });
          if (lines.length) return lines[0].trim();
        }
        var plain = (dt.getData('text/plain') || '').trim();
        if (plain) {
          var m = plain.match(/https:\/\/[^\s"'<>]+/i);
          if (m) return m[0];
        }
        var html = dt.getData('text/html') || '';
        if (html) {
          var hm = html.match(/href=["'](https:\/\/[^"']+)["']/i);
          if (hm) return hm[1];
        }
        return '';
      }
      document.addEventListener('dragstart', function () { internalDrag = true; });
      document.addEventListener('dragend', function () { internalDrag = false; dragDepth = 0; document.getElementById('drop-overlay').hidden = true; });
      window.addEventListener('dragenter', function (e) {
        e.preventDefault();
        if (internalDrag) return;
        dragDepth++;
        document.getElementById('drop-overlay').hidden = false;
      });
      window.addEventListener('dragover', function (e) {
        e.preventDefault();
        if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
      });
      window.addEventListener('dragleave', function () {
        if (internalDrag) return;
        dragDepth = Math.max(0, dragDepth - 1);
        if (dragDepth === 0) document.getElementById('drop-overlay').hidden = true;
      });
      window.addEventListener('drop', function (e) {
        e.preventDefault();
        dragDepth = 0;
        document.getElementById('drop-overlay').hidden = true;
        if (internalDrag) { internalDrag = false; return; }
        var droppedUrl = extractUrlFromDrop(e.dataTransfer);
        if (droppedUrl && isValidInditexUrl(droppedUrl)) {
          currentGalleryIdx = 0; currentImageKey = '';
          send({ cmd: 'add_product', url: droppedUrl });
        } else {
          showToast(t('dropInvalid'));
        }
      });

      // Item actions
      document.getElementById('btn-item-pin').addEventListener('click', function () {
        if (currentState && currentState.active_item_id) send({ cmd: 'toggle_item_pin', id: currentState.active_item_id });
      });
      document.getElementById('btn-item-pause').addEventListener('click', function () {
'@

Replace-Once -Path "assets/index.html" -Old @'
      document.getElementById('tg-minimized').addEventListener('click', function () { send({ cmd: 'toggle_start_minimized' }); });
      document.getElementById('tg-updates').addEventListener('click', function () { send({ cmd: 'toggle_check_updates' }); });
'@ -New @'
      document.getElementById('tg-dnd').addEventListener('click', function () {
        var next = !(currentState && currentState.dnd_enabled);
        send({
          cmd: 'save_dnd',
          enabled: next,
          start: document.getElementById('dnd-start-input').value || '01:00',
          end: document.getElementById('dnd-end-input').value || '08:00'
        });
      });
      document.getElementById('btn-save-dnd').addEventListener('click', function () {
        send({
          cmd: 'save_dnd',
          enabled: true,
          start: document.getElementById('dnd-start-input').value || '01:00',
          end: document.getElementById('dnd-end-input').value || '08:00'
        });
        showToast(t('save'));
      });
      document.getElementById('tg-startup').addEventListener('click', function () { send({ cmd: 'toggle_launch_on_startup' }); });
      document.getElementById('tg-minimized').addEventListener('click', function () { send({ cmd: 'toggle_start_minimized' }); });
      document.getElementById('tg-updates').addEventListener('click', function () { send({ cmd: 'toggle_check_updates' }); });
'@

Replace-Once -Path "assets/index.html" -Old @'
      document.addEventListener('keydown', function (e) {
        if (e.key !== 'Escape') return;
        var sb = document.getElementById('settings-backdrop');
        if (!sb.hidden) { sb.hidden = true; return; }
        var ab = document.getElementById('add-box');
        if (!ab.hidden) { ab.hidden = true; }
      });
'@ -New @'
      document.addEventListener('keydown', function (e) {
        if (lbOpen) {
          if (e.key === 'Escape') { closeLightbox(); return; }
          if (e.key === 'ArrowLeft') { stepGallery(-1); setLightboxZoom(1); syncLightboxImage(); return; }
          if (e.key === 'ArrowRight') { stepGallery(1); setLightboxZoom(1); syncLightboxImage(); return; }
          if (e.key === '+' || e.key === '=') { setLightboxZoom(lbZoom + 0.5); return; }
          if (e.key === '-') { setLightboxZoom(lbZoom - 0.5); return; }
          if (e.key === '0') { setLightboxZoom(1); return; }
        }
        if (e.key !== 'Escape') return;
        var sb = document.getElementById('settings-backdrop');
        if (!sb.hidden) { sb.hidden = true; return; }
        var mb = document.getElementById('meta-edit-box');
        if (!mb.hidden) { mb.hidden = true; return; }
        var ab = document.getElementById('add-box');
        if (!ab.hidden) { ab.hidden = true; }
      });
'@

# 7. README.md
Replace-Once -Path "README.md" -Old @'
<h1 align="center">Zara Stock Checker v1.0.4</h1>
'@ -New @'
<h1 align="center">Zara Stock Checker v1.0.5</h1>
'@

Replace-Once -Path "README.md" -Old @'
- **Smart Item Actions:** Per-item **Pause / Resume**, **Snooze 30m**, **Mark Purchased**, **Copy Link**, and **Remove**.
- **System Tray & Start Minimized:** Closing the window hides it quietly to the Windows system tray so monitoring keeps running in the background.
'@ -New @'
- **Watchlist Organization:** Sort by date, price, or stock status; search & filter by custom group tags; rename items; pin favorites to the top; or drag & drop Zara links straight from your browser.
- **Image Zoom Lightbox:** Click any studio product image to inspect it full-screen with zoom (`1x–3.5x`), drag-to-pan, and keyboard navigation.
- **Smart Item Actions:** Per-item **Pin**, **Rename / Tag**, **Pause / Resume**, **Snooze 30m**, **Mark Purchased**, **Copy Link**, and **Remove**.
- **Do Not Disturb & Windows Startup:** Schedule quiet hours (e.g. `01:00–08:00`) to automatically mute alerts, and optionally launch with Windows via the current user's startup registry.
- **Nearby Physical Store Lookup:** On-demand search for nearby Zara stores by city, district, or coordinates with distance and map links.
- **System Tray & Start Minimized:** Closing the window hides it quietly to the Windows system tray so monitoring keeps running in the background.
'@

Write-Host "`nv1.0.5 guncellemesi uygulandi! Test ve derleme basliyor..." -ForegroundColor Cyan
Stop-Process -Name "zara-stock-checker" -Force -ErrorAction SilentlyContinue
cargo test
cargo run --release
