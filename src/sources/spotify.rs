use crate::config::Config;
use crate::protocol::{LoadResult, Severity, Track, TrackInfo};
use crate::sources::{
    extract_path, load_error, playlist_result, try_build_track, url_encode, youtube,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::Deserialize;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::debug;

const API_TIMEOUT: Duration = Duration::from_secs(10);
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(30);

struct CachedToken {
    access_token: String,
    expires_at: Instant,
    client_id: String,
}

static TOKEN_CACHE: OnceLock<Mutex<Option<CachedToken>>> = OnceLock::new();

fn token_cache() -> &'static Mutex<Option<CachedToken>> {
    TOKEN_CACHE.get_or_init(|| Mutex::new(None))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpotifyResource {
    Track(String),
    Playlist(String),
    Album(String),
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct SpotifyImage {
    url: String,
}

#[derive(Debug, Deserialize)]
struct SpotifyArtist {
    name: String,
}

#[derive(Debug, Deserialize)]
struct SpotifyExternalIds {
    #[serde(default)]
    isrc: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpotifyExternalUrls {
    #[serde(default)]
    spotify: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpotifyAlbumBrief {
    #[serde(default)]
    images: Vec<SpotifyImage>,
}

#[derive(Debug, Deserialize)]
struct SpotifyTrack {
    id: Option<String>,
    name: String,
    #[serde(default)]
    artists: Vec<SpotifyArtist>,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    external_ids: Option<SpotifyExternalIds>,
    #[serde(default)]
    external_urls: Option<SpotifyExternalUrls>,
    #[serde(default)]
    album: Option<SpotifyAlbumBrief>,
}

#[derive(Debug, Deserialize)]
struct SpotifyPlaylistItem {
    track: Option<SpotifyTrack>,
}

#[derive(Debug, Deserialize)]
struct SpotifyPlaylistTracks {
    items: Vec<SpotifyPlaylistItem>,
}

#[derive(Debug, Deserialize)]
struct SpotifyPlaylist {
    name: String,
    tracks: SpotifyPlaylistTracks,
}

#[derive(Debug, Deserialize)]
struct SpotifyAlbumTracks {
    items: Vec<SpotifyTrack>,
}

#[derive(Debug, Deserialize)]
struct SpotifyAlbum {
    name: String,
    #[serde(default)]
    images: Vec<SpotifyImage>,
    tracks: SpotifyAlbumTracks,
}

#[derive(Debug, Deserialize)]
struct SpotifySearchTracks {
    items: Vec<SpotifyTrack>,
}

#[derive(Debug, Deserialize)]
struct SpotifySearchResponse {
    tracks: Option<SpotifySearchTracks>,
}

#[derive(Debug, Deserialize)]
struct SpotifyOEmbed {
    title: Option<String>,
    thumbnail_url: Option<String>,
}

/// Search Spotify tracks via Web API (client-credentials).
///
/// If Spotify credentials are not configured (or search returns empty), falls back
/// to YouTube search when `cfg.sources.youtube` is enabled.
pub async fn search(client: &reqwest::Client, cfg: &Config, query: &str) -> LoadResult {
    if !has_credentials(cfg) {
        if cfg.sources.youtube {
            debug!(query = %query, "Spotify credentials not set; falling back to YouTube search");
            return youtube::search(client, cfg, query, false).await;
        }
        return load_error(
            "Spotify credentials are not configured (set sources.spotify_client_id and sources.spotify_client_secret)",
            Severity::Common,
            "SpotifyNotConfigured",
        );
    }

    let token = match get_access_token(client, cfg).await {
        Ok(t) => t,
        Err(err) => {
            if cfg.sources.youtube {
                debug!(error = %err, "Spotify token failed; falling back to YouTube search");
                return youtube::search(client, cfg, query, false).await;
            }
            return load_error(err, Severity::Common, "SpotifyAuthError");
        }
    };

    let url = format!(
        "https://api.spotify.com/v1/search?q={}&type=track&limit=10",
        url_encode(query)
    );
    let resp = match client
        .get(&url)
        .timeout(API_TIMEOUT)
        .bearer_auth(&token)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            debug!(status = %r.status(), "Spotify search returned non-success");
            return if cfg.sources.youtube {
                youtube::search(client, cfg, query, false).await
            } else {
                LoadResult::empty()
            };
        }
        Err(err) => {
            debug!(error = %err, "Spotify search request failed");
            return if cfg.sources.youtube {
                youtube::search(client, cfg, query, false).await
            } else {
                load_error(
                    format!("Spotify search failed: {err}"),
                    Severity::Common,
                    "SpotifyNetworkError",
                )
            };
        }
    };

    let data: SpotifySearchResponse = match resp.json().await {
        Ok(d) => d,
        Err(err) => {
            return load_error(
                format!("Invalid Spotify search JSON: {err}"),
                Severity::Fault,
                "SpotifyParseError",
            );
        }
    };

    let mut tracks: Vec<Track> = Vec::new();
    for t in data.tracks.map(|t| t.items).unwrap_or_default() {
        match try_build_track(spotify_track_to_info(t, None)) {
            Ok(track) => tracks.push(track),
            Err(err) => return err,
        }
    }

    if tracks.is_empty() {
        if cfg.sources.youtube {
            return youtube::search(client, cfg, query, false).await;
        }
        LoadResult::empty()
    } else {
        LoadResult::Search(tracks)
    }
}

/// Resolve an `open.spotify.com` URL (track, playlist, or album).
pub async fn load_url(client: &reqwest::Client, cfg: &Config, url: &str) -> LoadResult {
    let Some(resource) = parse_spotify_url(url) else {
        return load_error(
            "Unsupported Spotify URL (expected track, playlist, or album)",
            Severity::Common,
            "InvalidSpotifyUrl",
        );
    };

    if !has_credentials(cfg) {
        return load_oembed_fallback(client, url, &resource).await;
    }

    let token = match get_access_token(client, cfg).await {
        Ok(t) => t,
        Err(err) => return load_error(err, Severity::Common, "SpotifyAuthError"),
    };

    match resource {
        SpotifyResource::Track(id) => fetch_track(client, &token, &id).await,
        SpotifyResource::Playlist(id) => fetch_playlist(client, &token, &id).await,
        SpotifyResource::Album(id) => fetch_album(client, &token, &id).await,
    }
}

fn has_credentials(cfg: &Config) -> bool {
    !cfg.sources.spotify_client_id.trim().is_empty()
        && !cfg.sources.spotify_client_secret.trim().is_empty()
}

async fn get_access_token(client: &reqwest::Client, cfg: &Config) -> Result<String, String> {
    let client_id = cfg.sources.spotify_client_id.trim();
    let client_secret = cfg.sources.spotify_client_secret.trim();

    let mut guard = token_cache().lock().await;
    if let Some(cached) = guard.as_ref() {
        if cached.client_id == client_id && Instant::now() < cached.expires_at {
            return Ok(cached.access_token.clone());
        }
    }

    let basic = STANDARD.encode(format!("{client_id}:{client_secret}"));
    let resp = client
        .post("https://accounts.spotify.com/api/token")
        .timeout(API_TIMEOUT)
        .header(reqwest::header::AUTHORIZATION, format!("Basic {basic}"))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body("grant_type=client_credentials")
        .send()
        .await
        .map_err(|e| format!("Failed to request Spotify access token: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Spotify token endpoint returned HTTP {}",
            resp.status()
        ));
    }

    let tok: TokenResponse = resp
        .json()
        .await
        .map_err(|e| format!("Invalid Spotify token JSON: {e}"))?;

    let ttl = Duration::from_secs(tok.expires_in).saturating_sub(TOKEN_REFRESH_MARGIN);
    let expires_at = Instant::now() + ttl;
    let access_token = tok.access_token.clone();

    *guard = Some(CachedToken {
        access_token: tok.access_token,
        expires_at,
        client_id: client_id.to_string(),
    });

    Ok(access_token)
}

async fn fetch_track(client: &reqwest::Client, token: &str, id: &str) -> LoadResult {
    let url = format!("https://api.spotify.com/v1/tracks/{id}");
    let resp = match client
        .get(&url)
        .timeout(API_TIMEOUT)
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => return LoadResult::empty(),
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return load_error(
                format!("Spotify API error ({})", r.status()),
                Severity::Common,
                "SpotifyApiError",
            );
        }
        Err(err) => {
            return load_error(
                format!("Spotify API request failed: {err}"),
                Severity::Common,
                "SpotifyNetworkError",
            );
        }
    };

    match resp.json::<SpotifyTrack>().await {
        Ok(track) => match try_build_track(spotify_track_to_info(track, None)) {
            Ok(t) => LoadResult::Track(t),
            Err(err) => err,
        },
        Err(err) => load_error(
            format!("Invalid Spotify track JSON: {err}"),
            Severity::Fault,
            "SpotifyParseError",
        ),
    }
}

async fn fetch_playlist(client: &reqwest::Client, token: &str, id: &str) -> LoadResult {
    let url = format!("https://api.spotify.com/v1/playlists/{id}");
    let resp = match client
        .get(&url)
        .timeout(API_TIMEOUT)
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => return LoadResult::empty(),
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return load_error(
                format!("Spotify API error ({})", r.status()),
                Severity::Common,
                "SpotifyApiError",
            );
        }
        Err(err) => {
            return load_error(
                format!("Spotify API request failed: {err}"),
                Severity::Common,
                "SpotifyNetworkError",
            );
        }
    };

    let playlist: SpotifyPlaylist = match resp.json().await {
        Ok(p) => p,
        Err(err) => {
            return load_error(
                format!("Invalid Spotify playlist JSON: {err}"),
                Severity::Fault,
                "SpotifyParseError",
            );
        }
    };

    let mut tracks: Vec<Track> = Vec::new();
    for item in playlist.tracks.items {
        if let Some(t) = item.track {
            match try_build_track(spotify_track_to_info(t, None)) {
                Ok(track) => tracks.push(track),
                Err(err) => return err,
            }
        }
    }

    if tracks.is_empty() {
        LoadResult::empty()
    } else {
        playlist_result(playlist.name, 0, tracks)
    }
}

async fn fetch_album(client: &reqwest::Client, token: &str, id: &str) -> LoadResult {
    let url = format!("https://api.spotify.com/v1/albums/{id}");
    let resp = match client
        .get(&url)
        .timeout(API_TIMEOUT)
        .bearer_auth(token)
        .send()
        .await
    {
        Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => return LoadResult::empty(),
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return load_error(
                format!("Spotify API error ({})", r.status()),
                Severity::Common,
                "SpotifyApiError",
            );
        }
        Err(err) => {
            return load_error(
                format!("Spotify API request failed: {err}"),
                Severity::Common,
                "SpotifyNetworkError",
            );
        }
    };

    let album: SpotifyAlbum = match resp.json().await {
        Ok(a) => a,
        Err(err) => {
            return load_error(
                format!("Invalid Spotify album JSON: {err}"),
                Severity::Fault,
                "SpotifyParseError",
            );
        }
    };

    let artwork = album.images.first().map(|i| i.url.clone());
    let mut tracks: Vec<Track> = Vec::new();
    for t in album.tracks.items {
        match try_build_track(spotify_track_to_info(t, artwork.clone())) {
            Ok(track) => tracks.push(track),
            Err(err) => return err,
        }
    }

    if tracks.is_empty() {
        LoadResult::empty()
    } else {
        playlist_result(album.name, 0, tracks)
    }
}

async fn load_oembed_fallback(
    client: &reqwest::Client,
    url: &str,
    resource: &SpotifyResource,
) -> LoadResult {
    let oembed_url = format!("https://open.spotify.com/oembed?url={}", url_encode(url));
    let Ok(resp) = client.get(&oembed_url).timeout(API_TIMEOUT).send().await else {
        return load_error(
            "Spotify credentials not configured and oEmbed lookup failed",
            Severity::Common,
            "SpotifyNotConfigured",
        );
    };

    if !resp.status().is_success() {
        return load_error(
            "Spotify credentials not configured (set sources.spotify_client_id and sources.spotify_client_secret)",
            Severity::Common,
            "SpotifyNotConfigured",
        );
    }

    let Ok(data) = resp.json::<SpotifyOEmbed>().await else {
        return LoadResult::empty();
    };
    let Some(title) = data
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    else {
        return LoadResult::empty();
    };

    let id = match resource {
        SpotifyResource::Track(id) | SpotifyResource::Playlist(id) | SpotifyResource::Album(id) => {
            id.clone()
        }
    };

    let info = TrackInfo {
        identifier: id,
        is_seekable: true,
        author: "Spotify".to_string(),
        length: 0,
        is_stream: false,
        position: 0,
        title,
        uri: Some(url.to_string()),
        artwork_url: data.thumbnail_url.filter(|u| !u.is_empty()),
        isrc: None,
        source_name: "spotify".to_string(),
    };
    match try_build_track(info) {
        Ok(t) => LoadResult::Track(t),
        Err(err) => err,
    }
}

/// Parse `https://open.spotify.com/(intl-xx/)?(track|playlist|album)/<id>`.
pub fn parse_spotify_url(url: &str) -> Option<SpotifyResource> {
    let path = extract_path(url);
    let mut segments = path.split('/').filter(|s| !s.is_empty()).peekable();

    // Skip optional locale segment such as `intl-en`
    if let Some(first) = segments.peek() {
        if first.starts_with("intl-") {
            segments.next();
        }
    }

    let kind = segments.next()?;
    let id = segments.next()?;
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }

    match kind {
        "track" => Some(SpotifyResource::Track(id.to_string())),
        "playlist" => Some(SpotifyResource::Playlist(id.to_string())),
        "album" => Some(SpotifyResource::Album(id.to_string())),
        _ => None,
    }
}

fn spotify_track_to_info(track: SpotifyTrack, fallback_artwork: Option<String>) -> TrackInfo {
    let id = track.id.clone().unwrap_or_default();
    let author = if track.artists.is_empty() {
        "Unknown Artist".to_string()
    } else {
        track
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let uri = track.external_urls.and_then(|u| u.spotify).or_else(|| {
        if id.is_empty() {
            None
        } else {
            Some(format!("https://open.spotify.com/track/{id}"))
        }
    });

    let artwork_url = track
        .album
        .and_then(|a| a.images.into_iter().next().map(|i| i.url))
        .or(fallback_artwork);

    let isrc = track
        .external_ids
        .and_then(|e| e.isrc)
        .filter(|s| !s.is_empty());

    TrackInfo {
        identifier: id,
        is_seekable: true,
        author,
        length: track.duration_ms,
        is_stream: false,
        position: 0,
        title: track.name,
        uri,
        artwork_url,
        isrc,
        source_name: "spotify".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spotify_urls() {
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc"),
            Some(SpotifyResource::Track("4cOdK2wGLETKBW3PvgPWqT".into()))
        );
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/intl-en/playlist/37i9dQZF1DXcBWIGoYBM5M"),
            Some(SpotifyResource::Playlist("37i9dQZF1DXcBWIGoYBM5M".into()))
        );
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3"),
            Some(SpotifyResource::Album("1DFixLWuPkv3KT3TnV35m3".into()))
        );
        assert_eq!(
            parse_spotify_url("https://open.spotify.com/artist/0TnOYISbd1XYRBk9myaseg"),
            None
        );
    }

    #[test]
    fn maps_spotify_track_json() {
        let raw = r#"{
            "id": "4cOdK2wGLETKBW3PvgPWqT",
            "name": "Never Gonna Give You Up",
            "artists": [{"name": "Rick Astley"}],
            "duration_ms": 213573,
            "external_ids": {"isrc": "GBARL9300135"},
            "external_urls": {"spotify": "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"},
            "album": {"images": [{"url": "https://i.scdn.co/image/abc"}]}
        }"#;
        let track: SpotifyTrack = serde_json::from_str(raw).unwrap();
        let info = spotify_track_to_info(track, None);
        assert_eq!(info.source_name, "spotify");
        assert_eq!(info.title, "Never Gonna Give You Up");
        assert_eq!(info.author, "Rick Astley");
        assert_eq!(info.length, 213573);
        assert_eq!(info.isrc.as_deref(), Some("GBARL9300135"));
        assert_eq!(
            info.artwork_url.as_deref(),
            Some("https://i.scdn.co/image/abc")
        );
    }
}
