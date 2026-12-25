## .\src\alerts.rs
```
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(windows)]
use windows_sys::Win32::Foundation::HWND;
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::{Beep, MessageBeep};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, SetForegroundWindow,
    SetWindowPos, ShowWindow, HWND_TOPMOST, MB_ICONASTERISK, MB_ICONEXCLAMATION, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_RESTORE,
};

const POWERSHELL_TOAST_AUMID: &str =
    r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";

/// Builds valid Windows ToastGeneric XML with escaped content and optional silent audio.
pub fn build_toast_xml(title: &str, body: &str, urgent: bool, silent: bool) -> String {
    let title = escape_xml(title);
    let body = escape_xml(body);
    let duration_attr = if urgent { "long" } else { "short" };
    let audio_node = if silent {
        r#"<audio silent="true"/>"#
    } else {
        ""
    };
    format!(
        r#"<toast duration="{duration_attr}"><visual><binding template="ToastGeneric"><text>{title}</text><text>{body}</text></binding></visual>{audio_node}</toast>"#
    )
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `-EncodedCommand`,
/// completely avoiding Windows command-line quote stripping and codepage corruption.
pub fn encode_powershell_command(script: &str) -> String {
    let mut utf16le_bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16le_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64_encode(&utf16le_bytes)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Fires a native Windows toast notification (non-blocking, hidden console).
/// Uses `-EncodedCommand` (UTF-16LE Base64) so XML quotes and Turkish UTF-8 characters
/// are preserved intact without shell parsing issues.
pub fn send_windows_toast(title: &str, body: &str, urgent: bool, silent: bool) {
    let xml = build_toast_xml(title, body, urgent, silent);
    let ps_xml = xml.replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference='Stop';\n\
         [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;\n\
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;\n\
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument;\n\
         $xml.LoadXml('{ps_xml}');\n\
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml);\n\
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{POWERSHELL_TOAST_AUMID}').Show($toast);"
    );
    let encoded = encode_powershell_command(&script);

    std::thread::spawn(move || {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use std::process::Command;

            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-EncodedCommand",
                    &encoded,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
        #[cfg(not(windows))]
        {
            let _ = encoded;
        }
    });
}

fn escape_xml(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Coordinates continuous or one-shot Size M audible alarms so they can be
/// silenced instantaneously from the UI, ESC key, or red-alert dock.
#[derive(Clone, Default)]
pub struct AlarmController {
    active: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl AlarmController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_ringing(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub fn stop(&self) {
        self.active.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn trigger_m_alarm(&self, continuous: bool, muted: bool) {
        if muted {
            self.stop();
            return;
        }

        if !continuous {
            self.stop();
            play_sound_cue(true);
            return;
        }

        let my_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.active.store(true, Ordering::Release);

        let active = Arc::clone(&self.active);
        let generation = Arc::clone(&self.generation);

        std::thread::spawn(move || {
            while active.load(Ordering::Acquire) && generation.load(Ordering::Acquire) == my_gen {
                play_urgent_m_pulse_sync();

                // Repeat roughly every 3.2 seconds, waking quickly when stopped
                for _ in 0..32 {
                    if !active.load(Ordering::Acquire)
                        || generation.load(Ordering::Acquire) != my_gen
                    {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        });
    }
}

fn play_urgent_m_pulse_sync() {
    #[cfg(windows)]
    unsafe {
        let _ = Beep(880, 140);
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = Beep(1175, 140);
        std::thread::sleep(std::time::Duration::from_millis(60));
        let _ = Beep(1397, 220);
        let _ = MessageBeep(MB_ICONEXCLAMATION);
    }
}

/// Plays a crisp audible Windows cue on a background thread so UI never blocks.
pub fn play_sound_cue(urgent_m: bool) {
    std::thread::spawn(move || {
        #[cfg(windows)]
        unsafe {
            if urgent_m {
                play_urgent_m_pulse_sync();
            } else {
                // Subtle single chime for other sizes
                let _ = Beep(660, 120);
                let _ = MessageBeep(MB_ICONASTERISK);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = urgent_m;
        }
    });
}

/// Restores a minimized window BEFORE transitioning to borderless fullscreen,
/// avoiding calling SW_RESTORE after fullscreen has already been applied.
#[cfg(windows)]
pub fn restore_if_minimized(hwnd: isize) {
    unsafe {
        let handle = hwnd as HWND;
        if IsIconic(handle) != 0 {
            let _ = ShowWindow(handle, SW_RESTORE);
        }
    }
}

/// Forces the given HWND to the foreground on Windows (best-effort) when Size M arrives,
/// using AttachThreadInput to bypass Windows foreground-lock restrictions when possible.
#[cfg(windows)]
pub fn force_window_foreground(hwnd: isize) {
    unsafe {
        let handle = hwnd as HWND;
        let fg_hwnd = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg_hwnd.is_null() {
            GetWindowThreadProcessId(fg_hwnd, std::ptr::null_mut())
        } else {
            0
        };

        let attached =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(fg_tid, cur_tid, 1) != 0;

        let _ = SetWindowPos(
            handle,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = BringWindowToTop(handle);
        let _ = SetForegroundWindow(handle);

        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xml_and_strips_control_chars() {
        assert_eq!(
            escape_xml("M & L <Stokta> \"Test\" 'ok'\r\nnext"),
            "M &amp; L &lt;Stokta&gt; &quot;Test&quot; &apos;ok&apos;  next"
        );
    }

    #[test]
    fn builds_valid_toast_xml_with_optional_silence() {
        let normal = build_toast_xml(
            "Zara Stok Uyarısı",
            "L bedeni stokta · ÇİFT TARAFLI",
            false,
            false,
        );
        assert!(normal.contains(r#"duration="short""#));
        assert!(normal.contains(r#"template="ToastGeneric""#));
        assert!(normal.contains("Zara Stok Uyarısı"));
        assert!(!normal.contains("silent=\"true\""));

        let muted = build_toast_xml("M BEDENİ", "Test", true, true);
        assert!(muted.contains(r#"duration="long""#));
        assert!(muted.contains(r#"<audio silent="true"/>"#));
    }

    #[test]
    fn encodes_powershell_utf16le_base64_correctly() {
        // "hi" -> UTF-16LE bytes: [0x68, 0x00, 0x69, 0x00] -> Base64: "aABpAA=="
        assert_eq!(encode_powershell_command("hi"), "aABpAA==");
    }

    #[cfg(windows)]
    #[test]
    fn powershell_encoded_toast_xml_parses_and_creates_winrt_notification() {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let xml = build_toast_xml(
            "Zara Stok Uyarısı",
            "L bedeni stokta · ÇİFT TARAFLI SUNİ KÜRK CEKET & 'Test'",
            false,
            true,
        );
        let ps_xml = xml.replace('\'', "''");
        let script = format!(
            "$ErrorActionPreference='Stop';\n\
             [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null;\n\
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null;\n\
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument;\n\
             $xml.LoadXml('{ps_xml}');\n\
             $toast = [Windows.UI.Notifications.ToastNotification]::new($xml);\n\
             if (-not $toast) {{ throw 'Toast object null' }}"
        );
        let encoded = encode_powershell_command(&script);
        let output = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-EncodedCommand",
                &encoded,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .expect("powershell should execute");

        assert!(
            output.status.success(),
            "EncodedCommand toast XML test failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

```

## .\src\config.rs
```
use crate::monitor::{ALLOWED_INTERVALS, RECOMMENDED_INTERVAL_SECS};
use crate::zara::detect_inditex_brand;
use serde::{Deserialize, Serialize};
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

    pub fn is_snoozed(&self, now_epoch: u64) -> bool {
        self.snoozed_until_epoch
            .map(|until| until > now_epoch)
            .unwrap_or(false)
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
            while self.price_history.len() > MAX_PRICE_HISTORY_LEN {
                self.price_history.remove(0);
            }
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
        self.theme = if self.theme.trim().eq_ignore_ascii_case("obsidian") {
            "obsidian".to_string()
        } else {
            "plum".to_string()
        };
        self.cutout_mode = match self.cutout_mode.trim().to_ascii_lowercase().as_str() {
            "original" => "original".to_string(),
            "balanced" => "balanced".to_string(),
            _ => "strong".to_string(),
        };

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
        let mut seen_ids = Vec::new();
        self.watchlist.retain_mut(|item| {
            item.url = item.url.trim().to_string();
            if !is_valid_zara_url(&item.url) {
                return false;
            }
            if item.id.trim().is_empty() || seen_ids.contains(&item.id) {
                let mut n = 1usize;
                loop {
                    let candidate = format!("item-{n}");
                    if !seen_ids.contains(&candidate) {
                        item.id = candidate;
                        break;
                    }
                    n += 1;
                }
            }
            seen_ids.push(item.id.clone());
            item.brand = detect_inditex_brand(&item.url)
                .unwrap_or("Zara")
                .to_string();
            item.target_sizes = normalize_target_sizes(&item.target_sizes);
            while item.price_history.len() > MAX_PRICE_HISTORY_LEN {
                item.price_history.remove(0);
            }
            true
        });

        if let Some(ref active) = self.active_item_id {
            if !self.watchlist.iter().any(|w| &w.id == active) {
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
        let Some(path) = config_path() else {
            return Err("LOCALAPPDATA directory not found".to_string());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let mut normalized = self.clone();
        normalized.normalize();

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create config directory: {e}"))?;
        }

        let json = serde_json::to_string_pretty(&normalized)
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
}

```

## .\src\lib.rs
```
pub mod alerts;
pub mod config;
pub mod monitor;
pub mod notify_remote;
pub mod power;
pub mod zara;

```

## .\src\main.rs
```
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tao::dpi::LogicalSize;
use tao::event::{ElementState, Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::keyboard::KeyCode;
use tao::window::{Fullscreen, Icon, UserAttentionType, Window, WindowBuilder};
use tokio::sync::{oneshot, Notify};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon as TrayIconImg, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use wry::{WebContext, WebView, WebViewBuilder};

#[cfg(windows)]
use tao::platform::windows::WindowExtWindows;

use zara_stock_checker::alerts::{self, AlarmController};
use zara_stock_checker::config::{
    app_data_dir, is_valid_zara_url, normalize_language, normalize_target_sizes, AppConfig,
    PricePoint, WatchedItem,
};
use zara_stock_checker::monitor::{compute_next_delay_secs, StockTracker, ALLOWED_INTERVALS};
use zara_stock_checker::notify_remote::{
    is_valid_webhook_url, normalize_ntfy_topic, send_remote_notification_localized,
};
use zara_stock_checker::power;
use zara_stock_checker::zara::{
    build_ajax_url, detect_inditex_brand, extract_v1_param, parse_product_json, ColorVariant,
    ProductSnapshot, SizeInfo, ZaraClient,
};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_LOGO_PNG: &[u8] = include_bytes!("../assets/app-logo.png");
const APP_LOGO_MONO_PNG: &[u8] = include_bytes!("../assets/app-logo-mono.png");
const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../assets/app-logo-64.rgba");
const DEFAULT_GITHUB_REPO: &str = "rradaa/Zara-Stock-Checker";
const MANUAL_CHECK_COOLDOWN_SECS: u64 = 5;
const WEBVIEW_FALLBACK_TIMEOUT_SECS: u64 = 18;
const WATCHDOG_ERROR_THRESHOLD: u32 = 4;
const MAX_CACHED_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_GALLERY_CACHE_PER_ITEM: usize = 6;

const FALLBACK_INIT_SCRIPT: &str = r#"
(function() {
  var posted = false;
  function tryExtractAndPost() {
    if (posted) return true;
    try {
      var body = document.body;
      if (!body) return false;
      var text = (body.innerText || body.textContent || "").trim();
      if (!text) return false;
      if (text.indexOf('"product"') !== -1 && (text.charAt(0) === '{' || text.indexOf('{"product"') !== -1)) {
        if (window.ipc && typeof window.ipc.postMessage === 'function') {
          posted = true;
          window.ipc.postMessage(JSON.stringify({ url: String(window.location.href || ''), body: text }));
          return true;
        }
      }
    } catch (_) {}
    return false;
  }

  function scheduleCheck() {
    if (tryExtractAndPost()) return;
    [1000, 2500, 4800].forEach(function(delay) {
      setTimeout(tryExtractAndPost, delay);
    });
  }

  if (document.readyState === 'complete' || document.readyState === 'interactive') {
    setTimeout(scheduleCheck, 300);
  } else {
    document.addEventListener('DOMContentLoaded', function() {
      setTimeout(scheduleCheck, 300);
    });
    window.addEventListener('load', function() {
      setTimeout(scheduleCheck, 400);
    });
  }
})();
"#;

#[derive(Debug, Clone)]
struct CachedProductImage {
    bytes: Arc<Vec<u8>>,
    content_type: String,
}

type ImageCacheMap = Arc<RwLock<HashMap<String, Vec<CachedProductImage>>>>;

fn read_image_cache(cache: &ImageCacheMap) -> RwLockReadGuard<'_, HashMap<String, Vec<CachedProductImage>>> {
    cache.read().unwrap_or_else(|p| p.into_inner())
}

fn write_image_cache(cache: &ImageCacheMap) -> RwLockWriteGuard<'_, HashMap<String, Vec<CachedProductImage>>> {
    cache.write().unwrap_or_else(|p| p.into_inner())
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn tr<'a>(lang: &str, turkish: &'a str, english: &'a str) -> &'a str {
    if lang == "tr" {
        turkish
    } else {
        english
    }
}

fn is_allowed_inditex_image_url(raw: &str) -> bool {
    url::Url::parse(raw.trim())
        .ok()
        .map(|u| {
            u.scheme() == "https"
                && u.host_str()
                    .map(|h| {
                        let h = h.to_ascii_lowercase();
                        h.ends_with(".zara.net")
                            || h.ends_with(".pullandbear.net")
                            || h.ends_with(".bershka.net")
                            || h.ends_with(".stradivarius.net")
                            || h.ends_with(".oysho.net")
                            || h.ends_with(".massimodutti.net")
                            || h.ends_with(".inditex.com")
                    })
                    .unwrap_or(false)
        })
        .unwrap_or(false)
}

fn shared_image_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(12))
                .connect_timeout(Duration::from_secs(6))
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/131.0.0.0 Safari/537.36")
                .build()
                .ok()
        })
        .as_ref()
}

async fn download_product_image(url: &str) -> Option<(Vec<u8>, String)> {
    if !is_allowed_inditex_image_url(url) {
        return None;
    }
    let client = shared_image_client()?;
    let resp = client
        .get(url)
        .header(reqwest::header::REFERER, "https://www.zara.com/")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .split(';')
        .next()
        .unwrap_or("image/jpeg")
        .trim()
        .to_string();
    if !content_type.starts_with("image/") {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    if bytes.is_empty() || bytes.len() > MAX_CACHED_IMAGE_BYTES {
        return None;
    }
    Some((bytes.to_vec(), content_type))
}

fn parse_query_param(query: &str, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

fn lock_state(state: &Mutex<SharedAppState>) -> MutexGuard<'_, SharedAppState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn webview_data_dir(subdir: &str) -> Option<PathBuf> {
    app_data_dir().map(|base| base.join(subdir))
}

fn deactivate_red_screen(window: &Window) {
    window.set_fullscreen(None);
    window.set_always_on_top(false);
    window.request_user_attention(None);
}

#[cfg(windows)]
struct SingleInstanceGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    fn acquire(lang: &str) -> Option<Self> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS,
        };
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND,
        };

        let name: Vec<u16> = OsStr::new("Local\\ZaraStockChecker_SingleInstance_v1")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            SetLastError(0);
            CreateMutexW(std::ptr::null(), 0, name.as_ptr())
        };
        if handle.is_null() {
            return Some(Self { handle });
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            let title: Vec<u16> = OsStr::new("Zara Stock Checker")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let body = if lang == "tr" {
                "Zara Stock Checker zaten arka planda çalışıyor.\n\nSağ alttaki sistem tepsisi simgesine tıklayarak uygulamayı açabilirsiniz."
            } else {
                "Zara Stock Checker is already running in the background.\n\nClick the system tray icon to open it."
            };
            let msg: Vec<u16> = OsStr::new(body)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    msg.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
                );
            }
            return None;
        }
        Some(Self { handle })
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

struct ConfigWriterSlot {
    pending: Mutex<Option<AppConfig>>,
    cv: Condvar,
    io_lock: Mutex<()>,
}

fn config_writer_slot() -> &'static Arc<ConfigWriterSlot> {
    static SLOT: OnceLock<Arc<ConfigWriterSlot>> = OnceLock::new();
    SLOT.get_or_init(|| {
        let shared = Arc::new(ConfigWriterSlot {
            pending: Mutex::new(None),
            cv: Condvar::new(),
            io_lock: Mutex::new(()),
        });
        let worker = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("config-writer".to_string())
            .spawn(move || {
                let mut guard = worker.pending.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    while guard.is_none() {
                        guard = worker.cv.wait(guard).unwrap_or_else(|p| p.into_inner());
                    }
                    let cfg = guard.take();
                    drop(guard);
                    if let Some(c) = cfg {
                        let _io = worker.io_lock.lock().unwrap_or_else(|p| p.into_inner());
                        let _ = c.save();
                    }
                    guard = worker.pending.lock().unwrap_or_else(|p| p.into_inner());
                }
            });
        shared
    })
}

fn persist_config_snapshot(state: &SharedAppState) {
    let slot = config_writer_slot();
    let mut guard = slot.pending.lock().unwrap_or_else(|p| p.into_inner());
    *guard = Some(state.config.clone());
    slot.cv.notify_one();
}

fn flush_config_now(cfg: &AppConfig) {
    let slot = config_writer_slot();
    {
        let mut guard = slot.pending.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }
    let _io = slot.io_lock.lock().unwrap_or_else(|p| p.into_inner());
    let _ = cfg.save();
}

fn is_same_product_variant(a: &str, b: &str) -> bool {
    if a.trim() == b.trim() {
        return true;
    }
    let (Ok(ua), Ok(ub)) = (url::Url::parse(a.trim()), url::Url::parse(b.trim())) else {
        return false;
    };
    ua.host_str().map(|h| h.to_ascii_lowercase())
        == ub.host_str().map(|h| h.to_ascii_lowercase())
        && ua.path() == ub.path()
        && extract_v1_param(a) == extract_v1_param(b)
}

fn is_newer_version(latest_tag: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split('.')
            .take(3)
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    };
    parse(latest_tag) > parse(current)
}

async fn check_github_update(repo: &str) -> Option<(String, String, Option<String>)> {
    let repo = repo.trim().trim_matches('/');
    if repo.is_empty() || !repo.contains('/') || repo.contains(' ') {
        return None;
    }
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let client = shared_image_client()?;
    let resp = client
        .get(url)
        .header(reqwest::header::USER_AGENT, "zara-stock-checker-updater")
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val: serde_json::Value = resp.json().await.ok()?;
    let tag = val.get("tag_name")?.as_str()?.to_string();
    let html_url = val
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let asset_url = val
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|item| {
                let name = item.get("name")?.as_str()?;
                if name.to_ascii_lowercase().ends_with(".exe") {
                    item.get("browser_download_url")
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string())
                } else {
                    None
                }
            })
        });
    if is_newer_version(&tag, APP_VERSION) {
        Some((tag, html_url, asset_url))
    } else {
        None
    }
}

async fn download_and_install_update(
    asset_url: String,
    state: Arc<Mutex<SharedAppState>>,
) -> Result<(), String> {
    let allowed_host = url::Url::parse(&asset_url)
        .ok()
        .map(|u| {
            u.scheme() == "https"
                && u.host_str()
                    .map(|h| {
                        let h = h.to_ascii_lowercase();
                        h == "github.com"
                            || h.ends_with(".github.com")
                            || h == "githubusercontent.com"
                            || h.ends_with(".githubusercontent.com")
                    })
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    if !allowed_host {
        return Err("Invalid update download host".to_string());
    }

    let client = shared_image_client().ok_or_else(|| "HTTP client unavailable".to_string())?;
    let resp = client
        .get(&asset_url)
        .header(reqwest::header::USER_AGENT, "zara-stock-checker-updater")
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Read failed: {e}"))?;
    if bytes.len() < 100_000 {
        return Err("Downloaded file is unexpectedly small".to_string());
    }
    let current_exe = std::env::current_exe().map_err(|e| format!("Exe path error: {e}"))?;
    let temp_dir = std::env::temp_dir();
    let temp_exe = temp_dir.join("zara-stock-checker-update.exe");
    std::fs::write(&temp_exe, &bytes).map_err(|e| format!("Write failed: {e}"))?;

    // Guarantee all user links, price history, and settings are saved before replacing executable.
    let cfg_snap = lock_state(&state).config.clone();
    flush_config_now(&cfg_snap);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let bat_path = temp_dir.join("zara-stock-checker-apply-update.bat");
        let cur_str = current_exe.to_string_lossy().replace('"', "");
        let cur_dir = current_exe
            .parent()
            .map(|p| p.to_string_lossy().replace('"', ""))
            .unwrap_or_default();
        let tmp_str = temp_exe.to_string_lossy().replace('"', "");
        let bat_content = format!(
            "@echo off\r\n\
            setlocal\r\n\
            timeout /t 2 /nobreak > nul\r\n\
            for /l %%i in (1,1,20) do (\r\n\
                move /y \"{tmp_str}\" \"{cur_str}\" > nul 2>&1 && goto :done\r\n\
                timeout /t 1 /nobreak > nul\r\n\
            )\r\n\
            :done\r\n\
            start \"\" /D \"{cur_dir}\" \"{cur_str}\"\r\n\
            del \"%~f0\" > nul 2>&1\r\n"
        );
        std::fs::write(&bat_path, bat_content).map_err(|e| format!("Script write failed: {e}"))?;
        std::process::Command::new("cmd")
            .args(["/C", &bat_path.to_string_lossy()])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Updater launch failed: {e}"))?;
        std::process::exit(0);
    }

    #[cfg(not(windows))]
    {
        let _ = current_exe;
        Err("Auto-install is only supported on Windows".to_string())
    }
}

#[derive(Deserialize)]
struct FallbackIpcMessage {
    url: String,
    body: String,
}

struct FallbackPending {
    expected_path: String,
    tx: oneshot::Sender<Result<String, String>>,
}

#[derive(Debug)]
enum UserEvent {
    SyncUi,
    RevealInitialWindow,
    ShowMainWindow,
    ActivateRedScreen,
    DeactivateRedScreen,
    OpenUrl {
        url: String,
        deactivate_red: bool,
    },
    NotifyStandardAttention,
    ApplySleepPrevention(bool),
    TrayTogglePauseAll,
    TrayCheckNow,
    QuitApp,
    ClearFallbackPage,
    ResetFallbackBrowser,
    FetchViaWebView {
        ajax_url: String,
        resp_tx: oneshot::Sender<Result<String, String>>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum IpcCommand {
    Ready,
    TogglePause,
    CheckNow,
    SetInterval {
        seconds: u64,
    },
    ToggleSound,
    TogglePreventSleep,
    ToggleAutoOpenOnTarget,
    ToggleAutoPauseOnTarget,
    ToggleNotifyPriceDrop,
    ToggleStartMinimized,
    ToggleCheckUpdates,
    CheckUpdatesNow,
    InstallUpdate,
    ToggleContinuousAlarm,
    ToggleNotifyOtherSizes,
    ToggleFullscreenRedAlert,
    MuteActiveAlarm,
    SetLanguage {
        language: String,
    },
    SetTheme {
        theme: String,
    },
    SetCutoutMode {
        mode: String,
    },
    ToggleTargetSize {
        size: String,
    },
    SetTargetSizes {
        sizes: Vec<String>,
    },
    CompleteOnboarding,
    ResetOnboarding,
    SetProductUrl {
        url: String,
    },
    AddProduct {
        url: String,
    },
    SelectProduct {
        id: String,
    },
    RemoveProduct {
        id: String,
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
    SaveRemoteNotify {
        ntfy_topic: String,
        webhook_url: String,
        github_repo: Option<String>,
    },
    TestRemoteNotify,
    OpenProduct,
    OpenExternalUrl {
        url: String,
    },
    DismissRedAlert,
    TestTargetAlert,
    TestOtherAlert,
}

#[derive(Debug, Clone, Serialize)]
struct LogEntry {
    time: String,
    message: String,
    level: String,
}

#[derive(Debug, Clone, Serialize)]
struct ToastPayload {
    id: u64,
    message: String,
}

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
    target_sizes: Vec<String>,
    alert_sizes: Vec<String>,
    alert_product_name: String,
    alert_product_meta: String,
    alert_product_url: String,
    alert_item_id: Option<String>,
    image_count: usize,
    image_proxy_seq: u64,
    image_urls: Vec<String>,
    base_interval_secs: u64,
    next_check_in_secs: Option<u64>,
    last_check_time: Option<String>,
    checks_total: u64,
    checks_ok: u64,
    checks_failed: u64,
    last_latency_ms: Option<u64>,
    sizes: Vec<SizeInfo>,
    logs: Vec<LogEntry>,
    toast: Option<ToastPayload>,
    red_alert_active: bool,
}

struct SharedAppState {
    config: AppConfig,
    global_paused: bool,
    is_checking: bool,
    consecutive_errors: u32,
    watchdog_alerted: bool,
    engine_key: String,
    next_check_at: Option<Instant>,
    last_manual_check_at: Option<Instant>,
    last_check_time: Option<String>,
    checks_total: u64,
    checks_ok: u64,
    checks_failed: u64,
    last_latency_ms: Option<u64>,
    snapshots: HashMap<String, ProductSnapshot>,
    image_count_by_item: HashMap<String, usize>,
    attempted_image_urls: HashMap<String, Vec<String>>,
    image_seq_by_item: HashMap<String, u64>,
    image_seq_counter: u64,
    update_available: Option<(String, String, Option<String>)>,
    update_installing: bool,
    logs: VecDeque<LogEntry>,
    toast_seq: u64,
    last_toast: Option<ToastPayload>,
    red_alert_active: bool,
    alert_sizes: Vec<String>,
    alert_item_id: Option<String>,
    priority_item_id: Option<String>,
    alarm: AlarmController,
}

impl SharedAppState {
    fn new(config: AppConfig, alarm: AlarmController) -> Self {
        let has_items = !config.watchlist.is_empty();
        let lang = config.language.clone();
        let mut logs = VecDeque::with_capacity(12);
        logs.push_front(LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            message: if has_items {
                tr(
                    &lang,
                    "Takip başlatıldı · İlk kontrol yapılıyor",
                    "Monitoring started · Running first check",
                )
                .to_string()
            } else {
                tr(
                    &lang,
                    "Başlamak için bir Zara ürün bağlantısı ekleyin",
                    "Add a Zara product link to start",
                )
                .to_string()
            },
            level: "info".to_string(),
        });
        Self {
            config,
            global_paused: false,
            is_checking: false,
            consecutive_errors: 0,
            watchdog_alerted: false,
            engine_key: "direct".to_string(),
            next_check_at: None,
            last_manual_check_at: None,
            last_check_time: None,
            checks_total: 0,
            checks_ok: 0,
            checks_failed: 0,
            last_latency_ms: None,
            snapshots: HashMap::new(),
            image_count_by_item: HashMap::new(),
            attempted_image_urls: HashMap::new(),
            image_seq_by_item: HashMap::new(),
            image_seq_counter: 0,
            update_available: None,
            update_installing: false,
            logs,
            toast_seq: 0,
            last_toast: None,
            red_alert_active: false,
            alert_sizes: Vec::new(),
            alert_item_id: None,
            priority_item_id: None,
            alarm,
        }
    }

    fn lang(&self) -> &str {
        &self.config.language
    }

    fn has_active_runnable_items(&self) -> bool {
        let now = now_epoch_secs();
        !self.global_paused
            && self
                .config
                .watchlist
                .iter()
                .any(|w| !w.paused && !w.purchased && !w.is_snoozed(now))
    }

    fn next_item_id(&self) -> String {
        self.config.next_unique_item_id()
    }

    fn push_log(&mut self, message: impl Into<String>, level: &str) {
        self.logs.push_front(LogEntry {
            time: Local::now().format("%H:%M:%S").to_string(),
            message: message.into(),
            level: level.to_string(),
        });
        while self.logs.len() > 20 {
            self.logs.pop_back();
        }
    }

    fn set_toast(&mut self, message: impl Into<String>) {
        self.toast_seq += 1;
        self.last_toast = Some(ToastPayload {
            id: self.toast_seq,
            message: message.into(),
        });
    }

    fn to_ui_payload(&self) -> UiStatePayload {
        let lang = self.lang();
        let now = now_epoch_secs();

        let watchlist: Vec<WatchlistItemUi> = self
            .config
            .watchlist
            .iter()
            .map(|item| {
                let snap = self.snapshots.get(&item.id);
                let cached_count = self
                    .image_count_by_item
                    .get(&item.id)
                    .copied()
                    .unwrap_or(0);
                let img_count = if cached_count > 0 {
                    cached_count
                } else {
                    snap.map(|s| s.image_urls.len()).unwrap_or(0)
                };
                let snoozed_remaining_secs = item
                    .snoozed_until_epoch
                    .and_then(|u| (u > now).then_some(u - now));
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
                    target_sizes: item.target_sizes.clone(),
                    paused: item.paused,
                    purchased: item.purchased,
                    snoozed_remaining_secs,
                    image_count: img_count,
                    image_proxy_seq: self.image_seq_by_item.get(&item.id).copied().unwrap_or(0),
                    in_stock_count: snap
                        .map(|s| s.sizes.iter().filter(|sz| sz.is_available).count())
                        .unwrap_or(0),
                }
            })
            .collect();

        let active_item = self.config.active_item();
        let active_snap = active_item.and_then(|a| self.snapshots.get(&a.id));

        let status_label = if self.config.watchlist.is_empty() {
            tr(lang, "Beklemede", "Idle").to_string()
        } else if self.global_paused {
            tr(lang, "Duraklatıldı", "Paused").to_string()
        } else if self.is_checking {
            tr(lang, "Kontrol ediliyor", "Checking").to_string()
        } else if self.consecutive_errors > 0 {
            tr(lang, "Yeniden deneniyor", "Retrying").to_string()
        } else {
            tr(lang, "Aktif", "Watching").to_string()
        };

        let next_check_in_secs = if !self.has_active_runnable_items() {
            None
        } else {
            self.next_check_at
                .map(|t| t.saturating_duration_since(Instant::now()).as_secs())
        };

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

        let alert_item = self
            .alert_item_id
            .as_deref()
            .and_then(|id| self.config.watchlist.iter().find(|w| w.id == id))
            .or(active_item);
        let alert_snap = alert_item.and_then(|a| self.snapshots.get(&a.id));

        UiStatePayload {
            app_version: APP_VERSION.to_string(),
            update_available_tag: self.update_available.as_ref().map(|(t, _, _)| t.clone()),
            update_available_url: self.update_available.as_ref().map(|(_, u, _)| u.clone()),
            update_download_url: self.update_available.as_ref().and_then(|(_, _, d)| d.clone()),
            update_installing: self.update_installing,
            language: lang.to_string(),
            theme: if self.config.theme == "obsidian" {
                "obsidian".to_string()
            } else {
                "plum".to_string()
            },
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
            product_color,
            color_variants: active_snap
                .map(|s| s.color_variants.clone())
                .unwrap_or_default(),
            product_price,
            target_sizes,
            alert_sizes: if !self.alert_sizes.is_empty() {
                self.alert_sizes.clone()
            } else {
                vec!["M".to_string()]
            },
            alert_product_name: alert_snap
                .map(|s| s.name.clone())
                .unwrap_or_else(|| product_name.clone()),
            alert_product_meta: alert_snap
                .map(|s| {
                    format!(
                        "{} · {} · {}",
                        s.display_reference, s.color_name, s.price_formatted
                    )
                })
                .unwrap_or_default(),
            alert_product_url: alert_item
                .map(|a| a.url.clone())
                .unwrap_or_default(),
            alert_item_id: self.alert_item_id.clone(),
            image_count,
            image_proxy_seq,
            image_urls,
            base_interval_secs: self.config.base_interval_secs,
            next_check_in_secs,
            last_check_time: self.last_check_time.clone(),
            checks_total: self.checks_total,
            checks_ok: self.checks_ok,
            checks_failed: self.checks_failed,
            last_latency_ms: self.last_latency_ms,
            sizes,
            logs: self.logs.iter().cloned().collect(),
            toast: self.last_toast.clone(),
            red_alert_active: self.red_alert_active,
        }
    }
}

fn spawn_remote_notify_task(
    rt_handle: &tokio::runtime::Handle,
    ntfy_topic: String,
    webhook_url: String,
    title: String,
    message: String,
    urgent: bool,
    product_url: String,
    lang: String,
) {
    if ntfy_topic.trim().is_empty() && webhook_url.trim().is_empty() {
        return;
    }
    rt_handle.spawn(async move {
        let _ = send_remote_notification_localized(
            &ntfy_topic,
            &webhook_url,
            &title,
            &message,
            urgent,
            &product_url,
            &lang,
        )
        .await;
    });
}

fn compute_per_step_delay_secs(state: &SharedAppState, base_secs: u64, errors: u32) -> u64 {
    let delay = compute_next_delay_secs(base_secs, errors);
    if errors > 0 {
        return delay;
    }
    let now = now_epoch_secs();
    let divisor = state
        .config
        .watchlist
        .iter()
        .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now))
        .count()
        .max(1) as u64;
    (delay / divisor).max(15)
}

fn spawn_polling_runtime(
    state: Arc<Mutex<SharedAppState>>,
    image_cache: ImageCacheMap,
    proxy: EventLoopProxy<UserEvent>,
    wake_notify: Arc<Notify>,
) -> tokio::runtime::Handle {
    let (handle_tx, handle_rx) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("Tokio runtime failed to initialize");

        let _ = handle_tx.send(rt.handle().clone());
        let rt_handle = rt.handle().clone();

        rt.block_on(async move {
            let mut client = match ZaraClient::new() {
                Ok(c) => c,
                Err(e) => {
                    let mut s = lock_state(&state);
                    s.push_log(format!("HTTP init error: {e}"), "error");
                    let _ = proxy.send_event(UserEvent::SyncUi);
                    return;
                }
            };

            let mut trackers: HashMap<String, StockTracker> = HashMap::new();
            let mut round_robin_idx: usize = 0;

            // Automatic GitHub update check on startup
            {
                let (should_check, repo) = {
                    let s = lock_state(&state);
                    let custom_repo = s.config.github_repo.trim().to_string();
                    let target_repo = if custom_repo.is_empty() {
                        DEFAULT_GITHUB_REPO.to_string()
                    } else {
                        custom_repo
                    };
                    (s.config.check_updates, target_repo)
                };
                if should_check {
                    let u_state = Arc::clone(&state);
                    let u_proxy = proxy.clone();
                    tokio::spawn(async move {
                        if let Some((tag, url, asset_url)) = check_github_update(&repo).await {
                            lock_state(&u_state).update_available = Some((tag, url, asset_url));
                            let _ = u_proxy.send_event(UserEvent::SyncUi);
                        }
                    });
                }
            }

            // 1-second UI countdown & snooze-expiry ticker
            let tick_state = Arc::clone(&state);
            let tick_proxy = proxy.clone();
            let tick_wake = Arc::clone(&wake_notify);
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

            loop {
                // Wait until there is a runnable item and the countdown reaches zero
                let target_item = loop {
                    let now = now_epoch_secs();
                    let (runnable, wait_dur, priority_id) = {
                        let mut s = lock_state(&state);
                        let items: Vec<(String, String, Vec<String>)> = if s.global_paused {
                            Vec::new()
                        } else {
                            s.config
                                .watchlist
                                .iter()
                                .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now))
                                .map(|w| (w.id.clone(), w.url.clone(), w.target_sizes.clone()))
                                .collect()
                        };
                        let wait = match s.next_check_at {
                            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                            None => Duration::ZERO,
                        };
                        let prio = if wait.is_zero() && !items.is_empty() {
                            s.priority_item_id.take()
                        } else {
                            None
                        };
                        (items, wait, prio)
                    };

                    if runnable.is_empty() {
                        wake_notify.notified().await;
                        continue;
                    }
                    if wait_dur.is_zero() {
                        if let Some(pid) = priority_id {
                            if let Some(pos) = runnable.iter().position(|(id, _, _)| id == &pid) {
                                round_robin_idx = pos.wrapping_add(1);
                                break runnable[pos].clone();
                            }
                        }
                        let idx = round_robin_idx % runnable.len();
                        round_robin_idx = round_robin_idx.wrapping_add(1);
                        break runnable[idx].clone();
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(wait_dur) => {}
                        _ = wake_notify.notified() => {}
                    }
                };

                {
                    let s = lock_state(&state);
                    let existing_ids: HashSet<&str> =
                        s.config.watchlist.iter().map(|w| w.id.as_str()).collect();
                    trackers.retain(|id, _| existing_ids.contains(id.as_str()));
                }

                let (item_id, product_url, _) = target_item;

                {
                    let mut s = lock_state(&state);
                    s.is_checking = true;
                    s.next_check_at = None;
                }
                let _ = proxy.send_event(UserEvent::SyncUi);

                let fetch_started = Instant::now();
                let mut used_fallback = false;
                let fetch_result = match client.fetch_product(&product_url).await {
                    Ok(snap) => Ok(snap),
                    Err(err) => {
                        let prev_errors = lock_state(&state).consecutive_errors;
                        if prev_errors >= 1 && err.should_backoff() {
                            if let Ok(ajax_url) = build_ajax_url(&product_url, Some(now_epoch_secs()))
                            {
                                let (resp_tx, resp_rx) = oneshot::channel();
                                if proxy
                                    .send_event(UserEvent::FetchViaWebView {
                                        ajax_url: ajax_url.to_string(),
                                        resp_tx,
                                    })
                                    .is_ok()
                                {
                                    match tokio::time::timeout(
                                        Duration::from_secs(WEBVIEW_FALLBACK_TIMEOUT_SECS),
                                        resp_rx,
                                    )
                                    .await
                                    {
                                        Ok(Ok(Ok(raw_json))) => {
                                            match parse_product_json(&raw_json, &product_url) {
                                                Ok(snap) => {
                                                    used_fallback = true;
                                                    Ok(snap)
                                                }
                                                Err(_) => Err(err),
                                            }
                                        }
                                        _ => Err(err),
                                    }
                                } else {
                                    Err(err)
                                }
                            } else {
                                Err(err)
                            }
                        } else {
                            Err(err)
                        }
                    }
                };
                let latency_ms = fetch_started.elapsed().as_millis() as u64;

                match fetch_result {
                    Ok(snapshot) => {
                        let item_status = {
                            let mut s = lock_state(&state);
                            let found = s
                                .config
                                .watchlist
                                .iter()
                                .find(|w| w.id == item_id && w.url == product_url)
                                .map(|w| (!w.paused && !w.purchased, w.target_sizes.clone()));
                            if found.is_none() {
                                s.is_checking = false;
                                s.checks_total = s.checks_total.saturating_add(1);
                                s.last_latency_ms = Some(latency_ms);
                                if s.has_active_runnable_items() {
                                    let per_step = compute_per_step_delay_secs(
                                        &s,
                                        s.config.base_interval_secs,
                                        0,
                                    );
                                    s.next_check_at =
                                        Some(Instant::now() + Duration::from_secs(per_step));
                                }
                            }
                            found
                        };
                        let Some((is_item_active, live_target_sizes)) = item_status else {
                            let _ = proxy.send_event(UserEvent::SyncUi);
                            continue;
                        };

                        let diff = if is_item_active {
                            let tracker = trackers.entry(item_id.clone()).or_default();
                            Some(tracker.evaluate(&snapshot.sizes, &live_target_sizes))
                        } else {
                            None
                        };

                        let urls_to_cache: Vec<String> = snapshot
                            .image_urls
                            .iter()
                            .take(MAX_GALLERY_CACHE_PER_ITEM)
                            .cloned()
                            .collect();

                        // Cache all plain product images concurrently in background
                        if !urls_to_cache.is_empty() {
                            let should_download = {
                                let mut s = lock_state(&state);
                                let already_attempted = s
                                    .attempted_image_urls
                                    .get(&item_id)
                                    .map(|prev| prev == &urls_to_cache)
                                    .unwrap_or(false);
                                if !already_attempted {
                                    s.attempted_image_urls
                                        .insert(item_id.clone(), urls_to_cache.clone());
                                    true
                                } else {
                                    false
                                }
                            };
                            if should_download {
                                let i_state = Arc::clone(&state);
                                let i_cache = Arc::clone(&image_cache);
                                let i_proxy = proxy.clone();
                                let i_id = item_id.clone();
                                let i_url = product_url.clone();
                                tokio::spawn(async move {
                                    let mut handles = Vec::with_capacity(urls_to_cache.len());
                                    for img_url in urls_to_cache {
                                        handles.push(tokio::spawn(async move {
                                            download_product_image(&img_url).await
                                        }));
                                    }
                                    let mut downloaded = Vec::with_capacity(handles.len());
                                    for handle in handles {
                                        if let Ok(Some((bytes, content_type))) = handle.await {
                                            downloaded.push(CachedProductImage {
                                                bytes: Arc::new(bytes),
                                                content_type,
                                            });
                                        }
                                    }
                                    let mut updated = false;
                                    {
                                        let mut s = lock_state(&i_state);
                                        let still_same = s
                                            .config
                                            .watchlist
                                            .iter()
                                            .any(|w| w.id == i_id && w.url == i_url);
                                        if still_same {
                                            if downloaded.is_empty() {
                                                s.attempted_image_urls.remove(&i_id);
                                            } else {
                                                let count = downloaded.len();
                                                write_image_cache(&i_cache)
                                                    .insert(i_id.clone(), downloaded);
                                                s.image_seq_counter =
                                                    s.image_seq_counter.saturating_add(1);
                                                let seq = s.image_seq_counter;
                                                s.image_count_by_item.insert(i_id.clone(), count);
                                                s.image_seq_by_item.insert(i_id, seq);
                                                updated = true;
                                            }
                                        }
                                    }
                                    if updated {
                                        let _ = i_proxy.send_event(UserEvent::SyncUi);
                                    }
                                });
                            }
                        }

                        let mut price_drop_alert: Option<(String, String)> = None;
                        let sound_muted;
                        let continuous_alarm;
                        let auto_open_on_target;
                        let auto_pause_on_target;
                        let notify_price_drop;
                        let notify_other_sizes;
                        let fullscreen_red_alert;
                        let ntfy_topic;
                        let webhook_url;
                        let alarm_ctrl;
                        let lang;
                        let prod_name = snapshot.name.clone();
                        let snap_url = snapshot.product_url.clone();
                        let snap_price_minor = snapshot.price_minor;
                        let snap_price_fmt = snapshot.price_formatted.clone();

                        {
                            let mut s = lock_state(&state);
                            lang = s.lang().to_string();
                            s.is_checking = false;
                            s.checks_total = s.checks_total.saturating_add(1);
                            s.checks_ok = s.checks_ok.saturating_add(1);
                            s.last_latency_ms = Some(latency_ms);
                            s.consecutive_errors = 0;
                            s.watchdog_alerted = false;
                            s.engine_key = if used_fallback {
                                "fallback".to_string()
                            } else {
                                "direct".to_string()
                            };
                            s.last_check_time =
                                Some(snapshot.fetched_at.format("%H:%M:%S").to_string());

                            sound_muted = s.config.sound_muted;
                            continuous_alarm = s.config.continuous_alarm;
                            auto_open_on_target = s.config.auto_open_on_target;
                            auto_pause_on_target = s.config.auto_pause_on_target;
                            notify_price_drop = s.config.notify_price_drop;
                            notify_other_sizes = s.config.notify_other_sizes;
                            fullscreen_red_alert = s.config.fullscreen_red_alert;
                            ntfy_topic = s.config.ntfy_topic.clone();
                            webhook_url = s.config.webhook_url.clone();
                            alarm_ctrl = s.alarm.clone();

                            if let Some(item) =
                                s.config.watchlist.iter_mut().find(|w| w.id == item_id)
                            {
                                item.label = snapshot.name.clone();
                                item.color_hint = snapshot.color_name.clone();
                                if let Some(minor) = snap_price_minor {
                                    if let Some(prev_minor) = item.record_price(
                                        minor,
                                        snap_price_fmt.clone(),
                                        now_epoch_secs(),
                                    ) {
                                        if is_item_active && notify_price_drop {
                                            let old_fmt = zara_stock_checker::zara::format_price_for_url(
                                                Some(prev_minor),
                                                &snap_url,
                                            );
                                            price_drop_alert = Some((old_fmt, snap_price_fmt.clone()));
                                        }
                                    }
                                    persist_config_snapshot(&s);
                                }
                            }

                            if let Some((ref old_p, ref new_p)) = price_drop_alert {
                                let msg = if lang == "tr" {
                                    format!("İndirim: {prod_name} ({old_p} → {new_p})")
                                } else {
                                    format!("Price drop: {prod_name} ({old_p} → {new_p})")
                                };
                                s.set_toast(&msg);
                                s.push_log(msg, "success");
                            }

                            if let Some(ref d) = diff {
                                if d.trigger_target_red_alert {
                                    let matched = d.newly_available_target_sizes.join(", ");
                                    s.alert_sizes = d.newly_available_target_sizes.clone();
                                    s.alert_item_id = Some(item_id.clone());
                                    if fullscreen_red_alert {
                                        s.red_alert_active = true;
                                    } else {
                                        s.set_toast(if lang == "tr" {
                                            format!("Hedef beden ({matched}) stokta · {prod_name}")
                                        } else {
                                            format!("Target size ({matched}) in stock · {prod_name}")
                                        });
                                    }
                                    s.push_log(
                                        if lang == "tr" {
                                            format!("Hedef beden ({matched}) stokta: {prod_name}")
                                        } else {
                                            format!("Target size ({matched}) in stock: {prod_name}")
                                        },
                                        "success",
                                    );
                                    if auto_pause_on_target {
                                        if let Some(item) =
                                            s.config.watchlist.iter_mut().find(|w| w.id == item_id)
                                        {
                                            item.paused = true;
                                        }
                                        persist_config_snapshot(&s);
                                    }
                                } else if notify_other_sizes
                                    && !d.newly_available_other_sizes.is_empty()
                                {
                                    let list = d.newly_available_other_sizes.join(", ");
                                    s.set_toast(if lang == "tr" {
                                        format!("{list} bedeni stokta · {prod_name}")
                                    } else {
                                        format!("Size {list} in stock · {prod_name}")
                                    });
                                    s.push_log(
                                        if lang == "tr" {
                                            format!("{list} stokta · {prod_name}")
                                        } else {
                                            format!("Size {list} available · {prod_name}")
                                        },
                                        "success",
                                    );
                                }
                            }

                            s.snapshots.insert(item_id.clone(), snapshot);

                            if s.has_active_runnable_items() {
                                let per_step = compute_per_step_delay_secs(
                                    &s,
                                    s.config.base_interval_secs,
                                    0,
                                );
                                s.next_check_at =
                                    Some(Instant::now() + Duration::from_secs(per_step));
                            }
                        }

                        if let Some((old_p, new_p)) = price_drop_alert {
                            let title = tr(&lang, "Fiyat Düşüşü", "Price Drop");
                            let body = format!("{prod_name}: {old_p} → {new_p}");
                            alerts::send_windows_toast(title, &body, false, sound_muted);
                            spawn_remote_notify_task(
                                &rt_handle,
                                ntfy_topic.clone(),
                                webhook_url.clone(),
                                title.to_string(),
                                body,
                                false,
                                snap_url.clone(),
                                lang.clone(),
                            );
                        }

                        if let Some(ref d) = diff {
                            if d.trigger_target_red_alert {
                                alarm_ctrl.trigger_m_alarm(continuous_alarm, sound_muted);
                                let _ = proxy.send_event(UserEvent::SyncUi);
                                if fullscreen_red_alert {
                                    let _ = proxy.send_event(UserEvent::ActivateRedScreen);
                                } else {
                                    let _ = proxy.send_event(UserEvent::NotifyStandardAttention);
                                }
                                if auto_open_on_target {
                                    let open_url = snap_url.clone();
                                    std::thread::spawn(move || {
                                        let _ = open::that(&open_url);
                                    });
                                }
                                let matched = d.newly_available_target_sizes.join(", ");
                                let alert_title = if lang == "tr" {
                                    format!("{matched} BEDENİ STOKTA!")
                                } else {
                                    format!("SIZE {matched} IN STOCK!")
                                };
                                let toast_body = format!("{prod_name} — {matched}");
                                alerts::send_windows_toast(
                                    &alert_title,
                                    &toast_body,
                                    true,
                                    sound_muted,
                                );
                                spawn_remote_notify_task(
                                    &rt_handle,
                                    ntfy_topic,
                                    webhook_url,
                                    alert_title,
                                    toast_body,
                                    true,
                                    snap_url,
                                    lang.clone(),
                                );
                            } else if notify_other_sizes
                                && !d.newly_available_other_sizes.is_empty()
                            {
                                let list = d.newly_available_other_sizes.join(", ");
                                let title = "Zara Stock Checker";
                                let body = format!("{prod_name} — {list}");
                                let _ = proxy.send_event(UserEvent::SyncUi);
                                let _ = proxy.send_event(UserEvent::NotifyStandardAttention);
                                if !sound_muted {
                                    alerts::play_sound_cue(false);
                                }
                                alerts::send_windows_toast(title, &body, false, sound_muted);
                                spawn_remote_notify_task(
                                    &rt_handle,
                                    ntfy_topic,
                                    webhook_url,
                                    title.to_string(),
                                    body,
                                    false,
                                    snap_url,
                                    lang.clone(),
                                );
                            } else {
                                let _ = proxy.send_event(UserEvent::SyncUi);
                            }
                        } else {
                            let _ = proxy.send_event(UserEvent::SyncUi);
                        }
                    }
                    Err(err) => {
                        if err.should_reset_session() {
                            if let Ok(fresh) = ZaraClient::new() {
                                client = fresh;
                            }
                        }
                        let item_exists = lock_state(&state)
                            .config
                            .watchlist
                            .iter()
                            .any(|w| w.id == item_id && w.url == product_url);
                        if !item_exists {
                            let mut s = lock_state(&state);
                            s.is_checking = false;
                            s.checks_total = s.checks_total.saturating_add(1);
                            s.last_latency_ms = Some(latency_ms);
                            if s.has_active_runnable_items() {
                                let delay = compute_per_step_delay_secs(
                                    &s,
                                    s.config.base_interval_secs,
                                    s.consecutive_errors,
                                );
                                s.next_check_at = Some(Instant::now() + Duration::from_secs(delay));
                            }
                            drop(s);
                            let _ = proxy.send_event(UserEvent::SyncUi);
                            continue;
                        }
                        let mut trigger_watchdog = false;
                        let sound_muted;
                        let ntfy_topic;
                        let webhook_url;
                        let lang;
                        {
                            let mut s = lock_state(&state);
                            lang = s.lang().to_string();
                            s.is_checking = false;
                            s.checks_total = s.checks_total.saturating_add(1);
                            s.checks_failed = s.checks_failed.saturating_add(1);
                            s.last_latency_ms = Some(latency_ms);
                            if err.should_backoff() {
                                s.consecutive_errors = s.consecutive_errors.saturating_add(1);
                            }
                            if s.consecutive_errors == WATCHDOG_ERROR_THRESHOLD
                                && !s.watchdog_alerted
                            {
                                s.watchdog_alerted = true;
                                trigger_watchdog = true;
                            }
                            let delay = compute_per_step_delay_secs(
                                &s,
                                s.config.base_interval_secs,
                                s.consecutive_errors,
                            );
                            if s.has_active_runnable_items() {
                                s.next_check_at = Some(Instant::now() + Duration::from_secs(delay));
                            }
                            sound_muted = s.config.sound_muted;
                            ntfy_topic = s.config.ntfy_topic.clone();
                            webhook_url = s.config.webhook_url.clone();
                            s.push_log(
                                format!("{} · {delay}s", err.display_localized(&lang)),
                                "error",
                            );
                        }
                        let _ = proxy.send_event(UserEvent::SyncUi);
                        if trigger_watchdog {
                            let title = tr(
                                &lang,
                                "Bağlantı Uyarısı",
                                "Connection Warning",
                            );
                            let body = tr(
                                &lang,
                                "Üst üste 4 kontrol başarısız oldu. Otomatik yeniden deneme sürüyor.",
                                "4 consecutive checks failed. Automatic retries continue.",
                            );
                            alerts::send_windows_toast(title, body, false, sound_muted);
                            spawn_remote_notify_task(
                                &rt_handle,
                                ntfy_topic,
                                webhook_url,
                                title.to_string(),
                                body.to_string(),
                                false,
                                product_url,
                                lang,
                            );
                        }
                    }
                }
            }
        });
    });

    handle_rx
        .recv()
        .expect("Failed to receive Tokio runtime handle")
}

fn push_state_to_webview(webview: &WebView, state: &Arc<Mutex<SharedAppState>>) {
    let payload = lock_state(state).to_ui_payload();
    if let Ok(json) = serde_json::to_string(&payload) {
        let script = format!("window.__APP_UPDATE__ && window.__APP_UPDATE__({json});");
        let _ = webview.evaluate_script(&script);
    }
}

fn main() {
    let mut config = AppConfig::load();
    config.normalize();

    #[cfg(windows)]
    let Some(_instance_guard) = SingleInstanceGuard::acquire(&config.language) else {
        return;
    };

    if let Some(arg) = std::env::args().nth(1) {
        if is_valid_zara_url(&arg)
            && !config
                .watchlist
                .iter()
                .any(|w| is_same_product_variant(&w.url, &arg))
        {
            let id = config.next_unique_item_id();
            let item = WatchedItem::new(id.clone(), arg, vec!["M".to_string()]);
            config.watchlist.push(item);
            config.active_item_id = Some(id);
            config.onboarding_completed = true;
            let _ = config.save();
        }
    }

    let start_minimized = config.start_minimized && config.onboarding_completed;
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window_icon = Icon::from_rgba(WINDOW_ICON_RGBA.to_vec(), 64, 64).ok();
    let mut win_builder = WindowBuilder::new()
        .with_title("Zara Stock Checker")
        .with_inner_size(LogicalSize::new(1360.0, 840.0))
        .with_min_inner_size(LogicalSize::new(960.0, 680.0))
        .with_visible(false);
    if let Some(icon) = window_icon {
        win_builder = win_builder.with_window_icon(Some(icon));
    }
    let window = win_builder
        .build(&event_loop)
        .expect("Failed to create main window");

    // Build System Tray
    let tray_menu = Menu::new();
    let mi_show = MenuItem::new("Show / Göster", true, None);
    let mi_check = MenuItem::new("Check Now / Kontrol Et", true, None);
    let mi_pause = MenuItem::new("Pause / Resume", true, None);
    let mi_quit = MenuItem::new("Quit / Çıkış", true, None);
    let _ = tray_menu.append(&mi_show);
    let _ = tray_menu.append(&mi_check);
    let _ = tray_menu.append(&mi_pause);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&mi_quit);

    let show_id = mi_show.id().clone();
    let check_id = mi_check.id().clone();
    let pause_id = mi_pause.id().clone();
    let quit_id = mi_quit.id().clone();

    let tray_icon = TrayIconImg::from_rgba(WINDOW_ICON_RGBA.to_vec(), 64, 64)
        .ok()
        .and_then(|ic| {
            TrayIconBuilder::new()
                .with_menu(Box::new(tray_menu))
                .with_tooltip("Zara Stock Checker")
                .with_icon(ic)
                .build()
                .ok()
        });

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == show_id {
            let _ = menu_proxy.send_event(UserEvent::ShowMainWindow);
        } else if event.id == check_id {
            let _ = menu_proxy.send_event(UserEvent::TrayCheckNow);
        } else if event.id == pause_id {
            let _ = menu_proxy.send_event(UserEvent::TrayTogglePauseAll);
        } else if event.id == quit_id {
            let _ = menu_proxy.send_event(UserEvent::QuitApp);
        }
    }));

    let tray_click_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = tray_click_proxy.send_event(UserEvent::ShowMainWindow);
        }
    }));

    let alarm_controller = AlarmController::new();
    let shared_state = Arc::new(Mutex::new(SharedAppState::new(config, alarm_controller)));
    let should_prevent_sleep = {
        let s = lock_state(&shared_state);
        s.config.prevent_sleep && s.has_active_runnable_items()
    };
    power::apply_sleep_prevention(should_prevent_sleep);

    let image_cache: ImageCacheMap = Arc::new(RwLock::new(HashMap::new()));
    let wake_notify = Arc::new(Notify::new());
    let rt_handle = spawn_polling_runtime(
        Arc::clone(&shared_state),
        Arc::clone(&image_cache),
        proxy.clone(),
        Arc::clone(&wake_notify),
    );

    // Lazy WebView2 fallback state (initialized only if direct HTTP faces persistent challenge)
    let fallback_pending: Arc<Mutex<Option<FallbackPending>>> = Arc::new(Mutex::new(None));
    let mut fallback_web_context: Option<WebContext> = None;
    let mut fallback_instance: Option<(Window, WebView)> = None;

    let proto_state = Arc::clone(&shared_state);
    let proto_cache = Arc::clone(&image_cache);
    let ipc_state = Arc::clone(&shared_state);
    let ipc_cache = Arc::clone(&image_cache);
    let ipc_proxy = proxy.clone();
    let ipc_wake = Arc::clone(&wake_notify);
    let ipc_rt = rt_handle.clone();

    let (initial_bg, initial_state_script) = {
        let payload = lock_state(&shared_state).to_ui_payload();
        let bg: (u8, u8, u8, u8) = if payload.theme == "obsidian" {
            (0, 0, 0, 255)
        } else {
            (22, 16, 20, 255)
        };
        let json = serde_json::to_string(&payload)
            .unwrap_or_else(|_| "null".to_string())
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        (bg, format!("window.__INITIAL_STATE__ = {json};"))
    };

    if !start_minimized {
        let rev_proxy = proxy.clone();
        rt_handle.spawn(async move {
            tokio::time::sleep(Duration::from_millis(350)).await;
            let _ = rev_proxy.send_event(UserEvent::RevealInitialWindow);
        });
    }

    let mut web_context = WebContext::new(webview_data_dir("WebView2"));

    let webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_background_color(initial_bg)
        .with_initialization_script(&initial_state_script)
        .with_custom_protocol("zaraapp".into(), move |_id, request| {
            let path = request.uri().path();
            if path == "/logo.png" {
                return wry::http::Response::builder()
                    .status(200)
                    .header("Content-Type", "image/png")
                    .header("Access-Control-Allow-Origin", "*")
                    .body(std::borrow::Cow::Borrowed(APP_LOGO_PNG))
                    .unwrap();
            }
            if path == "/logo-mono.png" {
                return wry::http::Response::builder()
                    .status(200)
                    .header("Content-Type", "image/png")
                    .header("Access-Control-Allow-Origin", "*")
                    .body(std::borrow::Cow::Borrowed(APP_LOGO_MONO_PNG))
                    .unwrap();
            }
            if path == "/product-image" {
                let query = request.uri().query().unwrap_or("");
                let idx: usize = parse_query_param(query, "idx")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let id_opt = parse_query_param(query, "id");
                let cached_opt = {
                    let target_id =
                        id_opt.or_else(|| lock_state(&proto_state).config.active_item_id.clone());
                    let guard = read_image_cache(&proto_cache);
                    target_id
                        .and_then(|id| guard.get(&id))
                        .and_then(|list| list.get(idx))
                        .cloned()
                };
                if let Some(img) = cached_opt {
                    return wry::http::Response::builder()
                        .status(200)
                        .header("Content-Type", img.content_type)
                        .header("Cache-Control", "no-store")
                        .header("Access-Control-Allow-Origin", "*")
                        .body(std::borrow::Cow::Owned((*img.bytes).clone()))
                        .unwrap();
                }
                return wry::http::Response::builder()
                    .status(404)
                    .header("Content-Type", "text/plain")
                    .body(std::borrow::Cow::Borrowed(b"No image" as &[u8]))
                    .unwrap();
            }
            wry::http::Response::builder()
                .status(404)
                .body(std::borrow::Cow::Borrowed(b"Not Found" as &[u8]))
                .unwrap()
        })
        .with_html(INDEX_HTML)
        .with_ipc_handler(move |request| {
            let Ok(cmd) = serde_json::from_str::<IpcCommand>(request.body()) else {
                return;
            };
            match cmd {
                IpcCommand::Ready => {
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    let _ = ipc_proxy.send_event(UserEvent::RevealInitialWindow);
                }
                IpcCommand::TogglePause => {
                    let eff;
                    {
                        let mut s = lock_state(&ipc_state);
                        s.global_paused = !s.global_paused;
                        if s.global_paused {
                            s.next_check_at = None;
                        } else {
                            s.next_check_at = Some(Instant::now());
                        }
                        eff = s.config.prevent_sleep && s.has_active_runnable_items();
                    }
                    let _ = ipc_proxy.send_event(UserEvent::ApplySleepPrevention(eff));
                    ipc_wake.notify_one();
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CheckNow => {
                    let mut wake = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        if !s.config.watchlist.is_empty() && !s.is_checking {
                            let remaining_cooldown = s
                                .last_manual_check_at
                                .and_then(|t| {
                                    Duration::from_secs(MANUAL_CHECK_COOLDOWN_SECS)
                                        .checked_sub(t.elapsed())
                                })
                                .map(|d| d.as_secs().max(1));
                            if let Some(secs) = remaining_cooldown {
                                let msg = if s.lang() == "tr" {
                                    format!("Lütfen {secs} sn bekleyin")
                                } else {
                                    format!("Please wait {secs}s")
                                };
                                s.set_toast(msg);
                            } else {
                                s.global_paused = false;
                                s.priority_item_id = s.config.active_item_id.clone();
                                s.last_manual_check_at = Some(Instant::now());
                                s.next_check_at = None;
                                wake = true;
                            }
                        }
                    }
                    if wake {
                        ipc_wake.notify_one();
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SetInterval { seconds } => {
                    if ALLOWED_INTERVALS.contains(&seconds) {
                        {
                            let mut s = lock_state(&ipc_state);
                            s.config.base_interval_secs = seconds;
                            if s.has_active_runnable_items() && !s.is_checking {
                                let d =
                                    compute_per_step_delay_secs(&s, seconds, s.consecutive_errors);
                                s.next_check_at = Some(Instant::now() + Duration::from_secs(d));
                            }
                            persist_config_snapshot(&s);
                        }
                        ipc_wake.notify_one();
                        let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    }
                }
                IpcCommand::ToggleSound => {
                    let mut s = lock_state(&ipc_state);
                    s.config.sound_muted = !s.config.sound_muted;
                    if s.config.sound_muted {
                        s.alarm.stop();
                    }
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::TogglePreventSleep => {
                    let eff;
                    {
                        let mut s = lock_state(&ipc_state);
                        s.config.prevent_sleep = !s.config.prevent_sleep;
                        eff = s.config.prevent_sleep && s.has_active_runnable_items();
                        persist_config_snapshot(&s);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::ApplySleepPrevention(eff));
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleAutoOpenOnTarget => {
                    let mut s = lock_state(&ipc_state);
                    s.config.auto_open_on_target = !s.config.auto_open_on_target;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleAutoPauseOnTarget => {
                    let mut s = lock_state(&ipc_state);
                    s.config.auto_pause_on_target = !s.config.auto_pause_on_target;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleNotifyPriceDrop => {
                    let mut s = lock_state(&ipc_state);
                    s.config.notify_price_drop = !s.config.notify_price_drop;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleStartMinimized => {
                    let mut s = lock_state(&ipc_state);
                    s.config.start_minimized = !s.config.start_minimized;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleCheckUpdates => {
                    let mut s = lock_state(&ipc_state);
                    s.config.check_updates = !s.config.check_updates;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CheckUpdatesNow => {
                    let (repo, lang) = {
                        let s = lock_state(&ipc_state);
                        let custom = s.config.github_repo.trim().to_string();
                        let target = if custom.is_empty() {
                            DEFAULT_GITHUB_REPO.to_string()
                        } else {
                            custom
                        };
                        (target, s.lang().to_string())
                    };
                    let u_state = Arc::clone(&ipc_state);
                    let u_proxy = ipc_proxy.clone();
                    ipc_rt.spawn(async move {
                        match check_github_update(&repo).await {
                            Some((tag, url, asset_url)) => {
                                let mut s = lock_state(&u_state);
                                s.update_available = Some((tag.clone(), url, asset_url));
                                s.set_toast(if lang == "tr" {
                                    format!("Yeni sürüm bulundu: {tag}")
                                } else {
                                    format!("New update available: {tag}")
                                });
                            }
                            None => {
                                let mut s = lock_state(&u_state);
                                s.set_toast(if lang == "tr" {
                                    format!("Uygulama güncel (v{APP_VERSION})")
                                } else {
                                    format!("App is up to date (v{APP_VERSION})")
                                });
                            }
                        }
                        let _ = u_proxy.send_event(UserEvent::SyncUi);
                    });
                }
                IpcCommand::InstallUpdate => {
                    let (asset_url, html_url, already) = {
                        let mut s = lock_state(&ipc_state);
                        if s.update_installing {
                            (None, None, true)
                        } else if let Some((_, h_url, a_url)) = s.update_available.clone() {
                            if a_url.is_some() {
                                s.update_installing = true;
                                (a_url, Some(h_url), false)
                            } else {
                                (None, Some(h_url), false)
                            }
                        } else {
                            (None, None, false)
                        }
                    };
                    if already {
                        return;
                    }
                    if let Some(url) = asset_url {
                        let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                        let u_state = Arc::clone(&ipc_state);
                        let u_proxy = ipc_proxy.clone();
                        ipc_rt.spawn(async move {
                            if let Err(err) =
                                download_and_install_update(url, Arc::clone(&u_state)).await
                            {
                                let mut s = lock_state(&u_state);
                                s.update_installing = false;
                                s.set_toast(format!("Update failed: {err}"));
                                let _ = u_proxy.send_event(UserEvent::SyncUi);
                            }
                        });
                    } else if let Some(url) = html_url {
                        let _ = open::that(url);
                    }
                }
                IpcCommand::ToggleContinuousAlarm => {
                    let mut s = lock_state(&ipc_state);
                    s.config.continuous_alarm = !s.config.continuous_alarm;
                    if !s.config.continuous_alarm {
                        s.alarm.stop();
                    }
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleNotifyOtherSizes => {
                    let mut s = lock_state(&ipc_state);
                    s.config.notify_other_sizes = !s.config.notify_other_sizes;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleFullscreenRedAlert => {
                    let mut was_red = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        s.config.fullscreen_red_alert = !s.config.fullscreen_red_alert;
                        if !s.config.fullscreen_red_alert && s.red_alert_active {
                            s.red_alert_active = false;
                            was_red = true;
                        }
                        persist_config_snapshot(&s);
                    }
                    if was_red {
                        let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::MuteActiveAlarm => {
                    lock_state(&ipc_state).alarm.stop();
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SetLanguage { language } => {
                    let mut s = lock_state(&ipc_state);
                    s.config.language = normalize_language(&language);
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SetTheme { theme } => {
                    let mut s = lock_state(&ipc_state);
                    s.config.theme = if theme.trim().eq_ignore_ascii_case("obsidian") {
                        "obsidian".to_string()
                    } else {
                        "plum".to_string()
                    };
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SetCutoutMode { mode } => {
                    let mut s = lock_state(&ipc_state);
                    s.config.cutout_mode = match mode.trim().to_ascii_lowercase().as_str() {
                        "original" => "original".to_string(),
                        "balanced" => "balanced".to_string(),
                        _ => "strong".to_string(),
                    };
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleTargetSize { size } => {
                    let norm = size.trim().to_ascii_uppercase();
                    if !norm.is_empty() && norm.len() <= 24 {
                        let mut s = lock_state(&ipc_state);
                        if let Some(item) = s.config.active_item_mut() {
                            if let Some(pos) = item.target_sizes.iter().position(|x| x == &norm) {
                                item.target_sizes.remove(pos);
                            } else {
                                item.target_sizes.push(norm);
                            }
                            let synced = item.target_sizes.clone();
                            s.config.target_sizes = synced;
                        } else {
                            if let Some(pos) =
                                s.config.target_sizes.iter().position(|x| x == &norm)
                            {
                                s.config.target_sizes.remove(pos);
                            } else {
                                s.config.target_sizes.push(norm);
                            }
                        }
                        persist_config_snapshot(&s);
                        let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    }
                }
                IpcCommand::SetTargetSizes { sizes } => {
                    let mut s = lock_state(&ipc_state);
                    let clean = normalize_target_sizes(&sizes);
                    s.config.target_sizes = clean.clone();
                    if let Some(item) = s.config.active_item_mut() {
                        item.target_sizes = clean;
                    }
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CompleteOnboarding => {
                    let mut s = lock_state(&ipc_state);
                    s.config.onboarding_completed = true;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ResetOnboarding => {
                    let mut s = lock_state(&ipc_state);
                    s.config.onboarding_completed = false;
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SetProductUrl { url } | IpcCommand::AddProduct { url } => {
                    let trimmed = url.trim().to_string();
                    if !is_valid_zara_url(&trimmed) {
                        let mut s = lock_state(&ipc_state);
                        let msg = tr(
                            s.lang(),
                            "Geçerli bir Zara https:// bağlantısı girin",
                            "Enter a valid Zara https:// URL",
                        )
                        .to_string();
                        s.set_toast(msg);
                        let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    } else {
                        let was_red;
                        {
                            let mut s = lock_state(&ipc_state);
                            was_red = s.red_alert_active;
                            s.red_alert_active = false;
                            s.alarm.stop();
                            if let Some(existing) = s
                                .config
                                .watchlist
                                .iter()
                                .find(|w| is_same_product_variant(&w.url, &trimmed))
                                .map(|w| w.id.clone())
                            {
                                s.priority_item_id = Some(existing.clone());
                                s.config.active_item_id = Some(existing);
                            } else {
                                let new_id = s.next_item_id();
                                let default_sizes = s.config.target_sizes.clone();
                                let item = WatchedItem::new(new_id.clone(), trimmed.clone(), default_sizes);
                                let brand = item.brand.clone();
                                let added_lbl =
                                    tr(s.lang(), "Ürün eklendi", "Product added").to_string();
                                s.config.watchlist.push(item);
                                s.priority_item_id = Some(new_id.clone());
                                s.config.active_item_id = Some(new_id);
                                s.config.product_url = trimmed;
                                s.push_log(format!("{added_lbl} ({brand})"), "info");
                            }
                            s.global_paused = false;
                            s.last_manual_check_at = None;
                            s.next_check_at = None;
                            persist_config_snapshot(&s);
                        }
                        if was_red {
                            let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                        }
                        ipc_wake.notify_one();
                        let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    }
                }
                IpcCommand::SelectProduct { id } => {
                    let mut s = lock_state(&ipc_state);
                    if let Some((url, sizes)) = s
                        .config
                        .watchlist
                        .iter()
                        .find(|w| w.id == id)
                        .map(|w| (w.url.clone(), w.target_sizes.clone()))
                    {
                        s.config.active_item_id = Some(id);
                        s.config.product_url = url;
                        s.config.target_sizes = sizes;
                        persist_config_snapshot(&s);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::RemoveProduct { id } => {
                    let mut was_red = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        s.config.watchlist.retain(|w| w.id != id);
                        s.snapshots.remove(&id);
                        write_image_cache(&ipc_cache).remove(&id);
                        s.image_count_by_item.remove(&id);
                        s.attempted_image_urls.remove(&id);
                        s.image_seq_by_item.remove(&id);
                        if s.priority_item_id.as_deref() == Some(id.as_str()) {
                            s.priority_item_id = None;
                        }
                        if s.alert_item_id.as_deref() == Some(id.as_str()) {
                            was_red = s.red_alert_active;
                            s.red_alert_active = false;
                            s.alert_item_id = None;
                            s.alarm.stop();
                        }
                        if s.config.active_item_id.as_deref() == Some(id.as_str()) {
                            s.config.active_item_id =
                                s.config.watchlist.first().map(|w| w.id.clone());
                        }
                        if let Some((url, sizes)) = s
                            .config
                            .active_item()
                            .map(|a| (a.url.clone(), a.target_sizes.clone()))
                        {
                            s.config.product_url = url;
                            s.config.target_sizes = sizes;
                        } else {
                            s.config.product_url.clear();
                            s.next_check_at = None;
                        }
                        persist_config_snapshot(&s);
                    }
                    if was_red {
                        let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleItemPause { id } => {
                    {
                        let mut s = lock_state(&ipc_state);
                        if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                            item.paused = !item.paused;
                            if !item.paused {
                                item.purchased = false;
                                item.snoozed_until_epoch = None;
                            }
                            persist_config_snapshot(&s);
                        }
                    }
                    ipc_wake.notify_one();
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SnoozeItem { id, minutes } => {
                    {
                        let mut s = lock_state(&ipc_state);
                        let lang = s.lang().to_string();
                        if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                            let mins = minutes.clamp(1, 720);
                            item.snoozed_until_epoch = Some(now_epoch_secs() + mins * 60);
                            s.set_toast(if lang == "tr" {
                                format!("{mins} dk ertelendi")
                            } else {
                                format!("Snoozed for {mins} min")
                            });
                            persist_config_snapshot(&s);
                        }
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CancelItemSnooze { id } => {
                    {
                        let mut s = lock_state(&ipc_state);
                        if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                            item.snoozed_until_epoch = None;
                            persist_config_snapshot(&s);
                        }
                    }
                    ipc_wake.notify_one();
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::MarkPurchased { id } => {
                    let mut was_red = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        let lang = s.lang().to_string();
                        if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                            item.purchased = true;
                            item.paused = true;
                            item.snoozed_until_epoch = None;
                            s.set_toast(tr(
                                &lang,
                                "Satın alındı olarak işaretlendi ve duraklatıldı",
                                "Marked as purchased and paused",
                            ));
                            persist_config_snapshot(&s);
                        }
                        if s.alert_item_id.as_deref() == Some(id.as_str()) {
                            was_red = s.red_alert_active;
                            s.red_alert_active = false;
                            s.alarm.stop();
                        }
                    }
                    if was_red {
                        let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ClearCache => {
                    {
                        let mut s = lock_state(&ipc_state);
                        let lang = s.lang().to_string();
                        write_image_cache(&ipc_cache).clear();
                        s.image_count_by_item.clear();
                        s.attempted_image_urls.clear();
                        s.image_seq_by_item.clear();
                        s.set_toast(tr(&lang, "Önbellek temizlendi", "Cache cleared"));
                        s.push_log(
                            tr(
                                &lang,
                                "Görsel ve tarayıcı önbelleği temizlendi",
                                "Image and browser cache cleared",
                            ),
                            "info",
                        );
                    }
                    let _ = ipc_proxy.send_event(UserEvent::ResetFallbackBrowser);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::SaveRemoteNotify {
                    ntfy_topic,
                    webhook_url,
                    github_repo,
                } => {
                    let topic_trimmed = ntfy_topic.trim().to_string();
                    let webhook_trimmed = webhook_url.trim().to_string();
                    let norm_topic = if topic_trimmed.is_empty() {
                        Some(String::new())
                    } else {
                        normalize_ntfy_topic(&topic_trimmed)
                    };
                    let mut s = lock_state(&ipc_state);
                    let lang = s.lang().to_string();
                    if norm_topic.is_none() {
                        s.set_toast(tr(&lang, "Geçersiz ntfy.sh konu adı", "Invalid ntfy.sh topic"));
                    } else if !is_valid_webhook_url(&webhook_trimmed) {
                        s.set_toast(tr(&lang, "Webhook https:// ile başlamalı", "Webhook must start with https://"));
                    } else {
                        s.config.ntfy_topic = norm_topic.unwrap_or_default();
                        s.config.webhook_url = webhook_trimmed;
                        if let Some(repo) = github_repo {
                            s.config.github_repo = repo.trim().to_string();
                        }
                        s.set_toast(tr(&lang, "Ayarlar kaydedildi", "Settings saved"));
                        persist_config_snapshot(&s);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::TestRemoteNotify => {
                    let (ntfy_topic, webhook_url, prod_url, lang) = {
                        let s = lock_state(&ipc_state);
                        (
                            s.config.ntfy_topic.clone(),
                            s.config.webhook_url.clone(),
                            s.config
                                .active_item()
                                .map(|a| a.url.clone())
                                .unwrap_or_default(),
                            s.lang().to_string(),
                        )
                    };
                    if ntfy_topic.is_empty() && webhook_url.is_empty() {
                        let mut s = lock_state(&ipc_state);
                        s.set_toast(tr(&lang, "Önce ntfy.sh veya Webhook kaydedin", "Save an ntfy.sh topic or Webhook first"));
                        let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    } else {
                        let st = Arc::clone(&ipc_state);
                        let px = ipc_proxy.clone();
                        ipc_rt.spawn(async move {
                            let rep = send_remote_notification_localized(
                                &ntfy_topic,
                                &webhook_url,
                                "Zara Stock Checker Test",
                                tr(&lang, "Telefon bildirimi çalışıyor.", "Remote notifications are working."),
                                false,
                                &prod_url,
                                &lang,
                            )
                            .await;
                            let mut s = lock_state(&st);
                            if rep.succeeded > 0 && rep.errors.is_empty() {
                                s.set_toast(tr(&lang, "Test bildirimi gönderildi", "Test notification sent"));
                            } else {
                                let prefix = tr(&lang, "Hata", "Error");
                                s.set_toast(format!("{prefix}: {}", rep.errors.join(" · ")));
                            }
                            let _ = px.send_event(UserEvent::SyncUi);
                        });
                    }
                }
                IpcCommand::OpenProduct => {
                    let (url, was_red) = {
                        let mut s = lock_state(&ipc_state);
                        let was_red = s.red_alert_active;
                        s.red_alert_active = false;
                        s.alarm.stop();
                        let u = s
                            .alert_item_id
                            .as_deref()
                            .and_then(|id| s.config.watchlist.iter().find(|w| w.id == id))
                            .or_else(|| s.config.active_item())
                            .map(|w| w.url.clone())
                            .unwrap_or_default();
                        (u, was_red)
                    };
                    if detect_inditex_brand(&url).is_some() {
                        let _ = ipc_proxy.send_event(UserEvent::OpenUrl {
                            url,
                            deactivate_red: was_red,
                        });
                    } else if was_red {
                        let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::OpenExternalUrl { url } => {
                    let trimmed = url.trim();
                    let is_valid = url::Url::parse(trimmed)
                        .ok()
                        .map(|u| u.scheme() == "https" && u.host_str().is_some())
                        .unwrap_or(false);
                    if is_valid {
                        let _ = ipc_proxy.send_event(UserEvent::OpenUrl {
                            url: trimmed.to_string(),
                            deactivate_red: false,
                        });
                    }
                }
                IpcCommand::DismissRedAlert => {
                    {
                        let mut s = lock_state(&ipc_state);
                        s.red_alert_active = false;
                        s.alarm.stop();
                    }
                    let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::TestTargetAlert => {
                    let (sound_muted, continuous_alarm, alarm_ctrl) = {
                        let mut s = lock_state(&ipc_state);
                        s.alert_item_id = s.config.active_item_id.clone();
                        s.alert_sizes = s
                            .config
                            .active_item()
                            .map(|a| a.target_sizes.clone())
                            .filter(|v| !v.is_empty())
                            .unwrap_or_else(|| vec!["M".to_string()]);
                        s.red_alert_active = true;
                        (
                            s.config.sound_muted,
                            s.config.continuous_alarm,
                            s.alarm.clone(),
                        )
                    };
                    alarm_ctrl.trigger_m_alarm(continuous_alarm, sound_muted);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                    let _ = ipc_proxy.send_event(UserEvent::ActivateRedScreen);
                }
                IpcCommand::TestOtherAlert => {
                    let (sound_muted, lang) = {
                        let mut s = lock_state(&ipc_state);
                        let lang = s.lang().to_string();
                        s.set_toast(tr(&lang, "Diğer beden (L) stokta! (Test)", "Other size (L) in stock! (Test)"));
                        (s.config.sound_muted, lang)
                    };
                    if !sound_muted {
                        alerts::play_sound_cue(false);
                    }
                    alerts::send_windows_toast(
                        "Zara Stock Checker (Test)",
                        tr(&lang, "L bedeni stokta", "Size L in stock"),
                        false,
                        sound_muted,
                    );
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
            }
        })
        .build(&window)
        .expect("Failed to initialize WebView2");

    // Keep tray_icon alive for the lifetime of the event loop.
    // Without a working tray icon, hiding the window would make the app unreachable.
    let has_tray = tray_icon.is_some();
    let _tray_guard = tray_icon;
    let mut last_sleep_prevented = should_prevent_sleep;
    let mut window_revealed = start_minimized;

    event_loop.run(move |event, elwt, control_flow| {
        #[cfg(windows)]
        let _keep_mutex = &_instance_guard;
        *control_flow = ControlFlow::Wait;

        match event {
            Event::UserEvent(UserEvent::RevealInitialWindow) => {
                if !window_revealed {
                    window_revealed = true;
                    window.set_visible(true);
                    window.set_focus();
                }
            }
            Event::UserEvent(UserEvent::SyncUi) => {
                let desired_sleep = {
                    let s = lock_state(&shared_state);
                    s.config.prevent_sleep && s.has_active_runnable_items()
                };
                if desired_sleep != last_sleep_prevented {
                    power::apply_sleep_prevention(desired_sleep);
                    last_sleep_prevented = desired_sleep;
                }
                push_state_to_webview(&webview, &shared_state);
            }
            Event::UserEvent(UserEvent::ShowMainWindow) => {
                window_revealed = true;
                #[cfg(windows)]
                alerts::restore_if_minimized(window.hwnd());
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
                push_state_to_webview(&webview, &shared_state);
            }
            Event::UserEvent(UserEvent::TrayCheckNow) => {
                let should_wake = {
                    let mut s = lock_state(&shared_state);
                    if !s.config.watchlist.is_empty() && !s.is_checking {
                        s.global_paused = false;
                        s.priority_item_id = s.config.active_item_id.clone();
                        s.next_check_at = None;
                        true
                    } else {
                        false
                    }
                };
                if should_wake {
                    wake_notify.notify_one();
                }
                push_state_to_webview(&webview, &shared_state);
            }
            Event::UserEvent(UserEvent::TrayTogglePauseAll) => {
                let desired_sleep = {
                    let mut s = lock_state(&shared_state);
                    s.global_paused = !s.global_paused;
                    if s.global_paused {
                        s.next_check_at = None;
                    } else {
                        s.next_check_at = Some(Instant::now());
                    }
                    s.config.prevent_sleep && s.has_active_runnable_items()
                };
                if desired_sleep != last_sleep_prevented {
                    power::apply_sleep_prevention(desired_sleep);
                    last_sleep_prevented = desired_sleep;
                }
                wake_notify.notify_one();
                push_state_to_webview(&webview, &shared_state);
            }
            Event::UserEvent(UserEvent::QuitApp) => {
                let cfg_snap = {
                    let s = lock_state(&shared_state);
                    s.alarm.stop();
                    s.config.clone()
                };
                flush_config_now(&cfg_snap);
                power::apply_sleep_prevention(false);
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::ActivateRedScreen) => {
                window_revealed = true;
                push_state_to_webview(&webview, &shared_state);
                #[cfg(windows)]
                alerts::restore_if_minimized(window.hwnd());
                window.set_minimized(false);
                window.set_visible(true);
                window.set_always_on_top(true);
                window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                #[cfg(windows)]
                alerts::force_window_foreground(window.hwnd());
                window.set_focus();
                let _ = webview.focus();
                window.request_user_attention(Some(UserAttentionType::Critical));
            }
            Event::UserEvent(UserEvent::DeactivateRedScreen) => {
                deactivate_red_screen(&window);
            }
            Event::UserEvent(UserEvent::OpenUrl {
                url,
                deactivate_red,
            }) => {
                if deactivate_red {
                    deactivate_red_screen(&window);
                }
                std::thread::spawn(move || {
                    let _ = open::that(&url);
                });
            }
            Event::UserEvent(UserEvent::NotifyStandardAttention) => {
                window.request_user_attention(Some(UserAttentionType::Informational));
            }
            Event::UserEvent(UserEvent::ApplySleepPrevention(prevent)) => {
                power::apply_sleep_prevention(prevent);
                last_sleep_prevented = prevent;
            }
            Event::UserEvent(UserEvent::ClearFallbackPage) => {
                if let Some((_, ref fb)) = fallback_instance {
                    let _ = fb.load_url("about:blank");
                }
            }
            Event::UserEvent(UserEvent::ResetFallbackBrowser) => {
                if let Ok(mut guard) = fallback_pending.lock() {
                    *guard = None;
                }
                fallback_instance = None;
                fallback_web_context = None;
                if let Some(fb_dir) = webview_data_dir("WebView2Fallback") {
                    let _ = std::fs::remove_dir_all(fb_dir);
                }
            }
            Event::UserEvent(UserEvent::FetchViaWebView { ajax_url, resp_tx }) => {
                if fallback_instance.is_none() {
                    let ctx = fallback_web_context
                        .get_or_insert_with(|| WebContext::new(webview_data_dir("WebView2Fallback")));
                    let pending_cb = Arc::clone(&fallback_pending);
                    let fb_proxy = proxy.clone();
                    fallback_instance = WindowBuilder::new()
                        .with_title("Inditex Fallback")
                        .with_inner_size(LogicalSize::new(960.0, 720.0))
                        .with_visible(false)
                        .build(elwt)
                        .ok()
                        .and_then(|fw| {
                            let fb = WebViewBuilder::with_web_context(ctx)
                                .with_initialization_script(FALLBACK_INIT_SCRIPT)
                                .with_ipc_handler(move |request| {
                                    let raw = request.body();
                                    let (source_url, body) =
                                        match serde_json::from_str::<FallbackIpcMessage>(raw) {
                                            Ok(msg) => (Some(msg.url), msg.body),
                                            Err(_) => (None, raw.to_string()),
                                        };
                                    if body.trim().is_empty() || !body.contains("\"product\"") {
                                        return;
                                    }
                                    if let Ok(mut guard) = pending_cb.lock() {
                                        let matches_expected = match (&*guard, &source_url) {
                                            (Some(pending), Some(src)) => {
                                                let src_path = url::Url::parse(src)
                                                    .ok()
                                                    .map(|u| u.path().to_string())
                                                    .unwrap_or_default();
                                                pending.expected_path.is_empty()
                                                    || src_path == pending.expected_path
                                            }
                                            (Some(_), None) => true,
                                            (None, _) => false,
                                        };
                                        if matches_expected {
                                            if let Some(pending) = guard.take() {
                                                let _ = pending.tx.send(Ok(body));
                                                let _ = fb_proxy
                                                    .send_event(UserEvent::ClearFallbackPage);
                                            }
                                        }
                                    }
                                })
                                .build(&fw)
                                .ok()?;
                            Some((fw, fb))
                        });
                }
                if let Some((_, ref fb)) = fallback_instance {
                    let expected_path = url::Url::parse(&ajax_url)
                        .ok()
                        .map(|u| u.path().to_string())
                        .unwrap_or_default();
                    if let Ok(mut guard) = fallback_pending.lock() {
                        *guard = Some(FallbackPending {
                            expected_path,
                            tx: resp_tx,
                        });
                    }
                    let _ = fb.load_url(&ajax_url);
                } else {
                    let _ = resp_tx.send(Err("Fallback browser unavailable".to_string()));
                }
            }
            Event::WindowEvent {
                event:
                    WindowEvent::KeyboardInput {
                        event: key_event, ..
                    },
                ..
            } => {
                if key_event.state == ElementState::Pressed
                    && key_event.physical_key == KeyCode::Escape
                {
                    let was_red = {
                        let mut s = lock_state(&shared_state);
                        if s.red_alert_active || s.alarm.is_ringing() {
                            s.red_alert_active = false;
                            s.alarm.stop();
                            true
                        } else {
                            false
                        }
                    };
                    if was_red {
                        deactivate_red_screen(&window);
                        push_state_to_webview(&webview, &shared_state);
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if has_tray {
                    let was_red = {
                        let mut s = lock_state(&shared_state);
                        if s.red_alert_active || s.alarm.is_ringing() {
                            s.red_alert_active = false;
                            s.alarm.stop();
                            true
                        } else {
                            false
                        }
                    };
                    if was_red {
                        deactivate_red_screen(&window);
                        push_state_to_webview(&webview, &shared_state);
                    }
                    // Hide to system tray so monitoring continues quietly in background
                    window.set_visible(false);
                } else {
                    let cfg_snap = {
                        let s = lock_state(&shared_state);
                        s.alarm.stop();
                        s.config.clone()
                    };
                    flush_config_now(&cfg_snap);
                    power::apply_sleep_prevention(false);
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

```

## .\src\monitor.rs
```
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

```

## .\src\notify_remote.rs
```
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

const NTFY_ENDPOINT: &str = "https://ntfy.sh";

fn shared_remote_client() -> Result<&'static Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(Duration::from_secs(10))
                .connect_timeout(Duration::from_secs(6))
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

#[derive(Debug, Clone, Default)]
pub struct RemoteNotifyReport {
    pub attempted: usize,
    pub succeeded: usize,
    pub errors: Vec<String>,
}

/// Accepts either a bare ntfy topic (e.g. `pembe-ceket-123`) or a full
/// `https://ntfy.sh/<topic>` URL and returns the normalized topic segment.
pub fn normalize_ntfy_topic(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let candidate = if trimmed.contains("://") {
        let parsed = Url::parse(trimmed).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        if host != "ntfy.sh" && host != "www.ntfy.sh" {
            return None;
        }
        parsed.path().trim_matches('/').to_string()
    } else if let Some(rest) = trimmed
        .strip_prefix("ntfy.sh/")
        .or_else(|| trimmed.strip_prefix("www.ntfy.sh/"))
    {
        rest.trim_matches('/').to_string()
    } else {
        trimmed.trim_matches('/').to_string()
    };

    if candidate.is_empty() || candidate.len() > 64 || candidate.contains('/') {
        return None;
    }

    let valid_chars = candidate
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));

    if valid_chars {
        Some(candidate)
    } else {
        None
    }
}

pub fn is_valid_webhook_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    Url::parse(trimmed)
        .ok()
        .map(|u| u.scheme() == "https" && u.host_str().is_some())
        .unwrap_or(false)
}

pub fn is_discord_webhook(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    (host == "discord.com"
        || host == "www.discord.com"
        || host == "ptb.discord.com"
        || host == "canary.discord.com"
        || host == "discordapp.com"
        || host == "www.discordapp.com")
        && path.starts_with("/api/webhooks/")
}

/// Builds a UTF-8 JSON POST payload for `https://ntfy.sh`.
/// Sending JSON preserves Turkish characters reliably (unlike raw HTTP `Title:` headers).
pub fn build_ntfy_payload(
    topic: &str,
    title: &str,
    message: &str,
    urgent: bool,
    product_url: &str,
) -> Value {
    let priority = if urgent { 5 } else { 3 };
    let tags = if urgent {
        vec!["rotating_light", "sparkling_heart"]
    } else {
        vec!["shopping_bags"]
    };

    json!({
        "topic": topic,
        "title": title,
        "message": message,
        "priority": priority,
        "tags": tags,
        "click": product_url,
    })
}

/// Builds either a Discord-compatible `{"content": ...}` payload or a generic JSON payload.
pub fn build_webhook_payload(
    webhook_url: &str,
    title: &str,
    message: &str,
    urgent: bool,
    product_url: &str,
) -> Value {
    if is_discord_webhook(webhook_url) {
        let prefix = if urgent { "🚨" } else { "💗" };
        json!({
            "content": format!("{prefix} **{title}**\n{message}\n{product_url}")
        })
    } else {
        json!({
            "title": title,
            "message": message,
            "urgent": urgent,
            "url": product_url,
        })
    }
}

pub async fn send_remote_notification(
    ntfy_topic: &str,
    webhook_url: &str,
    title: &str,
    message: &str,
    urgent: bool,
    product_url: &str,
) -> RemoteNotifyReport {
    send_remote_notification_localized(
        ntfy_topic,
        webhook_url,
        title,
        message,
        urgent,
        product_url,
        "tr",
    )
    .await
}

pub async fn send_remote_notification_localized(
    ntfy_topic: &str,
    webhook_url: &str,
    title: &str,
    message: &str,
    urgent: bool,
    product_url: &str,
    lang: &str,
) -> RemoteNotifyReport {
    let is_tr = lang == "tr";
    let mut report = RemoteNotifyReport::default();

    let topic = normalize_ntfy_topic(ntfy_topic);
    let webhook = webhook_url.trim();
    let has_webhook = !webhook.is_empty();

    if topic.is_none() && !has_webhook {
        return report;
    }

    let client = match shared_remote_client() {
        Ok(c) => c,
        Err(e) => {
            report.errors.push(if is_tr {
                format!("İstemci oluşturulamadı: {e}")
            } else {
                format!("Failed to create HTTP client: {e}")
            });
            return report;
        }
    };

    if let Some(topic_name) = topic {
        report.attempted += 1;
        let payload = build_ntfy_payload(&topic_name, title, message, urgent, product_url);
        match client.post(NTFY_ENDPOINT).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {
                report.succeeded += 1;
            }
            Ok(resp) => {
                let code = resp.status().as_u16();
                report.errors.push(if is_tr {
                    format!("ntfy.sh HTTP {code} döndürdü")
                } else {
                    format!("ntfy.sh returned HTTP {code}")
                });
            }
            Err(e) => {
                report.errors.push(if is_tr {
                    format!("ntfy.sh hatası: {e}")
                } else {
                    format!("ntfy.sh error: {e}")
                });
            }
        }
    }

    if has_webhook {
        report.attempted += 1;
        if !is_valid_webhook_url(webhook) {
            report.errors.push(
                if is_tr {
                    "Webhook adresi https:// ile başlamalı"
                } else {
                    "Webhook URL must start with https://"
                }
                .to_string(),
            );
        } else {
            let payload = build_webhook_payload(webhook, title, message, urgent, product_url);
            match client.post(webhook).json(&payload).send().await {
                Ok(resp) if resp.status().is_success() => {
                    report.succeeded += 1;
                }
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    report.errors.push(if is_tr {
                        format!("Webhook HTTP {code} döndürdü")
                    } else {
                        format!("Webhook returned HTTP {code}")
                    });
                }
                Err(e) => {
                    report.errors.push(if is_tr {
                        format!("Webhook hatası: {e}")
                    } else {
                        format!("Webhook error: {e}")
                    });
                }
            }
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_bare_and_full_ntfy_topics() {
        assert_eq!(
            normalize_ntfy_topic("pembe-zara_123"),
            Some("pembe-zara_123".to_string())
        );
        assert_eq!(
            normalize_ntfy_topic("  https://ntfy.sh/pembe-zara-99  "),
            Some("pembe-zara-99".to_string())
        );
        assert_eq!(
            normalize_ntfy_topic("ntfy.sh/tatli_alarm/"),
            Some("tatli_alarm".to_string())
        );
        assert_eq!(normalize_ntfy_topic(""), None);
        assert_eq!(normalize_ntfy_topic("https://example.com/topic"), None);
        assert_eq!(normalize_ntfy_topic("invalid/nested/topic"), None);
        assert_eq!(normalize_ntfy_topic("bosluk var"), None);
    }

    #[test]
    fn builds_utf8_ntfy_json_payload_correctly() {
        let urgent = build_ntfy_payload(
            "zara-m-takip",
            "M BEDENİ STOKTA!",
            "Çift taraflı suni kürk ceket şu an satışta.",
            true,
            "https://www.zara.com/tr/tr/item.html",
        );
        assert_eq!(urgent["topic"], "zara-m-takip");
        assert_eq!(urgent["title"], "M BEDENİ STOKTA!");
        assert_eq!(
            urgent["message"],
            "Çift taraflı suni kürk ceket şu an satışta."
        );
        assert_eq!(urgent["priority"], 5);
        assert_eq!(urgent["click"], "https://www.zara.com/tr/tr/item.html");
        assert!(!urgent["tags"].as_array().unwrap().is_empty());

        let normal =
            build_ntfy_payload("zara-m-takip", "Stok", "L geldi", false, "https://zara.com");
        assert_eq!(normal["priority"], 3);
    }

    #[test]
    fn builds_discord_and_generic_webhook_payloads() {
        let discord_url = "https://discord.com/api/webhooks/12345/abcdef";
        assert!(is_discord_webhook(discord_url));
        let d_payload = build_webhook_payload(
            discord_url,
            "M Geldi",
            "Hemen bak!",
            true,
            "https://www.zara.com/tr/tr/item.html",
        );
        assert!(d_payload["content"]
            .as_str()
            .unwrap()
            .contains("**M Geldi**"));
        assert!(d_payload["content"]
            .as_str()
            .unwrap()
            .contains("Hemen bak!"));

        let discordapp_url = "https://discordapp.com/api/webhooks/123/xyz";
        assert!(is_discord_webhook(discordapp_url));

        let generic_url = "https://hooks.example.com/notify";
        assert!(!is_discord_webhook(generic_url));
        let g_payload = build_webhook_payload(
            generic_url,
            "M Geldi",
            "Hemen bak!",
            false,
            "https://www.zara.com/tr/tr/item.html",
        );
        assert_eq!(g_payload["title"], "M Geldi");
        assert_eq!(g_payload["message"], "Hemen bak!");
        assert_eq!(g_payload["urgent"], false);
        assert_eq!(g_payload["url"], "https://www.zara.com/tr/tr/item.html");
    }
}

```

## .\src\power.rs
```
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

```

## .\src\zara.rs
```
use chrono::{DateTime, Local};
use regex::Regex;
use reqwest::{header, Client};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizeAvailability {
    InStock,
    LowOnStock,
    ComingSoon,
    BackSoon,
    OutOfStock,
    Unknown(String),
}

impl SizeAvailability {
    pub fn from_raw(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "in_stock" => Self::InStock,
            "low_on_stock" => Self::LowOnStock,
            "coming_soon" => Self::ComingSoon,
            "back_soon" => Self::BackSoon,
            "out_of_stock" => Self::OutOfStock,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn is_available(&self) -> bool {
        matches!(self, Self::InStock | Self::LowOnStock)
    }

    pub fn label_tr(&self) -> &'static str {
        match self {
            Self::InStock => "Stokta",
            Self::LowOnStock => "Az Kaldı",
            Self::ComingSoon => "Çok Yakında",
            Self::BackSoon => "Yakında",
            Self::OutOfStock => "Tükendi",
            Self::Unknown(_) => "Bilinmiyor",
        }
    }

    pub fn status_key(&self) -> &'static str {
        match self {
            Self::InStock => "in_stock",
            Self::LowOnStock => "low_on_stock",
            Self::ComingSoon => "coming_soon",
            Self::BackSoon => "back_soon",
            Self::OutOfStock => "out_of_stock",
            Self::Unknown(_) => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SizeInfo {
    pub id: Option<u64>,
    pub sku: Option<u64>,
    pub name: String,
    pub availability: SizeAvailability,
    pub status_key: String,
    pub status_label: String,
    pub is_available: bool,
    pub is_target_m: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorVariant {
    pub product_id: Option<u64>,
    pub name: String,
    pub hex_code: Option<String>,
    pub url: String,
    pub is_current: bool,
}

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

#[derive(Debug, Clone)]
pub enum FetchError {
    InvalidUrl(String),
    Network(String),
    ProductNotFound(u16),
    RateLimitedOrBlocked { status: u16, detail: String },
    ChallengeFailed(String),
    ParseError(String),
}

impl FetchError {
    pub fn should_backoff(&self) -> bool {
        matches!(
            self,
            Self::RateLimitedOrBlocked { .. } | Self::ChallengeFailed(_) | Self::Network(_)
        )
    }

    pub fn should_reset_session(&self) -> bool {
        matches!(
            self,
            Self::RateLimitedOrBlocked { .. } | Self::ChallengeFailed(_)
        )
    }

    pub fn display_localized(&self, lang: &str) -> String {
        if lang == "tr" {
            return self.to_string();
        }
        match self {
            Self::InvalidUrl(e) => format!("Invalid product URL: {e}"),
            Self::Network(e) => format!("Network error: {e}"),
            Self::RateLimitedOrBlocked { status, .. } => {
                format!("Zara access limited (HTTP {status}): automatic backoff enabled")
            }
            Self::ProductNotFound(status) => {
                format!("Product page not found or removed (HTTP {status})")
            }
            Self::ChallengeFailed(_) => "Security verification failed, retrying later".to_string(),
            Self::ParseError(e) => format!("Could not read product data: {e}"),
        }
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(e) => write!(f, "Geçersiz ürün bağlantısı: {e}"),
            Self::Network(e) => write!(f, "Ağ hatası: {e}"),
            Self::ProductNotFound(status) => {
                write!(f, "Ürün sayfası bulunamadı veya kaldırıldı (HTTP {status})")
            }
            Self::RateLimitedOrBlocked { status, detail } => {
                write!(f, "Zara erişim sınırı (HTTP {status}): {detail}")
            }
            Self::ChallengeFailed(e) => write!(f, "Güvenlik doğrulaması başarısız: {e}"),
            Self::ParseError(e) => write!(f, "Ürün verisi okunamadı: {e}"),
        }
    }
}

impl std::error::Error for FetchError {}

#[derive(Debug, Clone)]
pub struct InterstitialChallenge {
    pub bm_verify: String,
    pub pow: i64,
}

/// Parses Akamai Bot Manager's interstitial PoW challenge HTML.
/// Example script:
/// `var i = 1797960748; var j = i + Number("9405" + "61185");`
/// and `"bm-verify": "..."`.
pub fn parse_akamai_interstitial(html: &str) -> Option<InterstitialChallenge> {
    if !html.contains("/_sec/verify?provider=interstitial") && !html.contains("bm-verify") {
        return None;
    }

    static POW_RE: OnceLock<Regex> = OnceLock::new();
    let pow_re = POW_RE.get_or_init(|| {
        Regex::new(
            r#"(?:var|let|const)\s+[a-zA-Z_]\w*\s*=\s*(-?\d+)\s*;\s*(?:var|let|const)\s+[a-zA-Z_]\w*\s*=\s*[a-zA-Z_]\w*\s*([+-])\s*Number\(\s*([^)]+)\s*\)"#,
        )
        .expect("valid akamai pow regex")
    });

    let caps = pow_re.captures(html)?;
    let base: i64 = caps.get(1)?.as_str().parse().ok()?;
    let op = caps.get(2)?.as_str();
    let number_arg = caps.get(3)?.as_str();

    // Extract one or more concatenated digit-string literals inside Number(...),
    // or fall back to an unquoted integer literal such as Number(12345).
    static PART_RE: OnceLock<Regex> = OnceLock::new();
    let part_re = PART_RE.get_or_init(|| Regex::new(r#"["'](\d+)["']"#).expect("valid part regex"));
    let mut digits = String::new();
    for m in part_re.captures_iter(number_arg) {
        digits.push_str(m.get(1)?.as_str());
    }
    let concat_num: i64 = if !digits.is_empty() {
        digits.parse().ok()?
    } else {
        number_arg.trim().parse().ok()?
    };

    let pow = if op == "-" {
        base.checked_sub(concat_num)?
    } else {
        base.checked_add(concat_num)?
    };

    static VERIFY_RE: OnceLock<Regex> = OnceLock::new();
    let verify_re = VERIFY_RE.get_or_init(|| {
        Regex::new(r#"["']bm-verify["']\s*:\s*["']([^"']+)["']"#).expect("valid verify regex")
    });
    let bm_verify = verify_re.captures(html)?.get(1)?.as_str().to_string();

    Some(InterstitialChallenge { bm_verify, pow })
}

/// Parses an Akamai `<meta http-equiv="refresh" content="5; URL='...'">` redirect tag.
/// Handles case-insensitivity, single/double quotes, and `&amp;` HTML entity unescaping.
pub fn parse_akamai_meta_refresh(html: &str) -> Option<(u64, String)> {
    static META_RE: OnceLock<Regex> = OnceLock::new();
    static EQUIV_RE: OnceLock<Regex> = OnceLock::new();
    static CONTENT_DOUBLE_RE: OnceLock<Regex> = OnceLock::new();
    static CONTENT_SINGLE_RE: OnceLock<Regex> = OnceLock::new();
    static PARSE_RE: OnceLock<Regex> = OnceLock::new();

    let meta_re = META_RE.get_or_init(|| Regex::new(r#"(?is)<meta\b[^>]*>"#).expect("meta regex"));
    let equiv_re = EQUIV_RE.get_or_init(|| Regex::new(r#"(?is)http-equiv\s*=\s*["']?\s*refresh\s*["']?"#).expect("equiv regex"));
    let content_double_re = CONTENT_DOUBLE_RE.get_or_init(|| Regex::new(r#"(?is)content\s*=\s*"([^"]+)""#).expect("double quote regex"));
    let content_single_re = CONTENT_SINGLE_RE.get_or_init(|| Regex::new(r#"(?is)content\s*=\s*'([^']+)'"#).expect("single quote regex"));
    let parse_re = PARSE_RE.get_or_init(|| Regex::new(r#"(?is)^\s*(\d+)\s*;\s*url\s*=\s*(.+?)\s*$"#).expect("parse regex"));

    for tag_match in meta_re.find_iter(html) {
        let tag = tag_match.as_str();
        if !equiv_re.is_match(tag) {
            continue;
        }
        let content = content_double_re
            .captures(tag)
            .or_else(|| content_single_re.captures(tag))
            .and_then(|c| c.get(1).map(|m| m.as_str()))?;

        let caps = parse_re.captures(content)?;
        let delay_secs = caps.get(1)?.as_str().parse::<u64>().ok()?;
        let raw_url = caps
            .get(2)?
            .as_str()
            .trim()
            .trim_matches(|c| c == '"' || c == '\'')
            .replace("&amp;", "&");
        if raw_url.is_empty() {
            continue;
        }
        return Some((delay_secs, raw_url));
    }

    None
}

pub fn build_ajax_url(product_url: &str, cache_bust: Option<u64>) -> Result<Url, FetchError> {
    let mut url = Url::parse(product_url).map_err(|e| FetchError::InvalidUrl(e.to_string()))?;
    let existing_pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "ajax" && k != "_")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    {
        let mut qp = url.query_pairs_mut();
        qp.clear();
        for (k, v) in existing_pairs {
            qp.append_pair(&k, &v);
        }
        qp.append_pair("ajax", "true");
        if let Some(ts) = cache_bust {
            qp.append_pair("_", &ts.to_string());
        }
    }

    Ok(url)
}

pub fn extract_v1_param(product_url: &str) -> Option<u64> {
    let url = Url::parse(product_url).ok()?;
    url.query_pairs()
        .find(|(k, _)| k == "v1")
        .and_then(|(_, v)| v.parse::<u64>().ok())
}

pub fn build_color_variant_url(product_url: &str, color_product_id: u64) -> String {
    let Ok(mut url) = Url::parse(product_url) else {
        return product_url.to_string();
    };
    let existing_pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "v1" && k != "ajax" && k != "_")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = url.query_pairs_mut();
        qp.clear();
        qp.append_pair("v1", &color_product_id.to_string());
        for (k, v) in existing_pairs {
            qp.append_pair(&k, &v);
        }
    }
    url.to_string()
}

fn normalize_color_hex(raw: Option<&str>, color_name: &str) -> Option<String> {
    if let Some(code) = raw {
        let trimmed = code.trim().trim_start_matches('#');
        if (trimmed.len() == 3 || trimmed.len() == 6)
            && trimmed.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Some(format!("#{trimmed}"));
        }
    }
    let lower = color_name.to_lowercase();
    let guessed = if lower.contains("siyah") || lower.contains("black") || lower.contains("negro") || lower.contains("noir") {
        "#1C1C1E"
    } else if lower.contains("beyaz") || lower.contains("white") || lower.contains("blanco") || lower.contains("blanc") {
        "#F2F2F0"
    } else if lower.contains("ekru") || lower.contains("ecru") || lower.contains("krem") || lower.contains("cream") || lower.contains("ivory") {
        "#EAE3D2"
    } else if lower.contains("bej") || lower.contains("beige") || lower.contains("taş") || lower.contains("stone") || lower.contains("kum") || lower.contains("sand") || lower.contains("camel") {
        "#CBB89D"
    } else if lower.contains("kahve") || lower.contains("brown") || lower.contains("çikolata") || lower.contains("chocolate") || lower.contains("vizon") || lower.contains("mink") || lower.contains("tütün") {
        "#6B4E3D"
    } else if lower.contains("antrasit") || lower.contains("anthracite") || lower.contains("kömür") || lower.contains("charcoal") {
        "#3A3B3E"
    } else if lower.contains("gri") || lower.contains("grey") || lower.contains("gray") || lower.contains("gümüş") || lower.contains("silver") {
        "#9A9CA0"
    } else if lower.contains("lacivert") || lower.contains("navy") || lower.contains("marine") {
        "#24344D"
    } else if lower.contains("mavi") || lower.contains("blue") || lower.contains("azul") || lower.contains("denim") {
        "#5B7FA6"
    } else if lower.contains("haki") || lower.contains("khaki") || lower.contains("zeytin") || lower.contains("olive") {
        "#666B4F"
    } else if lower.contains("yeşil") || lower.contains("green") || lower.contains("verde") {
        "#3D6B52"
    } else if lower.contains("bordo") || lower.contains("burgundy") || lower.contains("mürdüm") || lower.contains("plum") || lower.contains("wine") {
        "#6E2B3A"
    } else if lower.contains("kırmızı") || lower.contains("red") || lower.contains("rojo") {
        "#A62C34"
    } else if lower.contains("pembe") || lower.contains("pink") || lower.contains("pudra") || lower.contains("rose") || lower.contains("blush") {
        "#D99AAA"
    } else if lower.contains("mor") || lower.contains("purple") || lower.contains("lila") || lower.contains("lilac") {
        "#7E6494"
    } else if lower.contains("sarı") || lower.contains("yellow") || lower.contains("hardal") || lower.contains("mustard") || lower.contains("altın") || lower.contains("gold") {
        "#C9A44B"
    } else if lower.contains("turuncu") || lower.contains("orange") || lower.contains("tarçın") || lower.contains("kiremit") || lower.contains("rust") {
        "#B85D3B"
    } else {
        return None;
    };
    Some(guessed.to_string())
}

pub fn format_price_for_url(raw_price: Option<u64>, product_url: &str) -> String {
    let Some(minor_units) = raw_price else {
        return "—".to_string();
    };
    let lower = product_url.to_ascii_lowercase();
    let is_tr = lower.contains("zara.com/tr/");
    let is_eur = lower.contains("zara.com/es/")
        || lower.contains("zara.com/de/")
        || lower.contains("zara.com/fr/")
        || lower.contains("zara.com/it/")
        || lower.contains("zara.com/nl/")
        || lower.contains("zara.com/pt/")
        || lower.contains("zara.com/be/")
        || lower.contains("zara.com/at/")
        || lower.contains("zara.com/ie/");
    let use_dot_thousands = is_tr || is_eur;
    let whole = minor_units / 100;
    let frac = minor_units % 100;
    let whole_str = whole.to_string();
    let sep = if use_dot_thousands { '.' } else { ',' };
    let dec = if use_dot_thousands { ',' } else { '.' };

    let mut grouped = String::with_capacity(whole_str.len() + 4);
    for (idx, ch) in whole_str.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(sep);
        }
        grouped.push(ch);
    }
    let formatted_whole: String = grouped.chars().rev().collect();

    if is_tr {
        format!("{formatted_whole}{dec}{frac:02} TL")
    } else if lower.contains("zara.com/uk/") || lower.contains("zara.com/gb/") {
        format!("£{formatted_whole}{dec}{frac:02}")
    } else if lower.contains("zara.com/us/") {
        format!("${formatted_whole}{dec}{frac:02}")
    } else if is_eur {
        format!("{formatted_whole}{dec}{frac:02} €")
    } else {
        format!("{formatted_whole}{dec}{frac:02}")
    }
}

pub fn format_price_try(raw_price: Option<u64>) -> String {
    format_price_for_url(raw_price, "https://www.zara.com/tr/tr/")
}

pub fn is_size_m(size_name: &str) -> bool {
    size_name.trim().eq_ignore_ascii_case("M")
}

/// Scans all `"product": { ... }` occurrences in `raw` and returns the first balanced
/// JSON object that parses as a `ZaraProduct` with `detail`. This recovers cleanly even if
/// unrelated CMS blocks earlier in Zara's response (such as `mkSpots`) contain malformed
/// unescaped quotes or earlier string values equal to `"product"`.
fn extract_balanced_object(slice: &str) -> Option<&str> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, ch) in slice.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&slice[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_product_from_malformed_json(raw: &str) -> Option<ZaraProduct> {
    const KEY: &str = "\"product\"";
    let mut search_from = 0usize;

    while let Some(rel_idx) = raw[search_from..].find(KEY) {
        let after_key_idx = search_from + rel_idx + KEY.len();
        search_from = after_key_idx;

        let rest = raw[after_key_idx..].trim_start();
        let Some(after_colon) = rest.strip_prefix(':') else {
            continue;
        };
        let after_colon = after_colon.trim_start();
        if !after_colon.starts_with('{') {
            continue;
        }

        if let Some(obj_slice) = extract_balanced_object(after_colon) {
            if let Ok(product) = serde_json::from_str::<ZaraProduct>(obj_slice) {
                if product.detail.is_some() {
                    return Some(product);
                }
            }
        }
    }

    None
}

fn image_preference_score(media: &ZaraMedia) -> u32 {
    let url = match media.url.as_deref() {
        Some(u) if !u.is_empty() => u,
        _ => return 0,
    };
    let lower_url = url.to_ascii_lowercase();
    if lower_url.contains(".mp4") || lower_url.contains(".m3u8") || lower_url.contains(".webm") {
        return 0;
    }

    let is_image_type = media
        .media_type
        .as_deref()
        .map(|t| t.eq_ignore_ascii_case("image"))
        .unwrap_or(false);
    let kind = media
        .kind
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let name = media
        .name
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let mut score: u32 = if is_image_type { 20 } else { 10 };

    // Zara uses kind="plain" for clean isolated white-background garment/product shots.
    if kind == "plain" {
        score += 100;
    } else if kind == "other" {
        score += 35;
    } else if kind == "full" {
        // Model lifestyle photo — deprioritize relative to plain product shots.
        score += 5;
    }

    // Filename conventions on static.zara.net: "-p" / "p." / "-e1" are commonly plain product shots.
    if name.ends_with("-p") || lower_url.contains("-p.jpg") || lower_url.contains("-p.") {
        score += 45;
    }
    if lower_url.contains("-e1.") || lower_url.contains("-e2.") || name.starts_with("e") {
        score += 25;
    }
    // Check extraInfo.backgroundColor when Zara provides it (e.g. #FFFFFF / white).
    if let Some(bg) = media
        .extra_info
        .as_ref()
        .and_then(|ei| ei.background_color.as_deref())
    {
        let bgl = bg.trim().to_ascii_lowercase();
        if bgl == "#ffffff" || bgl == "#fff" || bgl == "white" || bgl.starts_with("#f") {
            score += 30;
        }
    }

    score
}

pub fn detect_inditex_brand(raw_url: &str) -> Option<&'static str> {
    let url = Url::parse(raw_url.trim()).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let base = host.strip_prefix("www.").unwrap_or(&host);
    match base {
        "zara.com" => Some("Zara"),
        "pullandbear.com" => Some("Pull&Bear"),
        "bershka.com" => Some("Bershka"),
        "stradivarius.com" => Some("Stradivarius"),
        "oysho.com" => Some("Oysho"),
        "massimodutti.com" => Some("Massimo Dutti"),
        _ => None,
    }
}

fn is_plain_product_media(media: &ZaraMedia) -> bool {
    let url = match media.url.as_deref() {
        Some(u) if !u.is_empty() => u,
        _ => return false,
    };
    let lower_url = url.to_ascii_lowercase();
    if lower_url.contains(".mp4") || lower_url.contains(".m3u8") || lower_url.contains(".webm") {
        return false;
    }
    if media
        .media_type
        .as_deref()
        .map(|t| t.eq_ignore_ascii_case("video"))
        .unwrap_or(false)
    {
        return false;
    }

    let kind = media
        .kind
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if kind == "plain" {
        return true;
    }
    if kind == "full" {
        return false;
    }

    let name = media
        .name
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if name.ends_with("-p")
        || lower_url.contains("-p.jpg")
        || lower_url.contains("-p.")
        || lower_url.contains("-e1.")
        || lower_url.contains("-e2.")
    {
        return true;
    }

    if let Some(bg) = media
        .extra_info
        .as_ref()
        .and_then(|ei| ei.background_color.as_deref())
    {
        let bgl = bg.trim().to_ascii_lowercase();
        if bgl == "#ffffff" || bgl == "#fff" || bgl == "white" || bgl.starts_with("#f") {
            return true;
        }
    }

    false
}

fn normalize_media_url(raw: &str) -> String {
    let sized = raw.replace("{width}", "900");
    if sized.starts_with("//") {
        format!("https:{sized}")
    } else {
        sized
    }
}

/// Returns deduplicated plain (white-background) product images sorted by score.
/// Falls back to non-video images only if no plain product shot exists in the response.
fn select_plain_image_urls(media: &[ZaraMedia]) -> Vec<String> {
    let mut plain: Vec<(u32, String)> = media
        .iter()
        .filter(|m| is_plain_product_media(m))
        .filter_map(|m| {
            let url = m.url.as_deref()?;
            Some((image_preference_score(m), normalize_media_url(url)))
        })
        .collect();

    plain.sort_by(|a, b| b.0.cmp(&a.0));

    let mut out = Vec::new();
    for (_, url) in plain {
        if !out.contains(&url) {
            out.push(url);
        }
    }
    if !out.is_empty() {
        return out;
    }

    // Fallback when Inditex response has no plain-tagged shots
    let mut fallback: Vec<(u32, String)> = media
        .iter()
        .filter(|m| image_preference_score(m) > 0)
        .filter_map(|m| {
            let url = m.url.as_deref()?;
            Some((image_preference_score(m), normalize_media_url(url)))
        })
        .collect();
    fallback.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, url) in fallback {
        if !out.contains(&url) {
            out.push(url);
            if out.len() >= 4 {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
fn select_image_url(media: &[ZaraMedia]) -> Option<String> {
    select_plain_image_urls(media).into_iter().next()
}

pub fn parse_product_json(
    json_str: &str,
    product_url: &str,
) -> Result<ProductSnapshot, FetchError> {
    let product = match serde_json::from_str::<ZaraAjaxResponse>(json_str) {
        Ok(parsed) => parsed.product.ok_or_else(|| {
            FetchError::ParseError("Yanıtta product alanı bulunamadı".to_string())
        })?,
        Err(full_err) => {
            if let Some(recovered) = extract_product_from_malformed_json(json_str) {
                recovered
            } else {
                return Err(FetchError::ParseError(format!(
                    "JSON ayrıştırma hatası: {full_err}"
                )));
            }
        }
    };

    let detail = product
        .detail
        .ok_or_else(|| FetchError::ParseError("Yanıtta product.detail alanı yok".to_string()))?;

    if detail.colors.is_empty() {
        return Err(FetchError::ParseError(
            "Ürün için renk/beden bilgisi bulunamadı".to_string(),
        ));
    }

    let wanted_v1 = extract_v1_param(product_url);
    let selected_color = wanted_v1
        .and_then(|v1| detail.colors.iter().find(|c| c.product_id == Some(v1)))
        .unwrap_or(&detail.colors[0]);

    let mut color_variants = Vec::with_capacity(detail.colors.len());
    let mut seen_pids = Vec::new();
    for (idx, c) in detail.colors.iter().enumerate() {
        let is_current = std::ptr::eq(c, selected_color);
        if let Some(pid) = c.product_id {
            if seen_pids.contains(&pid) {
                continue;
            }
            seen_pids.push(pid);
        } else if !is_current {
            continue;
        }
        let variant_url = if is_current {
            product_url.to_string()
        } else {
            build_color_variant_url(product_url, c.product_id.unwrap_or_default())
        };
        let cname = c
            .name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("#{}", idx + 1));
        let hex_code = normalize_color_hex(c.hex_code.as_deref(), &cname);
        color_variants.push(ColorVariant {
            product_id: c.product_id,
            name: cname,
            hex_code,
            url: variant_url,
            is_current,
        });
    }

    let image_urls = selected_color
        .xmedia
        .as_deref()
        .map(select_plain_image_urls)
        .unwrap_or_default();
    let image_url = image_urls.first().cloned();

    let color_price = selected_color
        .price
        .or_else(|| selected_color.sizes.iter().find_map(|s| s.price));

    let sizes: Vec<SizeInfo> = selected_color
        .sizes
        .iter()
        .map(|s| {
            let availability = SizeAvailability::from_raw(s.availability.as_deref().unwrap_or(""));
            let name = s.name.trim().to_string();
            SizeInfo {
                id: s.id,
                sku: s.sku,
                is_target_m: is_size_m(&name),
                name,
                status_key: availability.status_key().to_string(),
                status_label: availability.label_tr().to_string(),
                is_available: availability.is_available(),
                availability,
            }
        })
        .collect();

    if sizes.is_empty() {
        return Err(FetchError::ParseError(
            "Ürün beden listesi boş döndü".to_string(),
        ));
    }

    Ok(ProductSnapshot {
        product_url: product_url.to_string(),
        product_id: selected_color.product_id.or(product.id),
        name: product
            .name
            .unwrap_or_else(|| "Zara Ürünü".to_string())
            .trim()
            .to_string(),
        display_reference: detail
            .display_reference
            .or(detail.reference)
            .unwrap_or_else(|| "—".to_string()),
        color_name: selected_color
            .name
            .clone()
            .unwrap_or_else(|| "Standart".to_string()),
        color_variants,
        price_minor: color_price,
        price_formatted: format_price_for_url(color_price, product_url),
        image_url,
        image_urls,
        sizes,
        fetched_at: Local::now(),
    })
}

pub struct ZaraClient {
    client: Client,
}

impl ZaraClient {
    pub fn new() -> Result<Self, FetchError> {
        let mut default_headers = header::HeaderMap::new();
        default_headers.insert(
            header::USER_AGENT,
            header::HeaderValue::from_static(USER_AGENT),
        );
        default_headers.insert(
            header::ACCEPT_LANGUAGE,
            header::HeaderValue::from_static("tr-TR,tr;q=0.9,en-US;q=0.8,en;q=0.7"),
        );

        let client = Client::builder()
            .cookie_store(true)
            .default_headers(default_headers)
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| FetchError::Network(e.to_string()))?;

        Ok(Self { client })
    }

    pub async fn fetch_product(&self, product_url: &str) -> Result<ProductSnapshot, FetchError> {
        let now_ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let ajax_url = build_ajax_url(product_url, Some(now_ts))?;
        let origin = format!(
            "{}://{}",
            ajax_url.scheme(),
            ajax_url.host_str().unwrap_or("www.zara.com")
        );

        for attempt in 0..=2 {
            let resp = self
                .client
                .get(ajax_url.clone())
                .header(
                    header::ACCEPT,
                    "application/json, text/html, application/xhtml+xml;q=0.9, */*;q=0.8",
                )
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::PRAGMA, "no-cache")
                .header(header::REFERER, product_url)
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

            if status == 404 || status == 410 {
                return Err(FetchError::ProductNotFound(status));
            }

            if status == 403 || status == 429 || status == 503 {
                return Err(FetchError::RateLimitedOrBlocked {
                    status,
                    detail: "Erişim kısıtlandı, otomatik bekleme devreye alınıyor".to_string(),
                });
            }

            if status >= 400 {
                return Err(FetchError::Network(format!("HTTP {status}")));
            }

            let trimmed = body.trim_start();
            if trimmed.starts_with('{') {
                return parse_product_json(trimmed, product_url);
            }

            // Akamai Bot Manager interstitial challenge page -> solve PoW & retry with session cookies
            if let Some(challenge) = parse_akamai_interstitial(&body) {
                if attempt >= 2 {
                    return Err(FetchError::ChallengeFailed(
                        "Doğrulama tekrarlandı, bekleme uygulanıyor".to_string(),
                    ));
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
                    .header(header::REFERER, ajax_url.as_str())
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

                // Drain response body so HTTP keep-alive connections can be reused cleanly
                let _ = verify_resp.bytes().await;

                // Small human-like pause before retrying after PoW verification
                tokio::time::sleep(Duration::from_millis(350)).await;
                continue;
            }

            if let Some((delay_secs, refresh_target)) = parse_akamai_meta_refresh(&body) {
                if attempt >= 2 {
                    return Err(FetchError::ChallengeFailed(
                        "Yönlendirme doğrulaması tekrarlandı, bekleme uygulanıyor".to_string(),
                    ));
                }

                let wait = delay_secs.clamp(3, 6);
                tokio::time::sleep(Duration::from_secs(wait)).await;

                let refresh_url = ajax_url
                    .join(&refresh_target)
                    .map_err(|e| FetchError::ChallengeFailed(e.to_string()))?;

                let refresh_resp = self
                    .client
                    .get(refresh_url)
                    .header(
                        header::ACCEPT,
                        "application/json, text/html, application/xhtml+xml;q=0.9, */*;q=0.8",
                    )
                    .header(header::CACHE_CONTROL, "no-cache")
                    .header(header::PRAGMA, "no-cache")
                    .header(header::REFERER, ajax_url.as_str())
                    .send()
                    .await
                    .map_err(|e| FetchError::ChallengeFailed(e.to_string()))?;

                let r_status = refresh_resp.status().as_u16();
                let r_body = refresh_resp
                    .text()
                    .await
                    .map_err(|e| FetchError::ChallengeFailed(e.to_string()))?;

                if r_status == 403 || r_status == 429 || r_status == 503 {
                    return Err(FetchError::RateLimitedOrBlocked {
                        status: r_status,
                        detail: "Yönlendirme sonrası erişim kısıtlandı".to_string(),
                    });
                }

                let r_trimmed = r_body.trim_start();
                if r_trimmed.starts_with('{') {
                    return parse_product_json(r_trimmed, product_url);
                }

                continue;
            }

            if body.to_ascii_lowercase().contains("access denied") {
                return Err(FetchError::RateLimitedOrBlocked {
                    status,
                    detail: "Akamai Access Denied".to_string(),
                });
            }

            return Err(FetchError::ParseError(
                "Beklenmeyen yanıt biçimi (JSON değil)".to_string(),
            ));
        }

        Err(FetchError::ChallengeFailed(
            "Doğrulama tamamlanamadı".to_string(),
        ))
    }
}

#[derive(Debug, Deserialize)]
struct ZaraAjaxResponse {
    product: Option<ZaraProduct>,
}

#[derive(Debug, Deserialize)]
struct ZaraProduct {
    id: Option<u64>,
    name: Option<String>,
    detail: Option<ZaraProductDetail>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaraProductDetail {
    reference: Option<String>,
    display_reference: Option<String>,
    #[serde(default)]
    colors: Vec<ZaraColor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaraColor {
    product_id: Option<u64>,
    name: Option<String>,
    hex_code: Option<String>,
    price: Option<u64>,
    xmedia: Option<Vec<ZaraMedia>>,
    #[serde(default)]
    sizes: Vec<ZaraSize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaraMediaExtraInfo {
    background_color: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ZaraMedia {
    #[serde(rename = "type")]
    media_type: Option<String>,
    kind: Option<String>,
    name: Option<String>,
    extra_info: Option<ZaraMediaExtraInfo>,
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ZaraSize {
    id: Option<u64>,
    sku: Option<u64>,
    name: String,
    availability: Option<String>,
    price: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_akamai_interstitial_html() {
        let html = r#"<!DOCTYPE html><html><head><script> var i = 1797960748; var j = i + Number("9405" + "61185"); </script></head><body><script>xhr.open("POST", "/_sec/verify?provider=interstitial", false); xhr.send(JSON.stringify({"bm-verify": "AAQAAAAO/////testToken123", "pow": j}));</script></body></html>"#;
        let challenge = parse_akamai_interstitial(html).expect("should parse challenge");
        assert_eq!(challenge.bm_verify, "AAQAAAAO/////testToken123");
        assert_eq!(challenge.pow, 1797960748 + 940561185);
    }

    #[test]
    fn parses_interstitial_with_subtraction_and_single_quotes() {
        let html = r#"<script>let x = 500000; const y = x - Number('12' + '345');</script>/_sec/verify?provider=interstitial "bm-verify": "tok_abc""#;
        let challenge = parse_akamai_interstitial(html).expect("should parse subtraction");
        assert_eq!(challenge.pow, 500000 - 12345);
        assert_eq!(challenge.bm_verify, "tok_abc");
    }

    #[test]
    fn ignores_non_interstitial_html() {
        assert!(parse_akamai_interstitial("<html><body>Hello</body></html>").is_none());
    }

    #[test]
    fn parses_akamai_meta_refresh_variants() {
        let html_double = r#"<html><head><META HTTP-EQUIV="Refresh" CONTENT="5; URL='/tr/tr/test.html?ajax=true&amp;v1=123'"></head></html>"#;
        assert_eq!(
            parse_akamai_meta_refresh(html_double),
            Some((5, "/tr/tr/test.html?ajax=true&v1=123".to_string()))
        );

        let html_single = r#"<meta content='3;url=https://www.zara.com/tr/tr/item.html?a=1&amp;b=2' http-equiv='refresh' />"#;
        assert_eq!(
            parse_akamai_meta_refresh(html_single),
            Some((
                3,
                "https://www.zara.com/tr/tr/item.html?a=1&b=2".to_string()
            ))
        );

        let html_unquoted_url =
            r#"<meta http-equiv="refresh" content="4; URL=/_sec/verify?foo=1&amp;bar=2">"#;
        assert_eq!(
            parse_akamai_meta_refresh(html_unquoted_url),
            Some((4, "/_sec/verify?foo=1&bar=2".to_string()))
        );

        assert_eq!(
            parse_akamai_meta_refresh("<html><meta charset=\"utf-8\"></html>"),
            None
        );
    }

    #[test]
    fn builds_ajax_url_cleanly_without_duplicates() {
        let u = build_ajax_url(
            "https://www.zara.com/tr/tr/item-p04341741.html?v1=609450316&ajax=true&_=111",
            Some(999),
        )
        .unwrap();
        assert_eq!(
            u.as_str(),
            "https://www.zara.com/tr/tr/item-p04341741.html?v1=609450316&ajax=true&_=999"
        );
    }

    const TEST_PRODUCT_URL: &str =
        "https://www.zara.com/tr/tr/sample-jacket-p04341741.html?v1=609450316";

    #[test]
    fn prefers_plain_white_background_product_image_over_model_photo() {
        let media = vec![
            ZaraMedia {
                media_type: Some("image".to_string()),
                kind: Some("full".to_string()),
                name: Some("model-1".to_string()),
                extra_info: None,
                url: Some("https://static.zara.net/model-full.jpg?w={width}".to_string()),
            },
            ZaraMedia {
                media_type: Some("image".to_string()),
                kind: Some("plain".to_string()),
                name: Some("coat-p".to_string()),
                extra_info: Some(ZaraMediaExtraInfo {
                    background_color: Some("#FFFFFF".to_string()),
                }),
                url: Some("https://static.zara.net/coat-p.jpg?w={width}".to_string()),
            },
            ZaraMedia {
                media_type: Some("video".to_string()),
                kind: Some("plain".to_string()),
                name: Some("clip".to_string()),
                extra_info: None,
                url: Some("https://static.zara.net/clip.mp4".to_string()),
            },
        ];
        assert_eq!(
            select_image_url(&media).as_deref(),
            Some("https://static.zara.net/coat-p.jpg?w=900")
        );
    }

    #[test]
    fn formats_try_prices_correctly() {
        assert_eq!(format_price_try(Some(429000)), "4.290,00 TL");
        assert_eq!(format_price_try(Some(99950)), "999,50 TL");
        assert_eq!(format_price_try(Some(123456789)), "1.234.567,89 TL");
        assert_eq!(format_price_try(None), "—");
    }

    #[test]
    fn parses_zara_product_json_and_selects_matching_v1_color() {
        let sample = r#"{
            "product": {
                "id": 609433159,
                "name": "ÇİFT TARAFLI SUNİ KÜRK CEKET",
                "detail": {
                    "displayReference": "4341/741",
                    "colors": [
                        {
                            "productId": 111111,
                            "name": "Ekru",
                            "price": 399000,
                            "sizes": [
                                {"id": 1, "sku": 100, "name": "M", "availability": "in_stock"}
                            ]
                        },
                        {
                            "productId": 609450316,
                            "name": "Siyah",
                            "price": 429000,
                            "xmedia": [{"url": "https://static.zara.net/img.jpg?w={width}"}],
                            "sizes": [
                                {"id": 1, "sku": 607617920, "name": "XS", "availability": "coming_soon"},
                                {"id": 2, "sku": 607617921, "name": "S", "availability": "low_on_stock"},
                                {"id": 3, "sku": 607617922, "name": "M", "availability": "in_stock"},
                                {"id": 4, "sku": 607617923, "name": "L", "availability": "out_of_stock"}
                            ]
                        }
                    ]
                }
            }
        }"#;

        let snap = parse_product_json(sample, TEST_PRODUCT_URL).expect("valid snapshot");
        assert_eq!(snap.color_name, "Siyah");
        assert_eq!(snap.color_variants.len(), 2);
        assert_eq!(snap.color_variants[0].name, "Ekru");
        assert!(!snap.color_variants[0].is_current);
        assert!(snap.color_variants[0].url.contains("v1=111111"));
        assert!(snap.color_variants[1].is_current);
        assert_eq!(snap.price_formatted, "4.290,00 TL");
        assert_eq!(snap.display_reference, "4341/741");
        assert_eq!(
            snap.image_url.as_deref(),
            Some("https://static.zara.net/img.jpg?w=900")
        );
        assert_eq!(snap.sizes.len(), 4);
        assert!(!snap.sizes[0].is_available); // XS coming_soon
        assert!(snap.sizes[1].is_available); // S low_on_stock
        assert!(snap.sizes[2].is_available && snap.sizes[2].is_target_m); // M in_stock
        assert!(!snap.sizes[3].is_available); // L out_of_stock
    }

    #[test]
    fn rejects_empty_sizes_json() {
        let sample = r#"{"product":{"id":1,"name":"Test","detail":{"colors":[{"productId":1,"name":"Siyah","sizes":[]}]}}}"#;
        assert!(parse_product_json(sample, TEST_PRODUCT_URL).is_err());
    }

    #[test]
    fn parses_product_even_when_unrelated_mkspots_has_malformed_quotes() {
        let malformed_prefix = r#"{"mkSpots":{"ESpot_WebCommonScripts":{"content":"<script type="text/javascript">var a="b";</script>"}},"product":{"id":609433159,"name":"ÇİFT TARAFLI SUNİ KÜRK CEKET","detail":{"displayReference":"4341/741","colors":[{"productId":609450316,"name":"Siyah","price":429000,"xmedia":[{"type":"video","url":"https://static.zara.net/clip.mp4"},{"type":"image","url":"https://static.zara.net/img.jpg?w={width}"}],"sizes":[{"name":"M","availability":"in_stock"}]}]}}}"#;
        let snap = parse_product_json(malformed_prefix, TEST_PRODUCT_URL)
            .expect("should recover product object despite malformed mkSpots");
        assert_eq!(snap.name, "ÇİFT TARAFLI SUNİ KÜRK CEKET");
        assert_eq!(
            snap.image_url.as_deref(),
            Some("https://static.zara.net/img.jpg?w=900")
        );
        assert!(snap.sizes[0].is_available && snap.sizes[0].is_target_m);
    }

    #[test]
    fn parses_akamai_pow_with_three_concatenated_parts_and_single_quoted_verify() {
        let html = r#"<script>var a = 1000; var b = a + Number("12" + "34" + "56");</script>/_sec/verify?provider=interstitial 'bm-verify': 'tok_xyz'"#;
        let challenge = parse_akamai_interstitial(html).expect("should parse 3-part PoW");
        assert_eq!(challenge.pow, 1000 + 123456);
        assert_eq!(challenge.bm_verify, "tok_xyz");
    }

    #[test]
    fn parses_akamai_pow_with_unquoted_numeric_literal() {
        let html = r#"<script>var a = 2000; var b = a + Number(4200);</script>/_sec/verify?provider=interstitial "bm-verify": "tok_num""#;
        let challenge = parse_akamai_interstitial(html).expect("should parse unquoted numeric PoW");
        assert_eq!(challenge.pow, 6200);
        assert_eq!(challenge.bm_verify, "tok_num");
    }

    #[test]
    fn recovers_real_product_object_even_when_earlier_product_tokens_appear_in_malformed_prefix() {
        let tricky = r#"{"mkSpots":{"bad":"<div data-kind="product">x</div>","meta":{"a":1}},"pageType":"product","product":null,"product":{"id":609433159,"name":"ÇİFT TARAFLI SUNİ KÜRK CEKET","detail":{"displayReference":"4341/741","colors":[{"productId":609450316,"name":"Siyah","price":429000,"xmedia":[{"type":"image","url":"//static.zara.net/img.jpg?w={width}"}],"sizes":[{"name":"M","availability":"in_stock"}]}]}}}"#;
        let snap = parse_product_json(tricky, TEST_PRODUCT_URL)
            .expect("should skip fake product tokens and parse real product object");
        assert_eq!(snap.name, "ÇİFT TARAFLI SUNİ KÜRK CEKET");
        assert_eq!(
            snap.image_url.as_deref(),
            Some("https://static.zara.net/img.jpg?w=900")
        );
        assert!(snap.sizes[0].is_available && snap.sizes[0].is_target_m);
    }
}

```

## .\tests\integration_tests.rs
```
use zara_stock_checker::monitor::{compute_next_delay_secs, StockTracker, MAX_BACKOFF_SECS};
use zara_stock_checker::zara::{
    build_ajax_url, format_price_for_url, is_size_m, parse_product_json, FetchError,
    SizeAvailability, SizeInfo, ZaraClient,
};

const SAMPLE_URL_TR: &str = "https://www.zara.com/tr/tr/sample-jacket-p0001001.html?v1=999";

#[test]
fn size_m_matching_handles_edge_cases_strictly() {
    assert!(is_size_m("M"));
    assert!(is_size_m("m"));
    assert!(is_size_m(" M "));
    assert!(!is_size_m("M/L"));
    assert!(!is_size_m("S-M"));
    assert!(!is_size_m("XS"));
    assert!(!is_size_m("XXL"));
    assert!(!is_size_m(""));
}

#[test]
fn formats_prices_for_multiple_zara_regions() {
    assert_eq!(
        format_price_for_url(Some(429000), "https://www.zara.com/tr/tr/item.html"),
        "4.290,00 TL"
    );
    assert_eq!(
        format_price_for_url(Some(12990), "https://www.zara.com/us/en/item.html"),
        "$129.90"
    );
    assert_eq!(
        format_price_for_url(Some(7999), "https://www.zara.com/uk/en/item.html"),
        "£79.99"
    );
    assert_eq!(
        format_price_for_url(Some(8995), "https://www.zara.com/es/en/item.html"),
        "89,95 €"
    );
    assert_eq!(
        format_price_for_url(Some(129995), "https://www.zara.com/es/en/item.html"),
        "1.299,95 €"
    );
}

#[test]
fn fetch_error_localized_messages_switch_between_tr_and_en() {
    let err = FetchError::RateLimitedOrBlocked {
        status: 429,
        detail: "limit".to_string(),
    };
    assert!(err.display_localized("tr").contains("429"));
    assert!(err.display_localized("en").contains("HTTP 429"));
    assert!(err.display_localized("en").contains("backoff"));
}

#[test]
fn invalid_url_and_corrupt_json_fail_gracefully() {
    assert!(build_ajax_url("not-a-url", None).is_err());
    assert!(parse_product_json("", SAMPLE_URL_TR).is_err());
    assert!(parse_product_json("<html>Access Denied</html>", SAMPLE_URL_TR).is_err());
    assert!(parse_product_json("{}", SAMPLE_URL_TR).is_err());
    assert!(parse_product_json(r#"{"product":{"detail":{"colors":[]}}}"#, SAMPLE_URL_TR).is_err());
}

#[test]
fn falls_back_to_first_color_and_size_level_price_when_v1_missing() {
    let json = r#"{
        "product": {
            "id": 123,
            "name": "TEST CEKET",
            "detail": {
                "reference": "0001/001",
                "colors": [{
                    "productId": 999,
                    "name": "Bej",
                    "sizes": [
                        {"name": "M", "availability": "back_soon", "price": 199500}
                    ]
                }]
            }
        }
    }"#;
    let snap = parse_product_json(json, "https://www.zara.com/tr/tr/test-p0001001.html").unwrap();
    assert_eq!(snap.color_name, "Bej");
    assert_eq!(snap.display_reference, "0001/001");
    assert_eq!(snap.price_formatted, "1.995,00 TL");
    assert_eq!(snap.sizes.len(), 1);
    assert!(!snap.sizes[0].is_available);
    assert_eq!(snap.sizes[0].availability, SizeAvailability::BackSoon);
}

#[test]
fn stock_tracker_handles_empty_sizes_and_multi_target_sizes_without_duplicate_spam() {
    let targets = vec!["M".to_string(), "L".to_string()];
    let mut tracker = StockTracker::new();
    let empty_diff = tracker.evaluate(&[], &targets);
    assert!(!empty_diff.trigger_target_red_alert);
    assert!(empty_diff.newly_available_other_sizes.is_empty());

    let mk = |name: &str, av: SizeAvailability| SizeInfo {
        id: None,
        sku: None,
        name: name.to_string(),
        status_key: av.status_key().to_string(),
        status_label: av.label_tr().to_string(),
        is_available: av.is_available(),
        is_target_m: is_size_m(name),
        availability: av,
    };

    // ComingSoon -> LowOnStock triggers alert for M
    let d1 = tracker.evaluate(&[mk("M", SizeAvailability::LowOnStock)], &targets);
    assert!(d1.trigger_target_red_alert);
    assert_eq!(d1.newly_available_target_sizes, vec!["M".to_string()]);

    // LowOnStock -> InStock stays available, no duplicate trigger
    let d2 = tracker.evaluate(&[mk("M", SizeAvailability::InStock)], &targets);
    assert!(!d2.trigger_target_red_alert);
    assert!(d2.target_currently_available);

    // Second target size L comes in stock -> triggers alert for L only
    let d3 = tracker.evaluate(
        &[
            mk("M", SizeAvailability::InStock),
            mk("L", SizeAvailability::InStock),
        ],
        &targets,
    );
    assert!(d3.trigger_target_red_alert);
    assert_eq!(d3.newly_available_target_sizes, vec!["L".to_string()]);
}

#[test]
fn delay_computation_never_overflows_or_drops_below_safe_floor() {
    assert!(compute_next_delay_secs(0, 0) >= 24);
    assert!(compute_next_delay_secs(10_000, 0) <= 720);
    assert!(compute_next_delay_secs(45, u32::MAX) <= MAX_BACKOFF_SECS);
}

#[test]
fn fetch_error_session_reset_policy_matches_block_and_challenge_errors() {
    assert!(FetchError::RateLimitedOrBlocked {
        status: 403,
        detail: "blocked".to_string(),
    }
    .should_reset_session());
    assert!(FetchError::ChallengeFailed("pow failed".to_string()).should_reset_session());
    assert!(!FetchError::Network("timeout".to_string()).should_reset_session());
    assert!(!FetchError::ParseError("bad json".to_string()).should_reset_session());
    assert!(!FetchError::ProductNotFound(404).should_backoff());
    assert!(!FetchError::ProductNotFound(404).should_reset_session());
    assert!(FetchError::ProductNotFound(404)
        .display_localized("en")
        .contains("404"));
}

#[test]
fn stock_tracker_does_not_miss_restock_after_temporary_omission_or_empty_poll() {
    let targets = vec!["M".to_string()];
    let mk = |name: &str, av: SizeAvailability| SizeInfo {
        id: None,
        sku: None,
        name: name.to_string(),
        status_key: av.status_key().to_string(),
        status_label: av.label_tr().to_string(),
        is_available: av.is_available(),
        is_target_m: is_size_m(name),
        availability: av,
    };

    let mut tracker = StockTracker::new();
    let d1 = tracker.evaluate(
        &[
            mk("S", SizeAvailability::OutOfStock),
            mk("M", SizeAvailability::InStock),
        ],
        &targets,
    );
    assert!(d1.trigger_target_red_alert);

    // Empty poll should not corrupt state
    let d_empty = tracker.evaluate(&[], &targets);
    assert!(!d_empty.trigger_target_red_alert);

    // Next poll still has M in stock -> no duplicate spam
    let d_same = tracker.evaluate(
        &[
            mk("S", SizeAvailability::OutOfStock),
            mk("M", SizeAvailability::InStock),
        ],
        &targets,
    );
    assert!(!d_same.trigger_target_red_alert);

    // Zara omits M completely when sold out
    let d_omitted = tracker.evaluate(&[mk("S", SizeAvailability::OutOfStock)], &targets);
    assert!(!d_omitted.target_currently_available);

    // M returns -> MUST trigger red alert again
    let d_restocked = tracker.evaluate(
        &[
            mk("S", SizeAvailability::OutOfStock),
            mk("M", SizeAvailability::LowOnStock),
        ],
        &targets,
    );
    assert!(d_restocked.trigger_target_red_alert);
}

/// Optional live integration test. Set `ZARA_TEST_URL` and run:
/// `cargo test -- --ignored live_zara_client_fetches_product`
#[tokio::test]
#[ignore = "requires network access and a live ZARA_TEST_URL"]
async fn live_zara_client_fetches_product() {
    let url = std::env::var("ZARA_TEST_URL").expect("set ZARA_TEST_URL to a live zara.com URL");
    let client = ZaraClient::new().expect("client creation");

    let snap = client
        .fetch_product(&url)
        .await
        .expect("live Zara product fetch should succeed");
    println!("NAME={} REF={} COLOR={} PRICE={:?}", snap.name, snap.display_reference, snap.color_name, snap.price_formatted);
    println!("IMAGES={:#?}", snap.image_urls);
    println!("SIZES={:?}", snap.sizes.iter().map(|s| (&s.name, &s.status_key)).collect::<Vec<_>>());
    assert!(!snap.name.is_empty());
    assert!(!snap.sizes.is_empty());
    assert!(snap
        .image_url
        .as_deref()
        .map(|u| u.starts_with("https://"))
        .unwrap_or(false));
}

```

## .\Cargo.toml
```
[package]
name = "zara-stock-checker"
version = "1.0.4"
edition = "2021"
description = "Unofficial desktop stock checker for Zara with plain product galleries, multi-size critical alerts, price history, and system tray"
license = "MIT"

[dependencies]
chrono = { version = "0.4", features = ["serde"] }
open = "5"
rand = "0.8"
regex = "1"
reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "cookies", "gzip", "brotli", "deflate", "json"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tao = "0.30"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "time", "sync"] }
tray-icon = "0.19"
url = "2"
wry = "0.47"

[target.'cfg(windows)'.dependencies]
windows-sys = { version = "0.59", features = [
    "Win32_Foundation",
    "Win32_Globalization",
    "Win32_Security",
    "Win32_System_Diagnostics_Debug",
    "Win32_System_Power",
    "Win32_System_Threading",
    "Win32_UI_WindowsAndMessaging",
] }

[profile.release]
opt-level = 3
lto = true
codegen-units = 1
strip = true

```

## .\build.rs
```
fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app-logo.ico");

    #[cfg(target_os = "windows")]
    {
        use std::path::{Path, PathBuf};
        use std::process::Command;

        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
        let res_path = out_dir.join("app.res");

        if let Some(rc_exe) = find_windows_rc_exe() {
            let status = Command::new(&rc_exe)
                .args([
                    "/nologo",
                    "/fo",
                    res_path.to_str().expect("res path"),
                    "assets/app.rc",
                ])
                .status()
                .expect("failed to execute rc.exe");
            assert!(status.success(), "rc.exe failed to compile assets/app.rc");
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        } else {
            println!(
                "cargo:warning=Windows SDK rc.exe not found; executable icon resource skipped"
            );
        }

        fn find_windows_rc_exe() -> Option<PathBuf> {
            // 1. Respect explicit RC_EXE override if provided.
            if let Ok(explicit) = std::env::var("RC_EXE") {
                let p = PathBuf::from(explicit);
                if p.exists() {
                    return Some(p);
                }
            }

            // 2. Scan standard Windows Kits 10 bin directory and pick the newest SDK version.
            let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
            if let Ok(entries) = std::fs::read_dir(kits_bin) {
                let mut candidates: Vec<(Vec<u32>, PathBuf)> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let parts: Vec<u32> = name
                            .split('.')
                            .filter_map(|s| s.parse::<u32>().ok())
                            .collect();
                        if parts.is_empty() {
                            return None;
                        }
                        let x64 = entry.path().join("x64").join("rc.exe");
                        if x64.exists() {
                            return Some((parts, x64));
                        }
                        let x86 = entry.path().join("x86").join("rc.exe");
                        if x86.exists() {
                            return Some((parts, x86));
                        }
                        None
                    })
                    .collect();

                candidates.sort_by(|a, b| b.0.cmp(&a.0));
                if let Some((_, path)) = candidates.into_iter().next() {
                    return Some(path);
                }
            }

            // 3. Fallback to rc.exe on PATH.
            Command::new("where")
                .arg("rc.exe")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .map(|line| PathBuf::from(line.trim()))
                })
                .filter(|p| p.exists())
        }
    }
}

```

## .\AGENTS.md
```
# Zara Stock Checker — Proje Kuralları

## Tasarım Kalitesi (Anti-AI-Slop)
- Arayüz tasarımlarında sade, modern ve editoryal bir masaüstü dili kullan: dengeli boşluk, ince `1px` çerçeveler, projeye uygun sınırlı bir renk paleti ve sayılarda `tabular-nums`.
- Gereksiz neon gradyanlar, kalabalık KPI kutuları, aşırı efekt veya emoji yığınlarından kaçın.
- Üst çubukta veya kartlarda parlayan yeşil **"Takip Ediliyor" / "Live" / "Active" / "Online"** tarzı AI-slop durum rozetleri ve yanıp sönen nokta efektleri kullanma; gerekli durum bilgisini sade, düşük kontrastlı düz metin olarak göster.
- Arayüz tasarımı ve revizyonlarında Stitch kullan; Stitch CLI kuruluysa CLI ile, değilse `StitchMCP` araçlarıyla devam et.

## GitHub Yayın ve Açık Kaynak Hijyeni
- Repoda gerçek Zara logosu, sabit örnek/kişisel ürün veya kişisel test verisi (ör. özel `ntfy` konu adları, webhook URL'leri) bulundurma.
- `.gitignore`, MIT `LICENSE`, resmi olmayan/yasal uyarı metni ve geliştiricinin makinesine bağımlı olmayan dinamik build yapılandırması (`build.rs` içinde otomatik `rc.exe` tespiti) korunsun.
- Her zaman canlı veriyi (siteden çekilen ürün görselleri, renk, bölgesel fiyat ve bedenler) göster; veri yokken veya yüklenirken sabit bir ürün yerine nötr placeholder kullan.

## Dil ve Kullanıcı Deneyimi
- Uygulama Windows sistem dilini otomatik algılar (Türkçeyse `tr`, değilse `en`) ve arayüzde anında değiştirilebilir `TR | EN` seçeneği sunar.
- Görsel işleme (arkaplan temizleme vb.) veya UI iyileştirmelerini ekran görüntüsü alarak bizzat kontrol etmeden "kusursuz/tamamlandı" diye sunma.
- Yeni bir özellik eklenirken benzer açık kaynak Zara stok takip uygulamalarının yaygın hatalarını (sabit aralıkla bloklanma, gereksiz tekrar istek, bağlantı hatasını stok yok sanma) dikkate al.

## İletişim Tarzı
- Teknik bir araç veya derleme detayı (ör. `rc.exe`, Windows SDK, LTO) kullanıldığında jargonla geçiştirme; hem mantıklı çözümü uygula hem de ne işe yaradığını sade bir dille kısaca açıkla.

```

## .\README.md
```
<p align="center">
  <img src="assets/app-logo.png" width="108" alt="Zara Stock Checker logo" />
</p>

<h1 align="center">Zara Stock Checker v1.0.4</h1>

<p align="center">
  Unofficial desktop stock monitor for <strong>Zara</strong> built with <strong>Rust + WebView2</strong>.<br />
  Plain cutout image gallery · Multi-product &amp; color watchlist · Price drop alerts · System tray · TR / EN
</p>

---

> **Disclaimer / Yasal Uyarı:** This project is an independent, unofficial open-source tool created for personal use. It is **not** affiliated with, endorsed by, or connected to Zara or Inditex. Please use reasonable check intervals to avoid placing unnecessary load on servers.

---

## Features

- **Multi-Product Watchlist:** Track multiple Zara products and colors at once. Requests run sequentially with randomized jitter to avoid rate limits. (Other Inditex brands use a different API and are not supported yet.)
- **Plain White-Background Cutout Stage:** Selects only plain studio product shots (`kind: "plain"`), removes the light studio background with an adaptive studio-surface & alpha-matting cutout algorithm, and lets you browse shots with `‹ / ›` arrows.
- **Multi-Size Critical Red Alerts:** Click any size to toggle it as a full-screen crimson alert target. Other sizes trigger a quiet toast notification.
- **Price History & Drop Alerts:** Tracks price changes per watched item (last 30 points) and notifies when a product gets cheaper.
- **Smart Item Actions:** Per-item **Pause / Resume**, **Snooze 30m**, **Mark Purchased**, **Copy Link**, and **Remove**.
- **System Tray & Start Minimized:** Closing the window hides it quietly to the Windows system tray so monitoring keeps running in the background.
- **Maintenance & Reliability:** One-click **Clear Cache** (clears in-memory images and WebView2 fallback profile), session diagnostics/health stats, optional **GitHub Release update check**, Akamai interstitial recovery, exponential backoff, and sleep prevention.
- **Automatic TR / EN Localization:** Detects Windows system language automatically (`tr` or `en`) with an instant `TR | EN` switcher in the top bar.

## Build & Run (Windows)

```powershell
cargo run --release
```

### Tests

```powershell
cargo test
```

### Windows SmartScreen Note

Unsigned Windows `.exe` builds published independently may trigger a **Microsoft Defender SmartScreen** warning until they are signed with a paid Code Signing Certificate or build download reputation. You can always verify or compile directly from source above with `cargo build --release`.

## License

[MIT](LICENSE)

```

