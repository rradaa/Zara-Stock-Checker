use chrono::{DateTime, Local};
use regex::Regex;
use reqwest::{header, Client};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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
        let Some(content) = content_double_re
            .captures(tag)
            .or_else(|| content_single_re.captures(tag))
            .and_then(|c| c.get(1).map(|m| m.as_str()))
        else {
            continue;
        };

        let Some(caps) = parse_re.captures(content) else {
            continue;
        };
        let Some(delay_secs) = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u64>().ok())
        else {
            continue;
        };
        let Some(raw_url_match) = caps.get(2) else {
            continue;
        };
        let raw_url = raw_url_match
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
        store_id: extract_store_id(json_str, product_url),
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

pub fn extract_store_id(json_str: &str, product_url: &str) -> Option<String> {
    static STORE_ID_RE: OnceLock<Regex> = OnceLock::new();
    let re = STORE_ID_RE.get_or_init(|| {
        Regex::new(r#"["']?storeId["']?\s*[:=]\s*["']?(\d{4,10})["']?"#)
            .expect("valid storeId regex")
    });
    for (idx, _) in json_str.match_indices("storeId") {
        let mut safe_start = idx.saturating_sub(1);
        while safe_start > 0 && !json_str.is_char_boundary(safe_start) {
            safe_start -= 1;
        }
        let mut end = (idx + 32).min(json_str.len());
        while end < json_str.len() && !json_str.is_char_boundary(end) {
            end += 1;
        }
        if let Some(caps) = re.captures(&json_str[safe_start..end]) {
            if let Some(m) = caps.get(1) {
                return Some(m.as_str().to_string());
            }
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
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(150))
            .pool_max_idle_per_host(4)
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

                if r_status == 404 || r_status == 410 {
                    return Err(FetchError::ProductNotFound(r_status));
                }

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
            .header(header::USER_AGENT, concat!("ZaraStockChecker/", env!("CARGO_PKG_VERSION"), " (desktop-app)"))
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

    pub async fn fetch_region_comparison(
        &self,
        item_id: &str,
        snapshot: &ProductSnapshot,
        target_sizes: &[String],
        lang: &str,
    ) -> RegionCompareResult {
        const REGIONS: &[(&str, &str, &str, &str)] = &[
            ("TR", "tr", "tr", "TRY"),
            ("ES", "es", "es", "EUR"),
            ("DE", "de", "de", "EUR"),
            ("UK", "uk", "en", "GBP"),
        ];

        let (current_cc, _) = extract_country_and_locale(&snapshot.product_url);
        let fx_fut = fetch_fx_rates_to_try(&self.client);
        let regions_fut = async {
            let mut handles = Vec::with_capacity(REGIONS.len());
            let mut remote_idx: u64 = 0;
            for &(code, cc, loc, ccy) in REGIONS {
                let is_current = current_cc.eq_ignore_ascii_case(code)
                    || (code == "UK" && current_cc.eq_ignore_ascii_case("GB"));
                let url = if is_current {
                    snapshot.product_url.clone()
                } else {
                    match build_regional_product_url(&snapshot.product_url, cc, loc) {
                        Ok(u) => u,
                        Err(e) => {
                            handles.push(tokio::spawn(async move {
                                (code, ccy, String::new(), is_current, Err(e))
                            }));
                            continue;
                        }
                    }
                };
                if is_current {
                    let snap_clone = snapshot.clone();
                    handles.push(tokio::spawn(async move {
                        (code, ccy, url, true, Ok(snap_clone))
                    }));
                } else {
                    let stagger_ms = remote_idx * 110;
                    remote_idx += 1;
                    let disp_ref = snapshot.display_reference.clone();
                    handles.push(tokio::spawn(async move {
                        if stagger_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(stagger_ms)).await;
                        }
                        let res = fetch_regional_product_with_fallback(
                            &url,
                            cc,
                            loc,
                            &disp_ref,
                        )
                        .await;
                        let resolved_url = res
                            .as_ref()
                            .map(|s| s.product_url.clone())
                            .unwrap_or_else(|_| url.clone());
                        (code, ccy, resolved_url, false, res)
                    }));
                }
            }
            let mut entries = Vec::with_capacity(handles.len());
            for handle in handles {
                if let Ok(entry) = handle.await {
                    entries.push(entry);
                }
            }
            entries
        };

        let (rates, fetched) = tokio::join!(fx_fut, regions_fut);

        let mut regions = Vec::with_capacity(fetched.len());
        let mut min_try_minor: Option<u64> = None;

        for (code, ccy, url, is_current, res) in fetched {
            let label = match code {
                "TR" => "Türkiye",
                "ES" => "España",
                "DE" => "Deutschland",
                "UK" => "United Kingdom",
                _ => code,
            }
            .to_string();

            match res {
                Ok(snap) => {
                    let try_equivalent_minor = match ccy {
                        "TRY" => snap.price_minor,
                        "EUR" => match (snap.price_minor, rates.eur_to_try) {
                            (Some(m), Some(r)) => Some(((m as f64) * r).round() as u64),
                            _ => None,
                        },
                        "GBP" => match (snap.price_minor, rates.gbp_to_try) {
                            (Some(m), Some(r)) => Some(((m as f64) * r).round() as u64),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(tm) = try_equivalent_minor {
                        if tm > 0 {
                            min_try_minor = Some(min_try_minor.map_or(tm, |m| m.min(tm)));
                        }
                    }
                    let try_equivalent_formatted = (ccy != "TRY")
                        .then(|| try_equivalent_minor.map(|m| format_price_try(Some(m))))
                        .flatten();
                    let in_stock_count = snap.sizes.iter().filter(|s| s.is_available).count();
                    let target_in_stock = if target_sizes.is_empty() {
                        in_stock_count > 0
                    } else {
                        snap.sizes.iter().any(|sz| {
                            sz.is_available
                                && target_sizes
                                    .iter()
                                    .any(|t| t.trim().eq_ignore_ascii_case(sz.name.trim()))
                        })
                    };
                    regions.push(RegionOffer {
                        code: code.to_string(),
                        label,
                        currency: ccy.to_string(),
                        url,
                        available: true,
                        price_minor: snap.price_minor,
                        price_formatted: snap.price_formatted,
                        try_equivalent_minor,
                        try_equivalent_formatted,
                        is_cheapest: false,
                        is_current,
                        in_stock_count,
                        target_in_stock,
                        sizes: snap.sizes,
                        error: None,
                    });
                }
                Err(err) => {
                    regions.push(RegionOffer {
                        code: code.to_string(),
                        label,
                        currency: ccy.to_string(),
                        url,
                        available: false,
                        price_minor: None,
                        price_formatted: "—".to_string(),
                        try_equivalent_minor: None,
                        try_equivalent_formatted: None,
                        is_cheapest: false,
                        is_current,
                        in_stock_count: 0,
                        target_in_stock: false,
                        sizes: Vec::new(),
                        error: Some(err.display_localized(lang)),
                    });
                }
            }
        }

        if let Some(min_try) = min_try_minor {
            let priced_count = regions
                .iter()
                .filter(|r| r.try_equivalent_minor.is_some())
                .count();
            if priced_count >= 2 {
                for r in &mut regions {
                    if r.try_equivalent_minor == Some(min_try) {
                        r.is_cheapest = true;
                    }
                }
            }
        }

        RegionCompareResult {
            item_id: item_id.to_string(),
            checked_at: Local::now().format("%H:%M:%S").to_string(),
            rates,
            regions,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegionRateInfo {
    pub eur_to_try: Option<f64>,
    pub gbp_to_try: Option<f64>,
    pub date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionOffer {
    pub code: String,
    pub label: String,
    pub currency: String,
    pub url: String,
    pub available: bool,
    pub price_minor: Option<u64>,
    pub price_formatted: String,
    pub try_equivalent_minor: Option<u64>,
    pub try_equivalent_formatted: Option<String>,
    pub is_cheapest: bool,
    pub is_current: bool,
    pub in_stock_count: usize,
    pub target_in_stock: bool,
    pub sizes: Vec<SizeInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionCompareResult {
    pub item_id: String,
    pub checked_at: String,
    pub rates: RegionRateInfo,
    pub regions: Vec<RegionOffer>,
}

pub fn build_regional_product_url(
    product_url: &str,
    country_code: &str,
    locale_lang: &str,
) -> Result<String, FetchError> {
    let mut url = Url::parse(product_url.trim()).map_err(|e| FetchError::InvalidUrl(e.to_string()))?;
    let segs: Vec<String> = url
        .path()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    let rest_start = if segs.len() >= 2 && segs[0].len() == 2 && segs[1].len() == 2 {
        2
    } else {
        0
    };
    let rest = segs[rest_start..].join("/");
    if rest.is_empty() {
        return Err(FetchError::InvalidUrl("Missing product path".to_string()));
    }
    let new_path = format!(
        "/{}/{}/{}",
        country_code.trim().to_ascii_lowercase(),
        locale_lang.trim().to_ascii_lowercase(),
        rest
    );
    url.set_path(&new_path);

    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "ajax" && k != "_")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = url.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    Ok(url.to_string())
}

pub async fn fetch_fx_rates_to_try(client: &Client) -> RegionRateInfo {
    const FX_CACHE_TTL_SECS: u64 = 1800;
    static FX_CACHE: OnceLock<Mutex<Option<(Instant, RegionRateInfo)>>> = OnceLock::new();
    let cache = FX_CACHE.get_or_init(|| Mutex::new(None));

    if let Ok(guard) = cache.lock() {
        if let Some((fetched_at, ref info)) = *guard {
            if fetched_at.elapsed() < Duration::from_secs(FX_CACHE_TTL_SECS)
                && info.eur_to_try.is_some()
            {
                return info.clone();
            }
        }
    }

    let endpoints = [
        "https://api.frankfurter.dev/v1/latest?base=EUR&symbols=TRY,GBP",
        "https://api.frankfurter.app/latest?from=EUR&to=TRY,GBP",
    ];
    for ep in endpoints {
        let Ok(resp) = client.get(ep).timeout(Duration::from_secs(6)).send().await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(val) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let eur_to_try = val
            .get("rates")
            .and_then(|r| r.get("TRY"))
            .and_then(|v| v.as_f64())
            .filter(|&x| x > 0.0);
        let eur_to_gbp = val
            .get("rates")
            .and_then(|r| r.get("GBP"))
            .and_then(|v| v.as_f64())
            .filter(|&x| x > 0.0);
        let gbp_to_try = match (eur_to_try, eur_to_gbp) {
            (Some(t), Some(g)) => Some(t / g),
            _ => None,
        };
        let date = val
            .get("date")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if eur_to_try.is_some() {
            let info = RegionRateInfo {
                eur_to_try,
                gbp_to_try,
                date,
            };
            if let Ok(mut guard) = cache.lock() {
                *guard = Some((Instant::now(), info.clone()));
            }
            return info;
        }
    }
    RegionRateInfo::default()
}

pub fn extract_pcode_from_url(product_url: &str) -> Option<String> {
    static PCODE_RE: OnceLock<Regex> = OnceLock::new();
    let re = PCODE_RE.get_or_init(|| {
        Regex::new(r"(?i)-p(\d{6,10})\.html").expect("valid pcode regex")
    });
    let caps = re.captures(product_url)?;
    Some(caps.get(1)?.as_str().to_string())
}

pub fn extract_json_redirect_url(json_str: &str, base_url: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
    let candidates = [
        val.get("redirectUrl"),
        val.get("redirect"),
        val.get("location"),
        val.get("targetUrl"),
        val.get("canonicalUrl"),
    ];
    let base = Url::parse(base_url).ok()?;
    for cand in candidates.into_iter().flatten() {
        let Some(raw) = cand.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Ok(joined) = base.join(raw) {
            if detect_inditex_brand(joined.as_str()) == Some("Zara") {
                return Some(joined.to_string());
            }
        }
    }
    None
}

async fn fetch_regional_raw_ajax(
    client: &Client,
    product_url: &str,
) -> Result<Result<ProductSnapshot, String>, FetchError> {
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

    for attempt in 0..=1 {
        let resp = client
            .get(ajax_url.clone())
            .header(
                header::ACCEPT,
                "application/json, text/html, application/xhtml+xml;q=0.9, */*;q=0.8",
            )
            .header(header::CACHE_CONTROL, "no-cache")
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
                detail: "Erişim kısıtlandı".to_string(),
            });
        }
        if status >= 400 {
            return Err(FetchError::Network(format!("HTTP {status}")));
        }

        let trimmed = body.trim_start();
        if trimmed.starts_with('{') {
            return match parse_product_json(trimmed, product_url) {
                Ok(snap) => Ok(Ok(snap)),
                Err(_) => Ok(Err(trimmed.to_string())),
            };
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
            let verify_resp = client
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
            let _ = verify_resp.bytes().await;
            tokio::time::sleep(Duration::from_millis(280)).await;
            continue;
        }

        return Err(FetchError::ParseError("JSON dışı yanıt".to_string()));
    }

    Err(FetchError::ChallengeFailed("Doğrulama başarısız".to_string()))
}

async fn fetch_regional_product_with_fallback(
    initial_url: &str,
    country_code: &str,
    locale_lang: &str,
    display_reference: &str,
) -> Result<ProductSnapshot, FetchError> {
    let region_client = ZaraClient::new()?;
    let mut candidates = vec![initial_url.to_string()];

    if let Some(pcode) = extract_pcode_from_url(initial_url) {
        if let Some(v1) = extract_v1_param(initial_url) {
            let slugless_v1 = format!(
                "https://www.zara.com/{country_code}/{locale_lang}/-p{pcode}.html?v1={v1}"
            );
            if !candidates.contains(&slugless_v1) {
                candidates.push(slugless_v1);
            }
        }
        let slugless = format!(
            "https://www.zara.com/{country_code}/{locale_lang}/-p{pcode}.html"
        );
        if !candidates.contains(&slugless) {
            candidates.push(slugless);
        }
    }

    let mut tried = Vec::new();
    let mut idx = 0usize;
    let mut last_err = FetchError::ParseError(
        "Ürün bu ülkede farklı katalogda veya şu an erişilemiyor".to_string(),
    );

    while idx < candidates.len() && tried.len() < 4 {
        let candidate = candidates[idx].clone();
        idx += 1;
        if tried.contains(&candidate) {
            continue;
        }
        tried.push(candidate.clone());

        match fetch_regional_raw_ajax(&region_client.client, &candidate).await {
            Ok(Ok(snap)) => return Ok(snap),
            Ok(Err(raw_json)) => {
                if let Some(redir) = extract_json_redirect_url(&raw_json, &candidate) {
                    if !tried.contains(&redir) && !candidates.contains(&redir) {
                        candidates.insert(idx, redir);
                    }
                }
            }
            Err(e @ FetchError::RateLimitedOrBlocked { .. }) => return Err(e),
            Err(e) => {
                last_err = e;
            }
        }
    }

    // Son care: urun referans koduyla ulke magazasinda ara ve bulunan ilk urun URL'sini dene
    let clean_ref = display_reference.trim();
    if !clean_ref.is_empty() && clean_ref != "—" {
        if let Ok(mut search_url) = Url::parse(&format!(
            "https://www.zara.com/{country_code}/{locale_lang}/search/products"
        )) {
            search_url
                .query_pairs_mut()
                .append_pair("searchTerm", clean_ref)
                .append_pair("ajax", "true");
            if let Ok(raw) = region_client
                .get_json_with_akamai(
                    &search_url,
                    &format!("https://www.zara.com/{country_code}/{locale_lang}/"),
                )
                .await
            {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(prod_url) = find_first_product_url_in_search(&val, country_code, locale_lang) {
                        if let Ok(Ok(snap)) = fetch_regional_raw_ajax(&region_client.client, &prod_url).await {
                            return Ok(snap);
                        }
                    }
                }
            }
        }
    }

    Err(last_err)
}

fn find_first_product_url_in_search(
    val: &serde_json::Value,
    country_code: &str,
    locale_lang: &str,
) -> Option<String> {
    let groups = val.get("productGroups").and_then(|v| v.as_array())?;
    for g in groups {
        let Some(elements) = g.get("elements").and_then(|v| v.as_array()) else {
            continue;
        };
        for el in elements {
            let Some(comps) = el.get("commercialComponents").and_then(|v| v.as_array()) else {
                continue;
            };
            for c in comps {
                let seo = c.get("seo")?;
                let keyword = seo.get("keyword").and_then(|v| v.as_str())?;
                let seo_id = seo.get("seoProductId").and_then(|v| v.as_str())?;
                let disc = seo
                    .get("discernProductId")
                    .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                if !keyword.is_empty() && !seo_id.is_empty() {
                    let mut u = format!(
                        "https://www.zara.com/{country_code}/{locale_lang}/{keyword}-p{seo_id}.html"
                    );
                    if let Some(v1) = disc {
                        u.push_str(&format!("?v1={v1}"));
                    }
                    return Some(u);
                }
            }
        }
    }
    None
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
    fn extracts_pcode_and_json_redirect_urls() {
        assert_eq!(
            extract_pcode_from_url("https://www.zara.com/tr/tr/ceket-p04341741.html?v1=609450316")
                .as_deref(),
            Some("04341741")
        );
        let redir_json = r#"{"redirectUrl":"/es/es/chaqueta-p04341741.html?v1=999"}"#;
        assert_eq!(
            extract_json_redirect_url(
                redir_json,
                "https://www.zara.com/es/es/ceket-p04341741.html"
            )
            .as_deref(),
            Some("https://www.zara.com/es/es/chaqueta-p04341741.html?v1=999")
        );
    }

    #[test]
    fn builds_regional_product_urls_preserving_v1_and_slug() {
        let tr = "https://www.zara.com/tr/tr/sample-jacket-p04341741.html?v1=609450316&ajax=true";
        assert_eq!(
            build_regional_product_url(tr, "es", "es").unwrap(),
            "https://www.zara.com/es/es/sample-jacket-p04341741.html?v1=609450316"
        );
        assert_eq!(
            build_regional_product_url(tr, "de", "de").unwrap(),
            "https://www.zara.com/de/de/sample-jacket-p04341741.html?v1=609450316"
        );
        assert_eq!(
            build_regional_product_url(tr, "uk", "en").unwrap(),
            "https://www.zara.com/uk/en/sample-jacket-p04341741.html?v1=609450316"
        );
    }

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

    #[test]
    fn skips_malformed_meta_refresh_tag_and_parses_valid_one() {
        let html = r#"<html><head>
            <meta http-equiv="refresh" />
            <meta http-equiv="refresh" content="invalid">
            <meta http-equiv="refresh" content="4; URL='/tr/tr/next.html?ajax=true&amp;v1=7'" />
        </head></html>"#;
        assert_eq!(
            parse_akamai_meta_refresh(html),
            Some((4, "/tr/tr/next.html?ajax=true&v1=7".to_string()))
        );
    }

    #[test]
    fn extract_store_id_handles_utf8_prefix_and_url_fallback() {
        let json = r#"{"title":"Şık Çift Taraflı Ürün","meta":{"storeId": 11766}}"#;
        assert_eq!(
            extract_store_id(json, "https://www.zara.com/es/es/test.html").as_deref(),
            Some("11766")
        );
        assert_eq!(
            extract_store_id("{}", "https://www.zara.com/tr/tr/test.html").as_deref(),
            Some("11766")
        );
    }
}
