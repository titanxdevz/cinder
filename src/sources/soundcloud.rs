use crate::protocol::{LoadResult, Severity, TrackInfo};
use crate::sources::{load_error, try_build_track, url_encode};
use serde::Deserialize;
use std::time::Duration;
use tracing::debug;

const OEMBED_TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = "Cinder/0.1 (Lavalink v4 compatible)";

#[derive(Debug, Deserialize)]
struct SoundCloudOEmbed {
    title: Option<String>,
    author_name: Option<String>,
    #[allow(dead_code)]
    author_url: Option<String>,
    thumbnail_url: Option<String>,
}

/// Search SoundCloud tracks.
///
/// SoundCloud's public API v2 requires a dynamically-issued `client_id`.
/// Without one configured, this gracefully returns `LoadResult::empty()`.
pub async fn search(_client: &reqwest::Client, query: &str) -> LoadResult {
    debug!(query = %query, "scsearch is unavailable without a SoundCloud client_id; returning empty");
    LoadResult::empty()
}

/// Resolve a SoundCloud URL using the public oEmbed endpoint.
pub async fn load_url(client: &reqwest::Client, url: &str) -> LoadResult {
    let oembed_url = format!(
        "https://soundcloud.com/oembed?format=json&url={}",
        url_encode(url)
    );

    let resp = match client
        .get(&oembed_url)
        .timeout(OEMBED_TIMEOUT)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            debug!(url = %url, error = %err, "SoundCloud oEmbed request failed");
            return load_error(
                format!("Failed to reach SoundCloud oEmbed: {err}"),
                Severity::Common,
                "SoundCloudNetworkError",
            );
        }
    };

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return LoadResult::empty();
    }

    if !resp.status().is_success() {
        debug!(url = %url, status = %resp.status(), "SoundCloud oEmbed returned non-success");
        return LoadResult::empty();
    }

    let data: SoundCloudOEmbed = match resp.json().await {
        Ok(d) => d,
        Err(err) => {
            debug!(url = %url, error = %err, "SoundCloud oEmbed parse failed");
            return load_error(
                "Invalid response from SoundCloud oEmbed",
                Severity::Common,
                "SoundCloudParseError",
            );
        }
    };

    let Some(track) = oembed_to_track_info(url, data) else {
        return LoadResult::empty();
    };

    match try_build_track(track) {
        Ok(t) => LoadResult::Track(t),
        Err(err) => err,
    }
}

fn oembed_to_track_info(url: &str, data: SoundCloudOEmbed) -> Option<TrackInfo> {
    let raw_title = data.title?.trim().to_string();
    if raw_title.is_empty() {
        return None;
    }

    // SoundCloud oEmbed titles are often formatted as "<Title> by <Author>".
    let (title, fallback_author) = match raw_title.rsplit_once(" by ") {
        Some((t, a)) if !t.trim().is_empty() => (t.trim().to_string(), Some(a.trim().to_string())),
        _ => (raw_title, None),
    };

    let author = data
        .author_name
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
        .or(fallback_author)
        .unwrap_or_else(|| "Unknown Artist".to_string());

    Some(TrackInfo {
        identifier: url.to_string(),
        is_seekable: true,
        author,
        length: 0,
        is_stream: false,
        position: 0,
        title,
        uri: Some(url.to_string()),
        artwork_url: data.thumbnail_url.filter(|u| !u.trim().is_empty()),
        isrc: None,
        source_name: "soundcloud".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_oembed_payload() {
        let payload = SoundCloudOEmbed {
            title: Some("Midnight Drive by Neon Pulse".into()),
            author_name: Some("Neon Pulse".into()),
            author_url: None,
            thumbnail_url: Some("https://i1.sndcdn.com/artworks-123.jpg".into()),
        };
        let info = oembed_to_track_info("https://soundcloud.com/neon/midnight-drive", payload)
            .expect("should produce TrackInfo");
        assert_eq!(info.title, "Midnight Drive");
        assert_eq!(info.author, "Neon Pulse");
        assert_eq!(info.source_name, "soundcloud");
        assert_eq!(
            info.artwork_url.as_deref(),
            Some("https://i1.sndcdn.com/artworks-123.jpg")
        );
    }

    #[test]
    fn maps_oembed_without_author_name() {
        let payload = SoundCloudOEmbed {
            title: Some("Echoes by Ambient Lab".into()),
            author_name: None,
            author_url: None,
            thumbnail_url: None,
        };
        let info = oembed_to_track_info("https://soundcloud.com/ambient/echoes", payload)
            .expect("should produce TrackInfo");
        assert_eq!(info.title, "Echoes");
        assert_eq!(info.author, "Ambient Lab");
    }
}
