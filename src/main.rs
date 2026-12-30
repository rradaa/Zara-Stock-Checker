#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    app_data_dir, is_valid_zara_url, normalize_hhmm, normalize_language, normalize_target_sizes,
    normalize_theme, normalize_watchlist_sort, sanitize_short_text, AppConfig, PricePoint,
    WatchedItem,
};
use zara_stock_checker::monitor::{
    compute_adaptive_delay_secs, AdaptiveScheduler, ItemScheduleInput, LatencyEstimator,
    SchedulerDecision, StockTracker, ALLOWED_INTERVALS,
};
use zara_stock_checker::notify_remote::{
    is_valid_webhook_url, normalize_ntfy_topic, send_remote_notification_localized,
};
use zara_stock_checker::power;
use zara_stock_checker::zara::{
    build_ajax_url, detect_inditex_brand, extract_v1_param, parse_product_json, ColorVariant,
    FetchError, ProductSnapshot, RegionCompareResult, SizeInfo, StoreStockResult, ZaraClient,
};

#[cfg(windows)]
fn clipboard_sequence_number() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
fn clipboard_sequence_number() -> u32 {
    0
}

#[cfg(windows)]
fn read_windows_clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let max_units = GlobalSize(handle) / std::mem::size_of::<u16>();
            if max_units == 0 {
                return None;
            }
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let slice_len = max_units.min(1024);
            let slice = std::slice::from_raw_parts(ptr, slice_len);
            let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice_len);
            let text = String::from_utf16_lossy(&slice[..nul_pos]);
            let _ = GlobalUnlock(handle);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn read_windows_clipboard_text() -> Option<String> {
    None
}

fn spawn_clipboard_watcher(
    rt_handle: &tokio::runtime::Handle,
    state: Arc<Mutex<SharedAppState>>,
    proxy: EventLoopProxy<UserEvent>,
) {
    #[cfg(windows)]
    rt_handle.spawn(async move {
        let mut last_seq = clipboard_sequence_number();
        let mut ticker = tokio::time::interval(Duration::from_millis(1200));
        loop {
            ticker.tick().await;
            let enabled = lock_state(&state).config.clipboard_watcher;
            let seq = clipboard_sequence_number();
            if seq == last_seq {
                continue;
            }
            if !enabled {
                last_seq = seq;
                continue;
            }
            let Some(raw) = read_windows_clipboard_text() else {
                // Only advance seq if clipboard doesn't currently hold text (so locked clipboard retries next tick)
                if unsafe { windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable(13) } == 0 {
                    last_seq = seq;
                }
                continue;
            };
            last_seq = seq;
            let trimmed = raw.trim().to_string();
            if trimmed.len() > 512 || !is_valid_zara_url(&trimmed) {
                continue;
            }
            let changed = {
                let mut s = lock_state(&state);
                let already_tracked = s
                    .config
                    .watchlist
                    .iter()
                    .any(|w| is_same_product_variant(&w.url, &trimmed));
                let dismissed = s.dismissed_clipboard_urls.contains(&trimmed);
                let same_current = s.clipboard_suggestion.as_deref() == Some(trimmed.as_str());
                if !already_tracked && !dismissed && !same_current {
                    s.clipboard_suggestion = Some(trimmed);
                    true
                } else {
                    false
                }
            };
            if changed {
                let _ = proxy.send_event(UserEvent::SyncUi);
            }
        }
    });
    #[cfg(not(windows))]
    {
        let _ = (rt_handle, state, proxy);
    }
}

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_LOGO_PNG: &[u8] = include_bytes!("../assets/app-logo.png");
const APP_LOGO_MONO_PNG: &[u8] = include_bytes!("../assets/app-logo-mono.png");
const APP_LOGO_WHITE_PNG: &[u8] = include_bytes!("../assets/app-logo-white.png");
const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../assets/app-logo-64.rgba");
const DEFAULT_GITHUB_REPO: &str = "rradaa/Zara-Stock-Checker";
const MANUAL_CHECK_COOLDOWN_SECS: u64 = 5;
const WEBVIEW_FALLBACK_TIMEOUT_SECS: u64 = 18;
const WATCHDOG_ERROR_THRESHOLD: u32 = 4;
const MAX_CACHED_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_GALLERY_CACHE_PER_ITEM: usize = 6;
const MAX_TOTAL_IMAGE_CACHE_BYTES: usize = 48 * 1024 * 1024;
const MAX_CONCURRENT_IMAGE_DOWNLOADS: usize = 3;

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

struct CachedGallery {
    images: Vec<CachedProductImage>,
    byte_size: usize,
    last_access: AtomicU64,
}

struct BoundedImageCache {
    entries: HashMap<String, CachedGallery>,
    total_bytes: usize,
    max_bytes: usize,
    access_clock: AtomicU64,
}

impl BoundedImageCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes,
            access_clock: AtomicU64::new(1),
        }
    }

    fn get(&self, item_id: &str, idx: usize) -> Option<CachedProductImage> {
        let gallery = self.entries.get(item_id)?;
        let tick = self.access_clock.fetch_add(1, Ordering::Relaxed);
        gallery.last_access.store(tick, Ordering::Relaxed);
        gallery.images.get(idx).cloned()
    }

    fn insert(
        &mut self,
        item_id: String,
        images: Vec<CachedProductImage>,
        protect_id: Option<&str>,
    ) -> Vec<String> {
        if let Some(old) = self.entries.remove(&item_id) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_size);
        }
        let byte_size: usize = images.iter().map(|img| img.bytes.len()).sum();
        let tick = self.access_clock.fetch_add(1, Ordering::Relaxed);
        self.total_bytes = self.total_bytes.saturating_add(byte_size);
        self.entries.insert(
            item_id.clone(),
            CachedGallery {
                images,
                byte_size,
                last_access: AtomicU64::new(tick),
            },
        );

        let mut evicted = Vec::new();
        while self.total_bytes > self.max_bytes {
            let victim = self
                .entries
                .iter()
                .filter(|(k, _)| {
                    k.as_str() != item_id.as_str()
                        && protect_id.map(|p| k.as_str() != p).unwrap_or(true)
                })
                .min_by_key(|(_, g)| g.last_access.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone());
            let Some(victim_id) = victim else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_id) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
                evicted.push(victim_id);
            }
        }
        evicted
    }

    fn remove(&mut self, item_id: &str) {
        if let Some(removed) = self.entries.remove(item_id) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }
}

type ImageCacheMap = Arc<RwLock<BoundedImageCache>>;

fn read_image_cache(cache: &ImageCacheMap) -> RwLockReadGuard<'_, BoundedImageCache> {
    cache.read().unwrap_or_else(|p| p.into_inner())
}

fn write_image_cache(cache: &ImageCacheMap) -> RwLockWriteGuard<'_, BoundedImageCache> {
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
                .tcp_nodelay(true)
                .tcp_keepalive(Duration::from_secs(30))
                .pool_idle_timeout(Duration::from_secs(60))
                .pool_max_idle_per_host(4)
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
                        let _ = c.save_owned();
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
    proxy: &EventLoopProxy<UserEvent>,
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
        let _ = proxy.send_event(UserEvent::QuitApp);
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = (current_exe, proxy);
        Err("Auto-install is only supported on Windows".to_string())
    }
}

#[derive(Deserialize)]
struct FallbackIpcMessage {
    url: String,
    body: String,
}

struct FallbackPending {
    req_id: u64,
    expected_path: String,
    tx: oneshot::Sender<Result<String, String>>,
}

#[derive(Debug)]
enum UserEvent {
    SyncUi,
    CountdownTick,
    ForceSyncUi,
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
    CancelFallbackFetch {
        req_id: u64,
    },
    ResetFallbackBrowser,
    FetchViaWebView {
        req_id: u64,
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
    ToggleClipboardWatcher,
    AcceptClipboardSuggestion,
    DismissClipboardSuggestion,
    ReorderPinnedItem {
        source_id: String,
        target_id: String,
        after: bool,
    },
    CompareRegions,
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
    has_target_in_stock: bool,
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
    clipboard_watcher: bool,
    clipboard_suggestion: Option<String>,
    region_compare_loading: bool,
    region_compare_result: Option<RegionCompareResult>,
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
    store_stock_loading_items: HashSet<String>,
    store_stock_results: HashMap<String, StoreStockResult>,
    store_stock_errors: HashMap<String, String>,
    image_count_by_item: HashMap<String, usize>,
    attempted_image_urls: HashMap<String, Vec<String>>,
    image_seq_by_item: HashMap<String, u64>,
    image_seq_counter: u64,
    cache_generation: u64,
    invalidated_trackers: HashSet<String>,
    update_available: Option<(String, String, Option<String>)>,
    update_installing: bool,
    clipboard_suggestion: Option<String>,
    dismissed_clipboard_urls: HashSet<String>,
    region_compare_loading_items: HashSet<String>,
    region_compare_results: HashMap<String, RegionCompareResult>,
    logs: VecDeque<LogEntry>,
    toast_seq: u64,
    last_toast: Option<ToastPayload>,
    red_alert_active: bool,
    alert_sizes: Vec<String>,
    alert_item_id: Option<String>,
    priority_item_id: Option<String>,
    clear_cooldown_items: HashSet<String>,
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
            store_stock_loading_items: HashSet::new(),
            store_stock_results: HashMap::new(),
            store_stock_errors: HashMap::new(),
            image_count_by_item: HashMap::new(),
            attempted_image_urls: HashMap::new(),
            image_seq_by_item: HashMap::new(),
            image_seq_counter: 0,
            cache_generation: 0,
            invalidated_trackers: HashSet::new(),
            update_available: None,
            update_installing: false,
            clipboard_suggestion: None,
            dismissed_clipboard_urls: HashSet::new(),
            region_compare_loading_items: HashSet::new(),
            region_compare_results: HashMap::new(),
            logs,
            toast_seq: 0,
            last_toast: None,
            red_alert_active: false,
            alert_sizes: Vec::new(),
            alert_item_id: None,
            priority_item_id: None,
            clear_cooldown_items: HashSet::new(),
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

    fn sync_schedule_after_item_change(&mut self, resumed: bool) {
        if !self.has_active_runnable_items() {
            self.next_check_at = None;
        } else if resumed && !self.is_checking && self.next_check_at.is_none() {
            self.next_check_at = Some(Instant::now());
        }
    }

    fn countdown_tick(&self) -> Option<u64> {
        if self.is_checking || self.alarm.is_ringing() || !self.has_active_runnable_items() {
            return None;
        }
        self.next_check_at
            .map(|t| t.saturating_duration_since(Instant::now()).as_secs())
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
                    .and_then(|u| (u > now).then(|| u - now));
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
                    target_sizes: item.target_sizes.clone(),
                    paused: item.paused,
                    purchased: item.purchased,
                    snoozed_remaining_secs,
                    image_count: img_count,
                    image_proxy_seq: self.image_seq_by_item.get(&item.id).copied().unwrap_or(0),
                    in_stock_count: snap
                        .map(|s| s.sizes.iter().filter(|sz| sz.is_available).count())
                        .unwrap_or(0),
                    has_target_in_stock: snap
                        .map(|s| {
                            if item.target_sizes.is_empty() {
                                s.sizes.iter().any(|sz| sz.is_available)
                            } else {
                                s.sizes.iter().any(|sz| {
                                    sz.is_available
                                        && item
                                            .target_sizes
                                            .iter()
                                            .any(|t| t.trim().eq_ignore_ascii_case(sz.name.trim()))
                                })
                            }
                        })
                        .unwrap_or(false),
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
            theme: normalize_theme(&self.config.theme),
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
            store_stock_loading: self
                .config
                .active_item_id
                .as_deref()
                .map(|id| self.store_stock_loading_items.contains(id))
                .unwrap_or(false),
            store_stock_result: self
                .config
                .active_item_id
                .as_deref()
                .and_then(|id| self.store_stock_results.get(id))
                .cloned(),
            store_stock_error: self
                .config
                .active_item_id
                .as_deref()
                .and_then(|id| self.store_stock_errors.get(id))
                .cloned(),
            clipboard_watcher: self.config.clipboard_watcher,
            clipboard_suggestion: self.clipboard_suggestion.clone(),
            region_compare_loading: self
                .config
                .active_item_id
                .as_deref()
                .map(|id| self.region_compare_loading_items.contains(id))
                .unwrap_or(false),
            region_compare_result: self
                .config
                .active_item_id
                .as_deref()
                .and_then(|id| self.region_compare_results.get(id))
                .cloned(),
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

fn spawn_polling_runtime(
    state: Arc<Mutex<SharedAppState>>,
    image_cache: ImageCacheMap,
    proxy: EventLoopProxy<UserEvent>,
    wake_notify: Arc<Notify>,
    window_visible: Arc<AtomicBool>,
    window_minimized: Arc<AtomicBool>,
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

            let mut trackers: HashMap<(String, String), StockTracker> = HashMap::new();
            let mut scheduler = AdaptiveScheduler::new();
            let mut latency_estimator = LatencyEstimator::new();
            let image_semaphore = Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_IMAGE_DOWNLOADS,
            ));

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

            // 1-second UI countdown & snooze-expiry ticker (pauses UI IPC while hidden/minimized)
            let tick_state = Arc::clone(&state);
            let tick_proxy = proxy.clone();
            let tick_wake = Arc::clone(&wake_notify);
            let tick_visible = Arc::clone(&window_visible);
            let tick_minimized = Arc::clone(&window_minimized);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(1));
                let mut last_dnd_active = lock_state(&tick_state).config.is_dnd_active_now();
                loop {
                    ticker.tick().await;
                    let mut has_snooze = false;
                    let mut expired_snooze = false;
                    let mut dnd_changed = false;
                    let should_tick = {
                        let mut s = lock_state(&tick_state);
                        let now = now_epoch_secs();
                        for item in s.config.watchlist.iter_mut() {
                            if let Some(until) = item.snoozed_until_epoch {
                                has_snooze = true;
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
                    let ui_active = tick_visible.load(Ordering::Relaxed)
                        && !tick_minimized.load(Ordering::Relaxed);
                    if (should_tick && ui_active) || expired_snooze || dnd_changed {
                        let event = if has_snooze || dnd_changed {
                            UserEvent::SyncUi
                        } else {
                            UserEvent::CountdownTick
                        };
                        let _ = tick_proxy.send_event(event);
                    }
                }
            });

            loop {
                // Starvation-free Weighted EDF selection with Hawkes burst priority & 404 isolation
                let target_item = loop {
                    let now_epoch = now_epoch_secs();
                    let now_inst = Instant::now();
                    let (runnable, schedule_inputs, wait_dur, priority_id, valid_ids) = {
                        let mut s = lock_state(&state);
                        for cid in s.clear_cooldown_items.drain() {
                            scheduler.clear_cooldown(&cid);
                        }
                        let valid_ids: HashSet<String> = s
                            .config
                            .watchlist
                            .iter()
                            .map(|w| w.id.clone())
                            .collect();
                        let active_id = s.config.active_item_id.clone();
                        let mut items = Vec::new();
                        let mut inputs = Vec::new();
                        if !s.global_paused {
                            for w in &s.config.watchlist {
                                if w.paused || w.purchased || w.is_snoozed(now_epoch) {
                                    continue;
                                }
                                items.push((w.id.clone(), w.url.clone()));
                                let snap = s.snapshots.get(&w.id);
                                let (coming_or_back, any_low, all_targets_ok) =
                                    if let Some(sp) = snap {
                                        let any_low = sp
                                            .sizes
                                            .iter()
                                            .any(|sz| sz.status_key == "low_on_stock");
                                        let coming = if w.target_sizes.is_empty() {
                                            sp.sizes.iter().any(|sz| {
                                                sz.status_key == "coming_soon"
                                                    || sz.status_key == "back_soon"
                                            })
                                        } else {
                                            sp.sizes.iter().any(|sz| {
                                                (sz.status_key == "coming_soon"
                                                    || sz.status_key == "back_soon")
                                                    && w.target_sizes.iter().any(|t| {
                                                        t.trim().eq_ignore_ascii_case(sz.name.trim())
                                                    })
                                            })
                                        };
                                        let all_ok = !w.target_sizes.is_empty()
                                            && w.target_sizes.iter().all(|t| {
                                                sp.sizes.iter().any(|sz| {
                                                    sz.is_available
                                                        && t.trim()
                                                            .eq_ignore_ascii_case(sz.name.trim())
                                                })
                                            });
                                        (coming, any_low, all_ok)
                                    } else {
                                        (false, false, false)
                                    };
                                inputs.push(ItemScheduleInput {
                                    id: w.id.clone(),
                                    pinned: w.pinned,
                                    is_active_view: active_id.as_deref() == Some(w.id.as_str()),
                                    has_target_coming_or_back_soon: coming_or_back,
                                    has_any_low_stock: any_low,
                                    all_targets_in_stock: all_targets_ok,
                                });
                            }
                        }
                        let wait = match s.next_check_at {
                            Some(deadline) => deadline.saturating_duration_since(now_inst),
                            None => Duration::ZERO,
                        };
                        if items.is_empty() {
                            s.priority_item_id = None;
                        }
                        let prio = if wait.is_zero() && !items.is_empty() {
                            s.priority_item_id.take()
                        } else {
                            None
                        };
                        (items, inputs, wait, prio, valid_ids)
                    };

                    scheduler.retain_ids(&valid_ids);

                    if runnable.is_empty() {
                        wake_notify.notified().await;
                        continue;
                    }
                    if !wait_dur.is_zero() {
                        tokio::select! {
                            _ = tokio::time::sleep(wait_dur) => {}
                            _ = wake_notify.notified() => {}
                        }
                        continue;
                    }
                    if let Some(pid) = priority_id {
                        if let Some(found) = runnable.iter().find(|(id, _)| id == &pid) {
                            scheduler.clear_cooldown(&pid);
                            break found.clone();
                        }
                    }
                    match scheduler.select_next(&schedule_inputs, now_inst) {
                        SchedulerDecision::RunNow(chosen_id) => {
                            if let Some(found) = runnable.iter().find(|(id, _)| id == &chosen_id) {
                                break found.clone();
                            }
                            break runnable[0].clone();
                        }
                        SchedulerDecision::WaitUntil(earliest_ready) => {
                            {
                                let mut s = lock_state(&state);
                                s.next_check_at = Some(earliest_ready);
                            }
                            let _ = proxy.send_event(UserEvent::SyncUi);
                            let sleep_for = earliest_ready.saturating_duration_since(Instant::now());
                            tokio::select! {
                                _ = tokio::time::sleep(sleep_for.max(Duration::from_secs(1))) => {}
                                _ = wake_notify.notified() => {}
                            }
                        }
                        SchedulerDecision::Empty => {
                            wake_notify.notified().await;
                        }
                    }
                };

                {
                    let mut s = lock_state(&state);
                    let invalidated = std::mem::take(&mut s.invalidated_trackers);
                    let existing_keys: HashSet<_> = s
                        .config
                        .watchlist
                        .iter()
                        .map(|w| (w.id.as_str(), w.url.as_str()))
                        .collect();
                    trackers.retain(|(id, url), _| {
                        !invalidated.contains(id)
                            && existing_keys.contains(&(id.as_str(), url.as_str()))
                    });
                }

                let (item_id, product_url) = target_item;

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
                                static NEXT_FALLBACK_REQ_ID: AtomicU64 = AtomicU64::new(1);
                                let req_id = NEXT_FALLBACK_REQ_ID.fetch_add(1, Ordering::Relaxed);
                                let (resp_tx, resp_rx) = oneshot::channel();
                                if proxy
                                    .send_event(UserEvent::FetchViaWebView {
                                        req_id,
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
                                        Ok(Ok(Err(_))) => Err(err),
                                        _ => {
                                            let _ = proxy.send_event(UserEvent::CancelFallbackFetch {
                                                req_id,
                                            });
                                            Err(err)
                                        }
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
                                    let now_e = now_epoch_secs();
                                    let runnable_ids: Vec<String> = s
                                        .config
                                        .watchlist
                                        .iter()
                                        .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now_e))
                                        .map(|w| w.id.clone())
                                        .collect();
                                    let eligible =
                                        scheduler.eligible_count(&runnable_ids, Instant::now());
                                    let per_step = compute_adaptive_delay_secs(
                                        s.config.base_interval_secs,
                                        0,
                                        eligible,
                                        latency_estimator.congestion_factor(),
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
                            let tracker = trackers
                                .entry((item_id.clone(), product_url.clone()))
                                .or_default();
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
                            let cache_gen_opt = {
                                let mut s = lock_state(&state);
                                let already_attempted = s
                                    .attempted_image_urls
                                    .get(&item_id)
                                    .map(|prev| prev == &urls_to_cache)
                                    .unwrap_or(false);
                                if !already_attempted {
                                    s.attempted_image_urls
                                        .insert(item_id.clone(), urls_to_cache.clone());
                                    Some(s.cache_generation)
                                } else {
                                    None
                                }
                            };
                            if let Some(expected_gen) = cache_gen_opt {
                                let i_state = Arc::clone(&state);
                                let i_cache = Arc::clone(&image_cache);
                                let i_proxy = proxy.clone();
                                let i_sem = Arc::clone(&image_semaphore);
                                let i_id = item_id.clone();
                                let i_url = product_url.clone();
                                tokio::spawn(async move {
                                    let mut handles = Vec::with_capacity(urls_to_cache.len());
                                    for img_url in urls_to_cache {
                                        let sem = Arc::clone(&i_sem);
                                        handles.push(tokio::spawn(async move {
                                            let _permit = sem.acquire_owned().await.ok()?;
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
                                        let still_same = s.cache_generation == expected_gen
                                            && s.config
                                                .watchlist
                                                .iter()
                                                .any(|w| w.id == i_id && w.url == i_url);
                                        if still_same {
                                            if downloaded.is_empty() {
                                                s.attempted_image_urls.remove(&i_id);
                                            } else {
                                                let count = downloaded.len();
                                                let active_id = s.config.active_item_id.clone();
                                                let evicted = write_image_cache(&i_cache).insert(
                                                    i_id.clone(),
                                                    downloaded,
                                                    active_id.as_deref(),
                                                );
                                                for ev_id in evicted {
                                                    s.attempted_image_urls.remove(&ev_id);
                                                    s.image_count_by_item.remove(&ev_id);
                                                }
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

                            sound_muted = s.config.sound_muted || s.config.is_dnd_active_now();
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

                            let availability_changed = s
                                .snapshots
                                .get(&item_id)
                                .map(|prev| {
                                    prev.sizes.len() != snapshot.sizes.len()
                                        || prev
                                            .sizes
                                            .iter()
                                            .zip(snapshot.sizes.iter())
                                            .any(|(a, b)| {
                                                a.name != b.name || a.status_key != b.status_key
                                            })
                                })
                                .unwrap_or(false);
                            let now_inst = Instant::now();
                            let cf = latency_estimator.record_success(latency_ms);
                            scheduler.record_checked(&item_id, now_inst, availability_changed);

                            s.snapshots.insert(item_id.clone(), snapshot);

                            if s.has_active_runnable_items() {
                                let now_e = now_epoch_secs();
                                let runnable_ids: Vec<String> = s
                                    .config
                                    .watchlist
                                    .iter()
                                    .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now_e))
                                    .map(|w| w.id.clone())
                                    .collect();
                                let eligible = scheduler.eligible_count(&runnable_ids, now_inst);
                                let per_step = compute_adaptive_delay_secs(
                                    s.config.base_interval_secs,
                                    0,
                                    eligible,
                                    cf,
                                );
                                s.next_check_at =
                                    Some(now_inst + Duration::from_secs(per_step));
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
                                let now_e = now_epoch_secs();
                                let runnable_ids: Vec<String> = s
                                    .config
                                    .watchlist
                                    .iter()
                                    .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now_e))
                                    .map(|w| w.id.clone())
                                    .collect();
                                let eligible =
                                    scheduler.eligible_count(&runnable_ids, Instant::now());
                                let delay = compute_adaptive_delay_secs(
                                    s.config.base_interval_secs,
                                    s.consecutive_errors,
                                    eligible,
                                    latency_estimator.congestion_factor(),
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
                            let now_inst = Instant::now();
                            lang = s.lang().to_string();
                            s.is_checking = false;
                            s.checks_total = s.checks_total.saturating_add(1);
                            s.checks_failed = s.checks_failed.saturating_add(1);
                            s.last_latency_ms = Some(latency_ms);
                            sound_muted = s.config.sound_muted || s.config.is_dnd_active_now();
                            ntfy_topic = s.config.ntfy_topic.clone();
                            webhook_url = s.config.webhook_url.clone();

                            if matches!(err, FetchError::ProductNotFound(_)) {
                                // Isolate 404/410 per-item so healthy items are never throttled
                                let cd_secs = scheduler.record_not_found(&item_id, now_inst);
                                let cd_mins = cd_secs / 60;
                                s.push_log(
                                    format!(
                                        "{} · {} {}",
                                        err.display_localized(&lang),
                                        cd_mins,
                                        tr(&lang, "dk", "min")
                                    ),
                                    "error",
                                );
                                if s.has_active_runnable_items() {
                                    let now_e = now_epoch_secs();
                                    let runnable_ids: Vec<String> = s
                                        .config
                                        .watchlist
                                        .iter()
                                        .filter(|w| {
                                            !w.paused && !w.purchased && !w.is_snoozed(now_e)
                                        })
                                        .map(|w| w.id.clone())
                                        .collect();
                                    let eligible =
                                        scheduler.eligible_count(&runnable_ids, now_inst);
                                    if eligible > 0 {
                                        let delay = compute_adaptive_delay_secs(
                                            s.config.base_interval_secs,
                                            s.consecutive_errors,
                                            eligible,
                                            latency_estimator.congestion_factor(),
                                        );
                                        s.next_check_at =
                                            Some(now_inst + Duration::from_secs(delay));
                                    } else {
                                        s.next_check_at = None;
                                    }
                                }
                            } else {
                                scheduler.record_transient_error(&item_id, now_inst);
                                if matches!(err, FetchError::RateLimitedOrBlocked { .. }) {
                                    latency_estimator.record_rate_limit();
                                }
                                if err.should_backoff() {
                                    s.consecutive_errors = s.consecutive_errors.saturating_add(1);
                                }
                                if s.consecutive_errors == WATCHDOG_ERROR_THRESHOLD
                                    && !s.watchdog_alerted
                                {
                                    s.watchdog_alerted = true;
                                    trigger_watchdog = true;
                                }
                                let now_e = now_epoch_secs();
                                let runnable_ids: Vec<String> = s
                                    .config
                                    .watchlist
                                    .iter()
                                    .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now_e))
                                    .map(|w| w.id.clone())
                                    .collect();
                                let eligible =
                                    scheduler.eligible_count(&runnable_ids, now_inst).max(1);
                                let delay = compute_adaptive_delay_secs(
                                    s.config.base_interval_secs,
                                    s.consecutive_errors,
                                    eligible,
                                    latency_estimator.congestion_factor(),
                                );
                                if s.has_active_runnable_items() {
                                    s.next_check_at = Some(now_inst + Duration::from_secs(delay));
                                }
                                s.push_log(
                                    format!("{} · {delay}s", err.display_localized(&lang)),
                                    "error",
                                );
                            }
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

fn theme_bg_rgba(theme: &str) -> (u8, u8, u8, u8) {
    match theme {
        "obsidian" => (0, 0, 0, 255),
        "porcelain" => (243, 244, 246, 255),
        _ => (22, 16, 20, 255),
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Builds the document_start init script:
/// 1. Restores live `{theme, language, cutout_mode}` from `window.name` (validated) so any
///    reload never reverts to startup plum state.
/// 2. Applies `data-theme`, background-color, color-scheme, and neutral text color before
///    `<style>` parses (zero plum/scrollbar flash).
/// 3. Intercepts `Ctrl+R` / `Ctrl+Shift+R` / `F5` and performs an in-place zero-flicker
///    state refresh via IPC instead of tearing down WebView2.
fn build_initial_state_script(payload: &UiStatePayload) -> String {
    let json = serde_json::to_string(payload)
        .unwrap_or_else(|_| "null".to_string())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
        .replace("</", "<\\/");

    format!(
        r#"(function(){{
  var st = {json};
  var prefs = null;
  try {{
    if (typeof window.name === 'string' && window.name.indexOf('__ZSC_PREFS__:') === 0) {{
      prefs = JSON.parse(window.name.slice(14));
    }}
  }} catch(_) {{}}
  if (!prefs) {{
    try {{
      var ls = localStorage.getItem('__zsc_prefs__');
      if (ls) prefs = JSON.parse(ls);
    }} catch(_) {{}}
  }}
  if (prefs && typeof prefs === 'object' && st && typeof st === 'object') {{
    var t = String(prefs.theme || '');
    if (t === 'plum' || t === 'obsidian' || t === 'porcelain') st.theme = t;
    var l = String(prefs.language || '');
    if (l === 'tr' || l === 'en') st.language = l;
    var cm = String(prefs.cutout_mode || '');
    if (cm === 'original' || cm === 'balanced' || cm === 'strong') st.cutout_mode = cm;
  }}
  window.__INITIAL_STATE__ = st;

  var theme = (st && st.theme) ? String(st.theme) : 'plum';
  var bg = theme === 'obsidian' ? '#000000' : (theme === 'porcelain' ? '#f3f4f6' : '#161014');
  var fg = theme === 'porcelain' ? '#18181b' : '#f4f4f5';
  var scheme = theme === 'porcelain' ? 'light' : 'dark';

  function paintRoot(root) {{
    if (!root) return;
    root.setAttribute('data-theme', theme);
    root.style.backgroundColor = bg;
    root.style.colorScheme = scheme;
    if (!document.getElementById('zsc-theme-boot')) {{
      try {{
        var s = document.createElement('style');
        s.id = 'zsc-theme-boot';
        s.textContent = 'html,body{{background-color:' + bg + ' !important;color:' + fg + ' !important;color-scheme:' + scheme + ' !important;}}';
        (document.head || root).appendChild(s);
      }} catch(_) {{}}
    }}
  }}

  if (document.documentElement) {{
    paintRoot(document.documentElement);
  }} else if (typeof MutationObserver !== 'undefined') {{
    var obs = new MutationObserver(function() {{
      if (document.documentElement) {{
        paintRoot(document.documentElement);
        obs.disconnect();
      }}
    }});
    obs.observe(document, {{ childList: true }});
  }}

  document.addEventListener('DOMContentLoaded', function() {{
    if (document.documentElement) {{
      document.documentElement.setAttribute('data-theme', theme);
      document.documentElement.style.backgroundColor = bg;
      document.documentElement.style.colorScheme = scheme;
    }}
    var boot = document.getElementById('zsc-theme-boot');
    if (boot && boot.parentNode) boot.parentNode.removeChild(boot);
  }}, {{ once: true }});

  window.addEventListener('keydown', function(e) {{
    var k = (e.key || '').toLowerCase();
    var isReload = (((e.ctrlKey || e.metaKey) && !e.altKey) && (k === 'r' || e.code === 'KeyR')) || e.key === 'F5';
    if (isReload) {{
      e.preventDefault();
      e.stopImmediatePropagation();
      if (window.ipc && typeof window.ipc.postMessage === 'function') {{
        window.ipc.postMessage(JSON.stringify({{ cmd: 'ready' }}));
      }}
    }}
  }}, true);
}})();"#
    )
}

/// Reusable WebView2 state pusher with FNV-1a payload deduplication
/// and automatic native WebView2 background-color synchronization.
struct UiPushCache {
    scratch: Vec<u8>,
    last_hash: Option<u64>,
    last_countdown: Option<u64>,
    last_theme: String,
}

fn countdown_script(seconds: u64) -> String {
    format!("window.__APP_COUNTDOWN__&&window.__APP_COUNTDOWN__({seconds});")
}

impl UiPushCache {
    fn new(initial_theme: String) -> Self {
        Self {
            scratch: Vec::with_capacity(8192),
            last_hash: None,
            last_countdown: None,
            last_theme: initial_theme,
        }
    }

    fn push(&mut self, webview: &WebView, payload: &UiStatePayload, force: bool) {
        if payload.theme != self.last_theme {
            let _ = webview.set_background_color(theme_bg_rgba(&payload.theme));
            self.last_theme = payload.theme.clone();
        }

        const PREFIX: &[u8] = br#"(function(s){try{var m=JSON.stringify({theme:s.theme,language:s.language,cutout_mode:s.cutout_mode});window.name='__ZSC_PREFS__:'+m;try{localStorage.setItem('__zsc_prefs__',m);}catch(_){}var r=document.documentElement;if(r&&s.theme){r.setAttribute('data-theme',s.theme);r.style.backgroundColor=s.theme==='obsidian'?'#000000':(s.theme==='porcelain'?'#f3f4f6':'#161014');r.style.colorScheme=s.theme==='porcelain'?'light':'dark';}var b=document.getElementById('zsc-theme-boot');if(b&&b.parentNode)b.parentNode.removeChild(b);}catch(_){}if(window.__APP_UPDATE__)window.__APP_UPDATE__(s);})("#;
        self.scratch.clear();
        self.scratch.extend_from_slice(PREFIX);
        let json_start = self.scratch.len();
        if serde_json::to_writer(&mut self.scratch, payload).is_err() {
            return;
        }
        let hash = fnv1a_64(&self.scratch[json_start..]);
        if !force && Some(hash) == self.last_hash {
            return;
        }
        self.scratch.extend_from_slice(b");");
        if let Ok(script_str) = std::str::from_utf8(&self.scratch) {
            if webview.evaluate_script(script_str).is_ok() {
                self.last_hash = Some(hash);
                self.last_countdown = if payload.alarm_ringing || payload.is_checking {
                    None
                } else {
                    payload.next_check_in_secs
                };
            } else {
                self.last_hash = None;
                self.last_countdown = None;
            }
        }
    }

    fn push_countdown(&mut self, webview: &WebView, seconds: u64) -> bool {
        if self.last_countdown == Some(seconds) {
            return true;
        }
        // The last full JSON no longer describes the state in the webview.
        self.last_hash = None;
        if webview.evaluate_script(&countdown_script(seconds)).is_err() {
            self.last_countdown = None;
            return false;
        }
        self.last_countdown = Some(seconds);
        true
    }

    fn push_state(
        &mut self,
        webview: &WebView,
        state: &Arc<Mutex<SharedAppState>>,
        force: bool,
    ) {
        let payload = lock_state(state).to_ui_payload();
        self.push(webview, &payload, force);
    }
}

fn main() {
    let mut config = AppConfig::load();
    config.normalize();
    config.launch_on_startup = power::is_launch_on_startup_enabled();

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

    let has_tray = tray_icon.is_some();
    let window_visible = Arc::new(AtomicBool::new(false));
    let window_minimized = Arc::new(AtomicBool::new(false));
    let image_cache: ImageCacheMap = Arc::new(RwLock::new(BoundedImageCache::new(
        MAX_TOTAL_IMAGE_CACHE_BYTES,
    )));
    let wake_notify = Arc::new(Notify::new());
    let rt_handle = spawn_polling_runtime(
        Arc::clone(&shared_state),
        Arc::clone(&image_cache),
        proxy.clone(),
        Arc::clone(&wake_notify),
        Arc::clone(&window_visible),
        Arc::clone(&window_minimized),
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
    spawn_clipboard_watcher(&rt_handle, Arc::clone(&shared_state), proxy.clone());

    let store_client: Arc<tokio::sync::Mutex<Option<ZaraClient>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let ipc_store_client = Arc::clone(&store_client);

    let (initial_theme, initial_bg, initial_state_script) = {
        let payload = lock_state(&shared_state).to_ui_payload();
        let theme = payload.theme.clone();
        let bg = theme_bg_rgba(&theme);
        let script = build_initial_state_script(&payload);
        (theme, bg, script)
    };

    if !start_minimized || !has_tray {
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
            if path == "/logo-white.png" {
                return wry::http::Response::builder()
                    .status(200)
                    .header("Content-Type", "image/png")
                    .header("Access-Control-Allow-Origin", "*")
                    .body(std::borrow::Cow::Borrowed(APP_LOGO_WHITE_PNG))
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
                    target_id.and_then(|id| guard.get(&id, idx))
                };
                if let Some(img) = cached_opt {
                    return wry::http::Response::builder()
                        .status(200)
                        .header("Content-Type", img.content_type)
                        .header("Cache-Control", "private, max-age=300")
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
                    let _ = ipc_proxy.send_event(UserEvent::ForceSyncUi);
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
                                let now = now_epoch_secs();
                                let has_runnable = s
                                    .config
                                    .watchlist
                                    .iter()
                                    .any(|w| !w.paused && !w.purchased && !w.is_snoozed(now));
                                if !has_runnable {
                                    let msg = tr(
                                        s.lang(),
                                        "Kontrol edilecek aktif ürün yok",
                                        "No active items to check",
                                    )
                                    .to_string();
                                    s.set_toast(msg);
                                } else {
                                    s.global_paused = false;
                                    s.priority_item_id = s
                                        .config
                                        .active_item()
                                        .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now))
                                        .map(|w| w.id.clone());
                                    if let Some(pid) = s.priority_item_id.clone() { s.clear_cooldown_items.insert(pid); }
                                    s.last_manual_check_at = Some(Instant::now());
                                    s.next_check_at = None;
                                    wake = true;
                                }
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
                                let now_e = now_epoch_secs();
                                let runnable_cnt = s
                                    .config
                                    .watchlist
                                    .iter()
                                    .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now_e))
                                    .count();
                                let d = compute_adaptive_delay_secs(
                                    seconds,
                                    s.consecutive_errors,
                                    runnable_cnt,
                                    1.0,
                                );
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
                                download_and_install_update(url, Arc::clone(&u_state), &u_proxy)
                                    .await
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
                    s.config.theme = normalize_theme(&theme);
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleClipboardWatcher => {
                    let mut s = lock_state(&ipc_state);
                    s.config.clipboard_watcher = !s.config.clipboard_watcher;
                    if !s.config.clipboard_watcher {
                        s.clipboard_suggestion = None;
                    }
                    persist_config_snapshot(&s);
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::AcceptClipboardSuggestion => {
                    let suggested = {
                        let mut s = lock_state(&ipc_state);
                        s.clipboard_suggestion.take()
                    };
                    if let Some(trimmed) = suggested.filter(|u| is_valid_zara_url(u)) {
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
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::DismissClipboardSuggestion => {
                    let mut s = lock_state(&ipc_state);
                    if let Some(u) = s.clipboard_suggestion.take() {
                        s.dismissed_clipboard_urls.insert(u);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ReorderPinnedItem {
                    source_id,
                    target_id,
                    after,
                } => {
                    if source_id != target_id {
                        let mut s = lock_state(&ipc_state);
                        let src_pos = s.config.watchlist.iter().position(|w| w.id == source_id && w.pinned);
                        let tgt_ok = s.config.watchlist.iter().any(|w| w.id == target_id && w.pinned);
                        if let (Some(sp), true) = (src_pos, tgt_ok) {
                            let moved = s.config.watchlist.remove(sp);
                            if let Some(tp) = s.config.watchlist.iter().position(|w| w.id == target_id) {
                                let insert_at = if after { tp + 1 } else { tp };
                                let len = s.config.watchlist.len();
                                s.config.watchlist.insert(insert_at.min(len), moved);
                                persist_config_snapshot(&s);
                            } else {
                                let len = s.config.watchlist.len();
                                s.config.watchlist.insert(sp.min(len), moved);
                            }
                        }
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CompareRegions => {
                    let prep = {
                        let mut s = lock_state(&ipc_state);
                        let lang = s.lang().to_string();
                        if let Some(active_id) = s.config.active_item_id.clone() {
                            if s.region_compare_loading_items.contains(&active_id) {
                                None
                            } else if let Some(snap) = s.snapshots.get(&active_id).cloned() {
                                let target_sizes = s
                                    .config
                                    .watchlist
                                    .iter()
                                    .find(|w| w.id == active_id)
                                    .map(|w| w.target_sizes.clone())
                                    .unwrap_or_default();
                                s.region_compare_loading_items.insert(active_id.clone());
                                Some((active_id, snap, target_sizes, lang))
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
                    if let Some((item_id, snap, target_sizes, lang)) = prep {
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
                                    Some(
                                        client
                                            .fetch_region_comparison(&item_id, &snap, &target_sizes, &lang)
                                            .await,
                                    )
                                } else {
                                    None
                                }
                            };
                            {
                                let mut s = lock_state(&st);
                                s.region_compare_loading_items.remove(&item_id);
                                if s.config.watchlist.iter().any(|w| w.id == item_id) {
                                    if let Some(comp) = res {
                                        s.region_compare_results.insert(item_id, comp);
                                    } else {
                                        s.set_toast("HTTP client unavailable");
                                    }
                                }
                            }
                            let _ = px.send_event(UserEvent::SyncUi);
                        });
                    }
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
                                if s.clipboard_suggestion.as_deref() == Some(trimmed.as_str()) {
                                    s.clipboard_suggestion = None;
                                }
                                s.config.product_url = trimmed;
                                s.push_log(format!("{added_lbl} ({brand})"), "info");
                            }
                            if s.clipboard_suggestion.as_deref().map(|c| is_same_product_variant(c, &s.config.product_url)).unwrap_or(false) {
                                s.clipboard_suggestion = None;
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
                        } else if let Some(active_id) = s.config.active_item_id.clone() {
                            if s.store_stock_loading_items.contains(&active_id) {
                                None
                            } else if let Some(snap) = s.snapshots.get(&active_id).cloned() {
                                s.store_stock_loading_items.insert(active_id.clone());
                                s.store_stock_errors.remove(&active_id);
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
                                s.store_stock_loading_items.remove(&item_id);
                                if s.config.watchlist.iter().any(|w| w.id == item_id) {
                                    match res {
                                        Ok(store_res) => {
                                            s.store_stock_errors.remove(&item_id);
                                            s.store_stock_results.insert(item_id, store_res);
                                        }
                                        Err(err) => {
                                            s.store_stock_errors
                                                .insert(item_id, err.display_localized(&lang));
                                        }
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
                        s.invalidated_trackers.insert(id.clone());
                        s.snapshots.remove(&id);
                        s.region_compare_loading_items.remove(&id);
                        s.region_compare_results.remove(&id);
                        s.store_stock_loading_items.remove(&id);
                        s.store_stock_results.remove(&id);
                        s.store_stock_errors.remove(&id);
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
                        }
                        s.sync_schedule_after_item_change(false);
                        persist_config_snapshot(&s);
                    }
                    if was_red {
                        let _ = ipc_proxy.send_event(UserEvent::DeactivateRedScreen);
                    }
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::ToggleItemPause { id } => {
                    let mut resumed = false;
                    {
                        let mut s = lock_state(&ipc_state);
                        if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                            item.paused = !item.paused;
                            if !item.paused {
                                item.purchased = false;
                                item.snoozed_until_epoch = None;
                                resumed = true;
                            }
                        }
                        if resumed {
                            s.clear_cooldown_items.insert(id.clone());
                        }
                        if s.config.watchlist.iter().any(|w| w.id == id) {
                            s.sync_schedule_after_item_change(resumed);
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
                            s.sync_schedule_after_item_change(false);
                            persist_config_snapshot(&s);
                        }
                    }
                    ipc_wake.notify_one();
                    let _ = ipc_proxy.send_event(UserEvent::SyncUi);
                }
                IpcCommand::CancelItemSnooze { id } => {
                    {
                        let mut s = lock_state(&ipc_state);
                        if let Some(item) = s.config.watchlist.iter_mut().find(|w| w.id == id) {
                            item.snoozed_until_epoch = None;
                            s.sync_schedule_after_item_change(true);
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
                            s.sync_schedule_after_item_change(false);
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
                        s.cache_generation = s.cache_generation.saturating_add(1);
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
    let _tray_guard = tray_icon;
    let mut last_sleep_prevented = should_prevent_sleep;
    let mut window_revealed = start_minimized && has_tray;
    let mut ui_push = UiPushCache::new(initial_theme);

    event_loop.run(move |event, elwt, control_flow| {
        #[cfg(windows)]
        let _keep_mutex = &_instance_guard;
        *control_flow = ControlFlow::Wait;

        match event {
            Event::UserEvent(UserEvent::RevealInitialWindow) => {
                if !window_revealed {
                    window_revealed = true;
                    window_visible.store(true, Ordering::Relaxed);
                    window_minimized.store(false, Ordering::Relaxed);
                    window.set_visible(true);
                    window.set_focus();
                    ui_push.push_state(&webview, &shared_state, true);
                }
            }
            Event::UserEvent(event @ (UserEvent::SyncUi | UserEvent::CountdownTick)) => {
                // Recheck after queuing: the monitor may have started a check meanwhile.
                if matches!(event, UserEvent::CountdownTick) && ui_push.last_countdown.is_some() {
                    let seconds = lock_state(&shared_state).countdown_tick();
                    if let Some(seconds) = seconds {
                        if ui_push.push_countdown(&webview, seconds) {
                            return;
                        }
                    }
                }
                let (desired_sleep, payload) = {
                    let s = lock_state(&shared_state);
                    (
                        s.config.prevent_sleep && s.has_active_runnable_items(),
                        s.to_ui_payload(),
                    )
                };
                if desired_sleep != last_sleep_prevented {
                    power::apply_sleep_prevention(desired_sleep);
                    last_sleep_prevented = desired_sleep;
                }
                ui_push.push(&webview, &payload, false);
            }
            Event::UserEvent(UserEvent::ForceSyncUi) => {
                let (desired_sleep, payload) = {
                    let s = lock_state(&shared_state);
                    (
                        s.config.prevent_sleep && s.has_active_runnable_items(),
                        s.to_ui_payload(),
                    )
                };
                if desired_sleep != last_sleep_prevented {
                    power::apply_sleep_prevention(desired_sleep);
                    last_sleep_prevented = desired_sleep;
                }
                ui_push.push(&webview, &payload, true);
            }
            Event::UserEvent(UserEvent::ShowMainWindow) => {
                window_revealed = true;
                window_visible.store(true, Ordering::Relaxed);
                window_minimized.store(false, Ordering::Relaxed);
                #[cfg(windows)]
                alerts::restore_if_minimized(window.hwnd());
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
                ui_push.push_state(&webview, &shared_state, true);
            }
            Event::UserEvent(UserEvent::TrayCheckNow) => {
                let should_wake = {
                    let mut s = lock_state(&shared_state);
                    if !s.config.watchlist.is_empty() && !s.is_checking {
                        let now = now_epoch_secs();
                        let has_runnable = s
                            .config
                            .watchlist
                            .iter()
                            .any(|w| !w.paused && !w.purchased && !w.is_snoozed(now));
                        if has_runnable {
                            s.global_paused = false;
                            s.priority_item_id = s
                                .config
                                .active_item()
                                .filter(|w| !w.paused && !w.purchased && !w.is_snoozed(now))
                                .map(|w| w.id.clone());
                            if let Some(pid) = s.priority_item_id.clone() { s.clear_cooldown_items.insert(pid); }
                            s.next_check_at = None;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if should_wake {
                    wake_notify.notify_one();
                }
                ui_push.push_state(&webview, &shared_state, false);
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
                ui_push.push_state(&webview, &shared_state, false);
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
                window_visible.store(true, Ordering::Relaxed);
                window_minimized.store(false, Ordering::Relaxed);
                ui_push.push_state(&webview, &shared_state, true);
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
            Event::UserEvent(UserEvent::CancelFallbackFetch { req_id }) => {
                let cancelled = if let Ok(mut guard) = fallback_pending.lock() {
                    if guard.as_ref().map(|p| p.req_id == req_id).unwrap_or(false) {
                        *guard = None;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if cancelled {
                    if let Some((_, ref fb)) = fallback_instance {
                        let _ = fb.load_url("about:blank");
                    }
                }
            }
            Event::UserEvent(UserEvent::FetchViaWebView {
                req_id,
                ajax_url,
                resp_tx,
            }) => {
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
                                                !pending.tx.is_closed()
                                                    && (pending.expected_path.is_empty()
                                                        || src_path == pending.expected_path)
                                            }
                                            (Some(pending), None) => !pending.tx.is_closed(),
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
                            req_id,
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
                        ui_push.push_state(&webview, &shared_state, true);
                    }
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                let now_min = window.is_minimized();
                let prev_min = window_minimized.swap(now_min, Ordering::Relaxed);
                if prev_min && !now_min && window_visible.load(Ordering::Relaxed) {
                    ui_push.push_state(&webview, &shared_state, false);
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
                        ui_push.push_state(&webview, &shared_state, true);
                    }
                    // Hide to system tray so monitoring continues quietly in background
                    window_visible.store(false, Ordering::Relaxed);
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

#[cfg(test)]
mod countdown_tests {
    use super::*;

    fn watching(len: usize) -> SharedAppState {
        let mut cfg = AppConfig::default();
        cfg.watchlist = (1..=len)
            .map(|i| WatchedItem {
                id: format!("item-{i}"),
                url: format!("https://www.zara.com/test-{i}.html"),
                ..Default::default()
            })
            .collect();
        cfg.normalize();
        let mut state = SharedAppState::new(cfg, AlarmController::new());
        state.next_check_at = Some(Instant::now());
        state
    }

    #[test]
    fn countdown_requires_a_waiting_runnable_item() {
        let mut state = watching(1);
        assert_eq!(state.countdown_tick(), Some(0));
        assert_eq!(state.countdown_tick(), state.to_ui_payload().next_check_in_secs);
        state.is_checking = true;
        assert_eq!(state.countdown_tick(), None);
        state.is_checking = false;
        state.global_paused = true;
        assert_eq!(state.countdown_tick(), None);
        state.global_paused = false;
        state.config.watchlist[0].snoozed_until_epoch = Some(now_epoch_secs() + 60);
        assert_eq!(state.countdown_tick(), None);
        state.config.watchlist[0].snoozed_until_epoch = Some(1);
        assert_eq!(state.to_ui_payload().watchlist[0].snoozed_remaining_secs, None);
        state.next_check_at = None;
        assert_eq!(state.countdown_tick(), None);
        assert_eq!(watching(0).countdown_tick(), None);
    }

    #[test]
    #[ignore = "manual comparison of countdown preparation, excluding WebView execution"]
    fn benchmark_countdown() {
        use std::hint::black_box;
        for len in [1, 100, 1000] {
            let state = watching(len);
            let mut buf = Vec::new();
            let mut full = Vec::new();
            let mut tick = Vec::new();
            for _ in 0..21 {
                let start = Instant::now();
                buf.clear();
                serde_json::to_writer(&mut buf, &black_box(&state).to_ui_payload()).unwrap();
                black_box(fnv1a_64(&buf));
                full.push(start.elapsed());
                let start = Instant::now();
                for _ in 0..100 {
                    black_box(countdown_script(black_box(&state).countdown_tick().unwrap()));
                }
                tick.push(start.elapsed() / 100);
            }
            full.sort();
            tick.sort();
            println!("items={len} full={:?} tick={:?} bytes={} vs {}",
                full[10], tick[10], buf.len(), countdown_script(0).len());
        }
    }
}
