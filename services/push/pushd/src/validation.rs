//! Input validation for UnifiedPush v2 registrations and backend URLs.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use url::Url;
use zbus::names::WellKnownName;

/// UnifiedPush spec maximum length of a connection token in bytes.
pub const MAX_TOKEN_BYTES: usize = 100;
/// Maximum length of a human-readable registration description in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 256;
/// Maximum accepted push payload size (RFC 8291 / UnifiedPush 4 KiB cap, with slack for framing).
pub const MAX_PAYLOAD_BYTES: usize = 16 * 1024;

/// Validates a UnifiedPush connection token.
pub fn validate_token(token: &str) -> Result<&str, &'static str> {
    if token.is_empty() {
        return Err("token must not be empty");
    }
    if token.len() > MAX_TOKEN_BYTES {
        return Err("token exceeds 100 bytes");
    }
    if token.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("token contains control characters");
    }
    Ok(token)
}

/// Validates a connector's D-Bus well-known service name.
pub fn validate_service_name(service: &str) -> Result<&str, &'static str> {
    if service.is_empty() {
        return Err("service name must not be empty");
    }
    if WellKnownName::try_from(service).is_err() {
        return Err("invalid D-Bus well-known service name");
    }
    if service.starts_with("org.unifiedpush.Distributor.")
        || service == "org.freedesktop.DBus"
        || service == "org.denialwm.Push"
    {
        return Err("reserved D-Bus service name");
    }
    Ok(service)
}

/// Validates and canonicalizes an uncompressed P-256 VAPID public key (RFC 8292).
///
/// Accepts base64url with or without `=` padding and returns the canonical
/// 87-character unpadded base64url representation (65 raw bytes starting with `0x04`).
pub fn validate_vapid(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD
        .decode(trimmed)
        .map_err(|_| "vapid key is not valid base64url")?;
    if bytes.len() != 65 || bytes[0] != 0x04 {
        return Err("vapid key must be a 65-byte uncompressed P-256 public key");
    }
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Sanitizes an optional registration description.
pub fn sanitize_description(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect();
    if cleaned.len() <= MAX_DESCRIPTION_BYTES {
        return cleaned;
    }
    let mut end = MAX_DESCRIPTION_BYTES;
    while end > 0 && !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    cleaned[..end].to_owned()
}

/// Validates an Autopush WebSocket URL (`ws://` or `wss://`).
pub fn validate_autopush_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid Autopush URL: {e}"))?;
    match parsed.scheme() {
        "ws" | "wss" => {}
        other => return Err(format!("Autopush URL must use ws or wss, got {other}")),
    }
    if parsed.host_str().is_none() {
        return Err("Autopush URL must include a host".into());
    }
    Ok(parsed.to_string())
}

/// Validates and normalizes an ntfy base URL (`http://` or `https://`).
pub fn validate_ntfy_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid ntfy URL: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("ntfy URL must use http or https, got {other}")),
    }
    if parsed.host_str().is_none() {
        return Err("ntfy URL must include a host".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("ntfy base URL must not contain a query or fragment".into());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_tokens() {
        assert!(validate_token("550e8400-e29b-41d4-a716-446655440000").is_ok());
        assert!(validate_token("").is_err());
        assert!(validate_token(&"a".repeat(101)).is_err());
        assert!(validate_token("bad\ntoken").is_err());
    }

    #[test]
    fn validates_service_names() {
        assert!(validate_service_name("org.kde.neochat").is_ok());
        assert!(validate_service_name("im.fluffychat.FluffyChat.UnifiedPush").is_ok());
        assert!(validate_service_name(":1.42").is_err());
        assert!(validate_service_name("not_a_bus_name").is_err());
        assert!(validate_service_name("org.unifiedpush.Distributor.phonewave").is_err());
        assert!(validate_service_name("org.denialwm.Push").is_err());
    }

    #[test]
    fn validates_and_canonicalizes_vapid_keys() {
        let mut raw = [0u8; 65];
        raw[0] = 0x04;
        for (i, byte) in raw[1..].iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(7);
        }
        let encoded = URL_SAFE_NO_PAD.encode(raw);
        assert_eq!(encoded.len(), 87);
        assert!(encoded.starts_with('B'));
        assert_eq!(validate_vapid(&encoded).unwrap(), encoded);
        assert_eq!(validate_vapid(&format!("{encoded}=")).unwrap(), encoded);

        raw[0] = 0x02;
        assert!(validate_vapid(&URL_SAFE_NO_PAD.encode(raw)).is_err());
        assert!(validate_vapid("too-short").is_err());
    }

    #[test]
    fn validates_server_urls() {
        assert_eq!(
            validate_autopush_url("wss://push.services.mozilla.com/").unwrap(),
            "wss://push.services.mozilla.com/"
        );
        assert!(validate_autopush_url("https://push.services.mozilla.com/").is_err());

        assert_eq!(
            validate_ntfy_url("https://ntfy.sh/").unwrap(),
            "https://ntfy.sh"
        );
        assert_eq!(
            validate_ntfy_url("https://push.example.org/ntfy/").unwrap(),
            "https://push.example.org/ntfy"
        );
        assert!(validate_ntfy_url("wss://ntfy.sh").is_err());
        assert!(validate_ntfy_url("https://ntfy.sh?up=1").is_err());
    }
}
