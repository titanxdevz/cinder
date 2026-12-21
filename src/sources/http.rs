use crate::protocol::{LoadResult, Severity, TrackInfo};
use crate::sources::{extract_path, is_http_url, load_error, try_build_track, url_decode_component};
use std::time::Duration;
use tracing::debug;

const HEAD_TIMEOUT: Duration = Duration::from_secs(8);
const USER_AGENT: &str = "Cinder/0.1 (Lavalink v4 compatible)";

/// Resolve a direct `http://` or `https://` audio URL into a Lavalink v4 `Track`.
///
/// Performs a lightweight HEAD request to inspect `Content-Type`, `Content-Length`,
/// `Content-Disposition`, and ICY radio headers. Cleanly falls back to the URL basename
/// when the HEAD request fails or is rejected by the origin server.
pub async fn load_url(client: &reqwest::Client, url: &str) -> LoadResult {
    if !is_http_url(url) {
        return load_error("Unsupported URL scheme", Severity::Common, "InvalidUrl");
    }

    let fallback_title = extract_basename(url).unwrap_or_else(|| "Unknown Title".to_string());
    let mut title = fallback_title;
    let mut author = "Unknown Artist".to_string();
    let mut is_stream = false;
    let length: u64 = 0;

    match client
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

                if resp.status().is_success()
                    && !is_likely_media_content_type(&ct_lower)
                {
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
            let encoded = value
                .split_once("''")
                .map(|(_, v)| v)
                .unwrap_or(value);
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
        assert_eq!(extract_basename("http://radio.example.com:8000/stream"), Some("stream".into()));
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
        assert!(is_likely_media_content_type("application/vnd.apple.mpegurl"));
        assert!(is_likely_media_content_type("application/octet-stream"));
        assert!(!is_likely_media_content_type("text/html; charset=utf-8"));
    }
}
