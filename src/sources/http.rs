use crate::protocol::{LoadResult, Severity, TrackInfo};
use crate::sources::{
    extract_host, extract_path, is_http_url, load_error, strip_prefix_ignore_ascii_case,
    try_build_track, url_decode_component,
};
use std::net::IpAddr;
use std::sync::OnceLock;
use std::time::Duration;
use tracing::debug;

const HEAD_TIMEOUT: Duration = Duration::from_secs(8);
const USER_AGENT: &str = "Cinder/0.1 (Lavalink v4 compatible)";

/// Dedicated HTTP client with redirects disabled so SSRF checks cannot be bypassed via 30x.
fn no_redirect_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(HEAD_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
}

/// Returns `true` if `ip` is a loopback, private, link-local, multicast, unspecified,
/// broadcast, IPv6 ULA, or IPv4-mapped IPv6 equivalent address that must not be fetched.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_unspecified()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || v6.is_multicast() || v6.is_unspecified() || is_ula || is_link_local
        }
    }
}

fn allow_private_http() -> bool {
    std::env::var("CINDER_ALLOW_PRIVATE_HTTP").ok().as_deref() == Some("1")
}

fn default_port_for_url(url: &str) -> u16 {
    if strip_prefix_ignore_ascii_case(url, "https://").is_some() {
        443
    } else {
        80
    }
}

fn extract_port(url: &str) -> u16 {
    let Some(after_scheme) = strip_prefix_ignore_ascii_case(url, "https://")
        .or_else(|| strip_prefix_ignore_ascii_case(url, "http://"))
    else {
        return 80;
    };
    let authority_end = after_scheme
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let host_port = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };
    let port_str = if let Some(idx) = host_port.find(']') {
        host_port.get(idx + 1..).and_then(|s| s.strip_prefix(':'))
    } else {
        host_port.split_once(':').map(|(_, p)| p)
    };
    port_str
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or_else(|| default_port_for_url(url))
}

pub(crate) async fn check_ssrf_target(url: &str) -> Result<(), LoadResult> {
    if allow_private_http() {
        return Ok(());
    }

    let Some(raw_host) = extract_host(url) else {
        return Err(load_error(
            "Invalid URL host",
            Severity::Common,
            "InvalidUrl",
        ));
    };
    let host = raw_host.trim_start_matches('[').trim_end_matches(']');

    // Direct IP literal check
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(load_error(
                format!("Refusing to fetch forbidden IP address ({ip})"),
                Severity::Common,
                "ForbiddenHost",
            ));
        }
        return Ok(());
    }

    let port = extract_port(url);
    match tokio::time::timeout(HEAD_TIMEOUT, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(addrs)) => {
            for addr in addrs {
                if is_forbidden_ip(addr.ip()) {
                    return Err(load_error(
                        format!(
                            "Refusing to fetch host '{host}' resolving to forbidden IP ({})",
                            addr.ip()
                        ),
                        Severity::Common,
                        "ForbiddenHost",
                    ));
                }
            }
            Ok(())
        }
        Ok(Err(err)) => {
            debug!(host = %host, error = %err, "DNS resolution failed for HTTP URL");
            Ok(())
        }
        Err(_) => {
            debug!(host = %host, "DNS resolution timed out for HTTP URL");
            Ok(())
        }
    }
}

/// Resolve a direct `http://` or `https://` audio URL into a Lavalink v4 `Track`.
///
/// Performs SSRF validation (unless `CINDER_ALLOW_PRIVATE_HTTP=1`) and a lightweight
/// HEAD request with redirects disabled to inspect `Content-Type`, `Content-Length`,
/// `Content-Disposition`, and ICY radio headers. Cleanly falls back to the URL basename
/// when the HEAD request fails or is rejected by the origin server.
pub async fn load_url(client: &reqwest::Client, url: &str) -> LoadResult {
    if !is_http_url(url) {
        return load_error("Unsupported URL scheme", Severity::Common, "InvalidUrl");
    }

    if let Err(err) = check_ssrf_target(url).await {
        return err;
    }

    let fallback_title = extract_basename(url).unwrap_or_else(|| "Unknown Title".to_string());
    let mut title = fallback_title;
    let mut author = "Unknown Artist".to_string();
    let mut is_stream = false;
    let length: u64 = 0;

    let head_client = no_redirect_client().unwrap_or(client);
    match head_client
        .head(url)
        .timeout(HEAD_TIMEOUT)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
    {
        Ok(resp) => {
            let headers = resp.headers();

            if let Some(ct) = headers
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
            {
                let ct_lower = ct.to_ascii_lowercase();
                debug!(url = %url, content_type = %ct_lower, status = %resp.status(), "HTTP HEAD ok");

                if resp.status().is_success() && !is_likely_media_content_type(&ct_lower) {
                    return load_error(
                        format!("URL does not appear to be a playable media resource (Content-Type: {ct})"),
                        Severity::Common,
                        "UnsupportedContentType",
                    );
                }
            }

            if let Some(icy_name) = headers.get("icy-name").and_then(|v| v.to_str().ok()) {
                let trimmed = icy_name.trim();
                if !trimmed.is_empty() {
                    title = trimmed.to_string();
                    is_stream = true;
                }
            }

            if let Some(icy_genre) = headers.get("icy-genre").and_then(|v| v.to_str().ok()) {
                let trimmed = icy_genre.trim();
                if !trimmed.is_empty() && author == "Unknown Artist" {
                    author = trimmed.to_string();
                }
            }

            if headers.contains_key("icy-metaint") || headers.contains_key("icy-br") {
                is_stream = true;
            }

            if let Some(cd) = headers
                .get(reqwest::header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok())
            {
                if let Some(filename) = parse_content_disposition_filename(cd) {
                    if !is_stream {
                        title = filename;
                    }
                }
            }

            // If no Content-Length and it's a streamable audio content-type, treat as live stream
            if !is_stream && resp.status().is_success() {
                let has_length = headers
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .is_some();
                if !has_length {
                    if let Some(ct) = headers
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                    {
                        let ct_lower = ct.to_ascii_lowercase();
                        if ct_lower.starts_with("audio/") || ct_lower.contains("mpegurl") {
                            is_stream = true;
                        }
                    }
                }
            }
        }
        Err(err) => {
            debug!(url = %url, error = %err, "HTTP HEAD failed, falling back to URL basename");
        }
    }

    let info = TrackInfo {
        identifier: url.to_string(),
        is_seekable: !is_stream,
        author,
        length,
        is_stream,
        position: 0,
        title,
        uri: Some(url.to_string()),
        artwork_url: None,
        isrc: None,
        source_name: "http".to_string(),
    };

    match try_build_track(info) {
        Ok(track) => LoadResult::Track(track),
        Err(err) => err,
    }
}

fn is_likely_media_content_type(ct_lower: &str) -> bool {
    let media_type = ct_lower.split(';').next().unwrap_or(ct_lower).trim();
    media_type.starts_with("audio/")
        || media_type.starts_with("video/")
        || matches!(
            media_type,
            "application/octet-stream"
                | "application/ogg"
                | "application/x-mpegurl"
                | "application/vnd.apple.mpegurl"
                | "binary/octet-stream"
        )
}

/// Extract a human-friendly basename from a URL path.
pub(crate) fn extract_basename(url: &str) -> Option<String> {
    let path = extract_path(url);
    let last = path.rsplit('/').find(|seg| !seg.is_empty())?;
    let decoded = url_decode_component(last);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Parse `filename*=UTF-8''...` or `filename="..."` from a `Content-Disposition` header.
pub(crate) fn parse_content_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("filename*=")
            .or_else(|| trimmed.strip_prefix("FILENAME*="))
        {
            let value = rest.trim().trim_matches('"');
            let encoded = value.split_once("''").map(|(_, v)| v).unwrap_or(value);
            let decoded = url_decode_component(encoded);
            let name = decoded.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }

    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("filename=")
            .or_else(|| trimmed.strip_prefix("FILENAME="))
        {
            let name = rest.trim().trim_matches('"').trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_from_url() {
        assert_eq!(
            extract_basename("https://example.com/music/My%20Track.mp3?token=123"),
            Some("My Track.mp3".into())
        );
        assert_eq!(extract_basename("https://example.com/"), None);
        assert_eq!(
            extract_basename("http://radio.example.com:8000/stream"),
            Some("stream".into())
        );
    }

    #[test]
    fn content_disposition_parsing() {
        assert_eq!(
            parse_content_disposition_filename("attachment; filename=\"cool song.flac\""),
            Some("cool song.flac".into())
        );
        assert_eq!(
            parse_content_disposition_filename(
                "attachment; filename*=UTF-8''my%20encoded%20file.ogg"
            ),
            Some("my encoded file.ogg".into())
        );
        assert_eq!(parse_content_disposition_filename("inline"), None);
    }

    #[test]
    fn media_content_type_detection() {
        assert!(is_likely_media_content_type("audio/mpeg; charset=binary"));
        assert!(is_likely_media_content_type("video/mp4"));
        assert!(is_likely_media_content_type(
            "application/vnd.apple.mpegurl"
        ));
        assert!(is_likely_media_content_type("application/octet-stream"));
        assert!(!is_likely_media_content_type("text/html; charset=utf-8"));
    }

    #[test]
    fn forbidden_ip_blocks_all_internal_classes() {
        let forbidden = [
            "127.0.0.1",
            "127.255.255.254",
            "::1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "fe80::1",
            "fc00::1",
            "fd12:3456::1",
            "224.0.0.1",
            "ff02::1",
            "0.0.0.0",
            "::",
            "255.255.255.255",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:169.254.169.254",
            "::ffff:192.168.0.10",
        ];
        for s in forbidden {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_forbidden_ip(ip), "expected {ip} to be forbidden");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ];
        for s in allowed {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_forbidden_ip(ip), "expected {ip} to be allowed");
        }
    }
}
