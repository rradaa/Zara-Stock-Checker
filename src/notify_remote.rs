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
