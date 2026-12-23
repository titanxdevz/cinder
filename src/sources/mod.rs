pub mod deezer;
pub mod http;
pub mod jiosaavn;
pub mod lyrics;
pub mod matching;
pub mod soundcloud;
pub mod sponsorblock;
pub mod spotify;
pub mod youtube;

use crate::config::Config;
use crate::protocol::{
    encode_track, LoadResult, PlaylistData, PlaylistInfo, Severity, Track, TrackInfo,
};
use tracing::{debug, warn};

/// Classified form of a Lavalink track-loading identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentifierKind {
    Empty,
    YouTubeSearch { query: String, music: bool },
    SoundCloudSearch(String),
    SpotifySearch(String),
    JioSaavn(String),
    Deezer(String),
    YouTubeUrl(String),
    SoundCloudUrl(String),
    SpotifyUrl(String),
    HttpUrl(String),
    Unknown(String),
}

/// Unified Lavalink v4 track loader across all enabled sources.
pub async fn load_tracks(client: &reqwest::Client, cfg: &Config, identifier: &str) -> LoadResult {
    let kind = classify_identifier(identifier);
    debug!(identifier = %identifier, ?kind, "loading tracks");

    match kind {
        IdentifierKind::Empty => LoadResult::empty(),

        IdentifierKind::YouTubeSearch { query, music } => {
            if !cfg.sources.youtube {
                return source_disabled("YouTube");
            }
            if query.is_empty() {
                return LoadResult::empty();
            }
            youtube::search(client, cfg, &query, music).await
        }

        IdentifierKind::YouTubeUrl(url) => {
            if !cfg.sources.youtube {
                return source_disabled("YouTube");
            }
            youtube::load_url(client, cfg, &url).await
        }

        IdentifierKind::SoundCloudSearch(query) => {
            if !cfg.sources.soundcloud {
                return source_disabled("SoundCloud");
            }
            if query.is_empty() {
                return LoadResult::empty();
            }
            soundcloud::search(client, &query).await
        }

        IdentifierKind::SoundCloudUrl(url) => {
            if !cfg.sources.soundcloud {
                return source_disabled("SoundCloud");
            }
            soundcloud::load_url(client, &url).await
        }

        IdentifierKind::SpotifySearch(query) => {
            if !cfg.sources.spotify {
                return source_disabled("Spotify");
            }
            if query.is_empty() {
                return LoadResult::empty();
            }
            spotify::search(client, cfg, &query).await
        }

        IdentifierKind::SpotifyUrl(url) => {
            if !cfg.sources.spotify {
                return source_disabled("Spotify");
            }
            spotify::load_url(client, cfg, &url).await
        }

        IdentifierKind::JioSaavn(id) => jiosaavn::load_jiosaavn(client, &id).await,

        IdentifierKind::Deezer(id) => deezer::load_deezer(client, &id).await,

        IdentifierKind::HttpUrl(url) => {
            if !cfg.sources.http {
                return source_disabled("HTTP");
            }
            http::load_url(client, &url).await
        }

        IdentifierKind::Unknown(_) => LoadResult::empty(),
    }
}

/// Return the ordered source fallback chain for a primary source manager.
pub fn parse_fallback_chain(primary: &str) -> Vec<&'static str> {
    match primary.trim().to_ascii_lowercase().as_str() {
        "spotify" => vec!["spotify", "youtube", "soundcloud"],
        "youtube" | "ytm" | "ytmusic" => vec!["youtube", "soundcloud"],
        "soundcloud" => vec!["soundcloud", "youtube"],
        "http" => vec!["http"],
        _ => Vec::new(),
    }
}

/// Classify a raw identifier string into a source route.
pub fn classify_identifier(identifier: &str) -> IdentifierKind {
    let trimmed = identifier.trim();
    if trimmed.is_empty() {
        return IdentifierKind::Empty;
    }

    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "ytmsearch:") {
        return IdentifierKind::YouTubeSearch {
            query: rest.trim().to_string(),
            music: true,
        };
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "ytsearch:") {
        return IdentifierKind::YouTubeSearch {
            query: rest.trim().to_string(),
            music: false,
        };
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "scsearch:") {
        return IdentifierKind::SoundCloudSearch(rest.trim().to_string());
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "spsearch:") {
        return IdentifierKind::SpotifySearch(rest.trim().to_string());
    }
    if strip_prefix_ignore_ascii_case(trimmed, "jssearch:").is_some() {
        return IdentifierKind::JioSaavn(trimmed.to_string());
    }
    if strip_prefix_ignore_ascii_case(trimmed, "dzsearch:").is_some() {
        return IdentifierKind::Deezer(trimmed.to_string());
    }

    // Handle spotify:<type>:<id> URIs
    if let Some(url) = spotify_uri_to_url(trimmed) {
        return IdentifierKind::SpotifyUrl(url);
    }

    if is_http_url(trimmed) {
        if let Some(host) = extract_host(trimmed) {
            if is_youtube_host(host) {
                return IdentifierKind::YouTubeUrl(trimmed.to_string());
            }
            if is_soundcloud_host(host) {
                return IdentifierKind::SoundCloudUrl(trimmed.to_string());
            }
            if is_spotify_host(host) {
                return IdentifierKind::SpotifyUrl(trimmed.to_string());
            }
            if is_host_or_sub(host, "jiosaavn.com") || is_host_or_sub(host, "saavn.com") {
                return IdentifierKind::JioSaavn(trimmed.to_string());
            }
            if is_host_or_sub(host, "deezer.com") {
                return IdentifierKind::Deezer(trimmed.to_string());
            }
        }
        return IdentifierKind::HttpUrl(trimmed.to_string());
    }

    if youtube::is_video_id(trimmed) {
        return IdentifierKind::YouTubeUrl(trimmed.to_string());
    }
    IdentifierKind::Unknown(trimmed.to_string())
}

pub(crate) fn source_disabled(name: &str) -> LoadResult {
    LoadResult::error(
        format!("{name} source is disabled in configuration"),
        Severity::Common,
        "SourceDisabled",
    )
}

pub(crate) fn load_error(
    message: impl Into<String>,
    severity: Severity,
    cause: impl Into<String>,
) -> LoadResult {
    LoadResult::error(message, severity, cause)
}

pub(crate) fn playlist_result(
    name: impl Into<String>,
    selected_track: i32,
    tracks: Vec<Track>,
) -> LoadResult {
    LoadResult::Playlist(PlaylistData {
        info: PlaylistInfo {
            name: name.into(),
            selected_track,
        },
        plugin_info: serde_json::Map::new(),
        tracks,
    })
}

/// Encode a `TrackInfo` into a Lavalink v4 `Track`, returning a `LoadResult::Error`
/// on encoding failure so callers never emit an empty `encoded` payload.
pub(crate) fn try_build_track(info: TrackInfo) -> Result<Track, LoadResult> {
    match encode_track(&info) {
        Ok(encoded) => Ok(Track {
            encoded,
            info,
            plugin_info: serde_json::Map::new(),
            user_data: serde_json::Map::new(),
        }),
        Err(err) => {
            warn!(error = %err, identifier = %info.identifier, "failed to encode track");
            Err(load_error(
                format!("Failed to encode track: {err}"),
                Severity::Fault,
                "TrackEncodeError",
            ))
        }
    }
}

pub(crate) fn is_http_url(s: &str) -> bool {
    strip_prefix_ignore_ascii_case(s, "https://").is_some()
        || strip_prefix_ignore_ascii_case(s, "http://").is_some()
}

pub(crate) fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let s_bytes = s.as_bytes();
    let p_bytes = prefix.as_bytes();
    if s_bytes.get(..p_bytes.len())?.eq_ignore_ascii_case(p_bytes) {
        s.get(p_bytes.len()..)
    } else {
        None
    }
}

/// Extract the lowercase hostname (without port or userinfo) from an HTTP(S) URL.
pub(crate) fn extract_host(url: &str) -> Option<&str> {
    let after_scheme = strip_prefix_ignore_ascii_case(url, "https://")
        .or_else(|| strip_prefix_ignore_ascii_case(url, "http://"))?;

    let authority_end = after_scheme
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() {
        return None;
    }

    // Strip optional userinfo (`user:pass@host`)
    let host_port = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };

    // Strip optional port (skip IPv6 bracketed literals)
    let host = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        &host_port[..=end]
    } else {
        match host_port.find(':') {
            Some(idx) => &host_port[..idx],
            None => host_port,
        }
    };

    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

/// Extract the path portion (without query or fragment) from an HTTP(S) URL.
pub(crate) fn extract_path(url: &str) -> &str {
    let after_scheme = strip_prefix_ignore_ascii_case(url, "https://")
        .or_else(|| strip_prefix_ignore_ascii_case(url, "http://"))
        .unwrap_or(url);

    let Some(slash_idx) = after_scheme.find('/') else {
        return "/";
    };
    let path_and_rest = &after_scheme[slash_idx..];
    let end = path_and_rest
        .find(|c| matches!(c, '?' | '#'))
        .unwrap_or(path_and_rest.len());
    &path_and_rest[..end]
}

pub(crate) fn is_host_or_sub(host: &str, domain: &str) -> bool {
    let h = host.as_bytes();
    let d = domain.as_bytes();
    if h.eq_ignore_ascii_case(d) {
        return true;
    }
    if h.len() <= d.len() {
        return false;
    }
    let split = h.len() - d.len();
    h.get(split - 1) == Some(&b'.')
        && h.get(split..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(d))
}

pub(crate) fn is_youtube_host(host: &str) -> bool {
    is_host_or_sub(host, "youtube.com")
        || is_host_or_sub(host, "youtu.be")
        || is_host_or_sub(host, "youtube-nocookie.com")
}

pub(crate) fn is_soundcloud_host(host: &str) -> bool {
    is_host_or_sub(host, "soundcloud.com") || is_host_or_sub(host, "snd.sc")
}

pub(crate) fn is_spotify_host(host: &str) -> bool {
    is_host_or_sub(host, "open.spotify.com") || is_host_or_sub(host, "play.spotify.com")
}

/// Convert `spotify:track:<id>` / `playlist` / `album` URIs to `https://open.spotify.com/...`.
pub(crate) fn spotify_uri_to_url(s: &str) -> Option<String> {
    let rest = strip_prefix_ignore_ascii_case(s, "spotify:")?;
    let mut parts = rest.split(':');
    let kind = parts.next()?.to_ascii_lowercase();
    let id = parts.next()?;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    match kind.as_str() {
        "track" | "playlist" | "album" => Some(format!("https://open.spotify.com/{kind}/{id}")),
        _ => None,
    }
}

/// Percent-encode a string for use in URL query parameters.
pub(crate) fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Percent-decode a URL path/filename component.
pub(crate) fn url_decode_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_search_prefixes() {
        assert_eq!(
            classify_identifier("ytsearch:lofi hip hop"),
            IdentifierKind::YouTubeSearch {
                query: "lofi hip hop".into(),
                music: false
            }
        );
        assert_eq!(
            classify_identifier("YTMSEARCH:daft punk"),
            IdentifierKind::YouTubeSearch {
                query: "daft punk".into(),
                music: true
            }
        );
        assert_eq!(
            classify_identifier("scsearch: synthwave "),
            IdentifierKind::SoundCloudSearch("synthwave".into())
        );
        assert_eq!(
            classify_identifier("spsearch:blinding lights"),
            IdentifierKind::SpotifySearch("blinding lights".into())
        );
    }

    #[test]
    fn classify_urls() {
        assert_eq!(
            classify_identifier("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            IdentifierKind::YouTubeUrl("https://www.youtube.com/watch?v=dQw4w9WgXcQ".into())
        );
        assert_eq!(
            classify_identifier("https://youtu.be/dQw4w9WgXcQ"),
            IdentifierKind::YouTubeUrl("https://youtu.be/dQw4w9WgXcQ".into())
        );
        assert_eq!(
            classify_identifier("https://music.youtube.com/watch?v=abc"),
            IdentifierKind::YouTubeUrl("https://music.youtube.com/watch?v=abc".into())
        );
        assert_eq!(
            classify_identifier("https://soundcloud.com/artist/track"),
            IdentifierKind::SoundCloudUrl("https://soundcloud.com/artist/track".into())
        );
        assert_eq!(
            classify_identifier("https://on.soundcloud.com/abc12"),
            IdentifierKind::SoundCloudUrl("https://on.soundcloud.com/abc12".into())
        );
        assert_eq!(
            classify_identifier("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"),
            IdentifierKind::SpotifyUrl(
                "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT".into()
            )
        );
        assert_eq!(
            classify_identifier("spotify:track:4cOdK2wGLETKBW3PvgPWqT"),
            IdentifierKind::SpotifyUrl(
                "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT".into()
            )
        );
        assert_eq!(
            classify_identifier("https://cdn.example.com/audio/song.mp3"),
            IdentifierKind::HttpUrl("https://cdn.example.com/audio/song.mp3".into())
        );
        assert_eq!(
            classify_identifier("http://stream.example.com:8000/radio"),
            IdentifierKind::HttpUrl("http://stream.example.com:8000/radio".into())
        );
    }

    #[test]
    fn classify_empty_and_unknown() {
        assert_eq!(classify_identifier("   "), IdentifierKind::Empty);
        assert_eq!(
            classify_identifier("not a url or prefix"),
            IdentifierKind::Unknown("not a url or prefix".into())
        );
    }

    #[test]
    fn extract_host_variants() {
        assert_eq!(
            extract_host("https://www.youtube.com/watch?v=1"),
            Some("www.youtube.com")
        );
        assert_eq!(
            extract_host("http://stream.test:8080/live"),
            Some("stream.test")
        );
        assert_eq!(
            extract_host("https://user:pass@open.spotify.com/track/1"),
            Some("open.spotify.com")
        );
        assert_eq!(extract_host("https://example.com"), Some("example.com"));
        assert_eq!(extract_host("ftp://example.com/file"), None);
    }

    #[test]
    fn host_suffix_boundary() {
        assert!(is_youtube_host("youtube.com"));
        assert!(is_youtube_host("music.youtube.com"));
        assert!(!is_youtube_host("notyoutube.com"));
        assert!(is_soundcloud_host("on.soundcloud.com"));
        assert!(!is_soundcloud_host("fakesoundcloud.com"));
    }

    #[test]
    fn url_encode_decode_roundtrip() {
        let raw = "hello world & foo/bar?baz=1";
        let enc = url_encode(raw);
        assert_eq!(enc, "hello%20world%20%26%20foo%2Fbar%3Fbaz%3D1");
        assert_eq!(url_decode_component(&enc), raw);
    }

    #[test]
    fn multibyte_utf8_identifiers_never_panic() {
        // Emoji, Hindi, and CJK strings whose byte offsets would split UTF-8 code points
        let cases = [
            "🔥🎵🚀",
            "नमस्ते दुनिया संगीत",
            "日本語のテスト音楽",
            "ytsearch:🔥 नमस्ते 音楽",
            "https://🔥.youtube.com/watch?v=1",
            "https://नमस्ते.com/track.mp3",
            "https://日本語.soundcloud.com/a/b",
        ];
        for input in cases {
            let _ = classify_identifier(input);
            let _ = strip_prefix_ignore_ascii_case(input, "ytsearch:");
            let _ = strip_prefix_ignore_ascii_case(input, "ytmsearch:");
            let _ = strip_prefix_ignore_ascii_case(input, "https://");
            let _ = is_host_or_sub(input, "youtube.com");
            let _ = is_host_or_sub(input, "soundcloud.com");
        }
        assert_eq!(strip_prefix_ignore_ascii_case("🎵music", "ytsearch:"), None);
        assert!(!is_host_or_sub("🎵a.youtube.com", "notyoutube.com"));
        assert!(is_host_or_sub("🎵.youtube.com", "youtube.com"));
    }

    #[test]
    fn try_build_track_propagates_encode_error() {
        let oversized = "a".repeat(u16::MAX as usize + 1);
        let info = TrackInfo {
            identifier: "id".into(),
            is_seekable: true,
            author: "author".into(),
            length: 0,
            is_stream: false,
            position: 0,
            title: oversized,
            uri: None,
            artwork_url: None,
            isrc: None,
            source_name: "http".into(),
        };
        let err = try_build_track(info).expect_err("oversized title must fail encoding");
        match err {
            LoadResult::Error(ex) => assert_eq!(ex.cause, "TrackEncodeError"),
            other => panic!("expected LoadResult::Error, got {other:?}"),
        }
    }

    #[test]
    fn fallback_chains() {
        assert_eq!(
            parse_fallback_chain("spotify"),
            vec!["spotify", "youtube", "soundcloud"]
        );
        assert_eq!(
            parse_fallback_chain("YouTube"),
            vec!["youtube", "soundcloud"]
        );
        assert_eq!(
            parse_fallback_chain("soundcloud"),
            vec!["soundcloud", "youtube"]
        );
        assert_eq!(parse_fallback_chain("http"), vec!["http"]);
        assert!(parse_fallback_chain("unknown").is_empty());
    }
}
