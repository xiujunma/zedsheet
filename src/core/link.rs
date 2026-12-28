//! Hyperlink normalization for cell links (issue #23 / H1).
//!
//! A user can type a bare host (`example.com`), an email (`bob@example.com`),
//! or a full URL; this module canonicalizes that into an openable target so the
//! renderer and click handler don't have to guess.
//!
//! Dangerous schemes (`javascript:`, `data:`, `vbscript:`, …) are rejected
//! both at normalize/set/deserialize time and again at open time.

use serde::{Deserialize, Deserializer};

/// Schemes allowed for stored links and for `window.open`.
const ALLOWED_PREFIXES: [&str; 4] = ["http://", "https://", "mailto:", "tel:"];

/// Normalize a user-entered (or deserialized) hyperlink target into a
/// canonical, openable URL. Returns `None` for blank input or for any
/// explicit scheme outside the allowlist (used to clear a link).
///
/// - Blank / whitespace-only → `None`.
/// - `http` / `https` / `mailto` / `tel` → kept as typed (trimmed).
/// - Any other explicit scheme (`javascript:`, `data:`, `ftp:`, …) → `None`.
/// - Looks like an email address → `mailto:` prefix.
/// - Anything else (a bare host/path like `example.com/x`) → `https://` prefix.
pub fn normalize_link(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if ALLOWED_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return Some(s.to_string());
    }
    // Explicit scheme that isn't allowlisted → reject (do not https-prefix
    // `javascript:…` into a confusing `https://javascript:…`).
    if has_explicit_scheme(&lower) {
        return None;
    }
    if is_email_like(s) {
        return Some(format!("mailto:{s}"));
    }
    Some(format!("https://{s}"))
}

/// True when `url` is safe to pass to `window.open` / navigation.
/// Belt-and-suspenders for already-stored values that skipped normalize.
pub fn is_safe_to_open(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    !lower.is_empty() && ALLOWED_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Serde helper: deserialize an optional link and run it through
/// [`normalize_link`] so workbook JSON can't smuggle `javascript:` URLs.
pub fn deserialize_link<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt.and_then(|s| normalize_link(&s)))
}

/// `scheme:` where scheme is ASCII-alphabetic (possibly empty before colon
/// is not a scheme — e.g. `foo:bar` path without `//` still counts as a
/// scheme for safety, matching browser URL parsing of `javascript:…`).
fn has_explicit_scheme(lower: &str) -> bool {
    let Some(idx) = lower.find(':') else {
        return false;
    };
    let scheme = &lower[..idx];
    !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphabetic())
}

/// A loose `local@domain.tld` check: exactly one `@`, no whitespace, and a dot
/// inside (not bounding) the domain part.
fn is_email_like(s: &str) -> bool {
    let mut parts = s.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(local), Some(domain), None) => {
            !local.is_empty()
                && !s.chars().any(char::is_whitespace)
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_is_none() {
        assert_eq!(normalize_link(""), None);
        assert_eq!(normalize_link("   "), None);
    }

    #[test]
    fn keeps_allowed_schemes() {
        assert_eq!(
            normalize_link("https://a.com"),
            Some("https://a.com".into())
        );
        assert_eq!(
            normalize_link("http://a.com/x?y=1"),
            Some("http://a.com/x?y=1".into())
        );
        assert_eq!(
            normalize_link("mailto:x@a.com"),
            Some("mailto:x@a.com".into())
        );
        assert_eq!(normalize_link("  tel:+1-555  "), Some("tel:+1-555".into()));
        // Scheme match is case-insensitive but the value is preserved verbatim.
        assert_eq!(
            normalize_link("HTTPS://A.com"),
            Some("HTTPS://A.com".into())
        );
    }

    #[test]
    fn bare_host_gets_https() {
        assert_eq!(
            normalize_link("example.com"),
            Some("https://example.com".into())
        );
        assert_eq!(
            normalize_link("example.com/path"),
            Some("https://example.com/path".into())
        );
        assert_eq!(
            normalize_link("www.example.com"),
            Some("https://www.example.com".into())
        );
    }

    #[test]
    fn email_gets_mailto() {
        assert_eq!(
            normalize_link("bob@example.com"),
            Some("mailto:bob@example.com".into())
        );
        assert_eq!(
            normalize_link("first.last@sub.example.co"),
            Some("mailto:first.last@sub.example.co".into())
        );
    }

    #[test]
    fn at_without_domain_dot_is_not_email() {
        // No dot in the domain → not email-like → treated as a path.
        assert_eq!(
            normalize_link("user@localhost"),
            Some("https://user@localhost".into())
        );
    }

    #[test]
    fn rejects_dangerous_and_unknown_schemes() {
        assert_eq!(normalize_link("javascript:alert(1)"), None);
        assert_eq!(normalize_link("JAVASCRIPT:alert(1)"), None);
        assert_eq!(normalize_link("data:text/html,<h1>x</h1>"), None);
        assert_eq!(normalize_link("vbscript:msgbox(1)"), None);
        assert_eq!(normalize_link("ftp://files.example.com/a"), None);
        assert_eq!(normalize_link("file:///etc/passwd"), None);
    }

    #[test]
    fn is_safe_to_open_allowlist() {
        assert!(is_safe_to_open("https://example.com"));
        assert!(is_safe_to_open("http://example.com"));
        assert!(is_safe_to_open("mailto:a@b.com"));
        assert!(is_safe_to_open("tel:+15551212"));
        assert!(!is_safe_to_open("javascript:alert(1)"));
        assert!(!is_safe_to_open("data:text/plain,hi"));
        assert!(!is_safe_to_open(""));
        assert!(!is_safe_to_open("example.com")); // bare host must be normalized first
    }

    #[test]
    fn deserialize_sanitizes_javascript() {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default, deserialize_with = "deserialize_link")]
            link: Option<String>,
        }
        let evil: Wrap = serde_json::from_str(r#"{"link":"javascript:alert(1)"}"#).unwrap();
        assert_eq!(evil.link, None);
        let good: Wrap = serde_json::from_str(r#"{"link":"https://ok.example"}"#).unwrap();
        assert_eq!(good.link.as_deref(), Some("https://ok.example"));
        let bare: Wrap = serde_json::from_str(r#"{"link":"ok.example"}"#).unwrap();
        assert_eq!(bare.link.as_deref(), Some("https://ok.example"));
    }
}
