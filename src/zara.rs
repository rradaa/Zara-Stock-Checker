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
