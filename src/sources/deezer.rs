use crate::protocol::{LoadResult, PlaylistData, PlaylistInfo, Severity, TrackInfo};
use crate::sources::{try_build_track, url_encode as encode_query_component};
use serde_json::Value;
use std::time::Duration;

const DEEZER_API: &str = "https://api.deezer.com";

/// Resolve `dzsearch:<query>` or `deezer.com/(track|album|playlist)/<id>` via the public Deezer API (no key required).
pub async fn load_deezer(client: &reqwest::Client, identifier: &str) -> LoadResult {
    let trimmed = identifier.trim();
    if let Some(query) = trimmed
        .strip_prefix("dzsearch:")
        .or_else(|| trimmed.strip_prefix("DZSEARCH:"))
        .map(str::trim)
    {
        if query.is_empty() {
            return LoadResult::empty();
        }
        let url = format!(
            "{DEEZER_API}/search?q={}&limit=10",
            encode_query_component(query)
        );
        return fetch_search(client, &url).await;
    }

    let Some((kind, id)) = parse_deezer_url(trimmed) else {
        return LoadResult::empty();
    };
    let url = format!("{DEEZER_API}/{kind}/{id}");
    fetch_entity(client, &url, kind).await
}

pub fn parse_deezer_url(raw: &str) -> Option<(&'static str, String)> {
    let stripped = raw.split('?').next().unwrap_or(raw).trim_end_matches('/');
    let parts: Vec<&str> = stripped.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        let kind = match *part {
            "track" => "track",
            "album" => "album",
            "playlist" => "playlist",
            _ => continue,
        };
        if let Some(id) = parts.get(i + 1) {
            if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                return Some((kind, (*id).to_string()));
            }
        }
    }
    None
}

async fn fetch_search(client: &reqwest::Client, url: &str) -> LoadResult {
    let json = match get_json(client, url).await {
        Ok(v) => v,
        Err(err) => return err,
    };
    parse_search_json(&json)
}

async fn fetch_entity(client: &reqwest::Client, url: &str, kind: &str) -> LoadResult {
    let json = match get_json(client, url).await {
        Ok(v) => v,
        Err(err) => return err,
    };
    if json.get("error").is_some() {
        return LoadResult::empty();
    }
    if kind == "track" {
        return match map_track(&json) {
            Some(info) => match try_build_track(info) {
                Ok(t) => LoadResult::Track(t),
                Err(err) => err,
            },
            None => LoadResult::empty(),
        };
    }
    parse_collection_json(&json, kind)
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, LoadResult> {
    let resp = client
        .get(url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| {
            LoadResult::error(
                format!("Deezer request failed: {e}"),
                Severity::Common,
                "DeezerRequestError",
            )
        })?;
    if !resp.status().is_success() {
        return Err(LoadResult::error(
            format!("Deezer returned HTTP {}", resp.status()),
            Severity::Common,
            "DeezerHttpError",
        ));
    }
    resp.json::<Value>().await.map_err(|e| {
        LoadResult::error(
            format!("Deezer JSON parse failed: {e}"),
            Severity::Common,
            "DeezerParseError",
        )
    })
}

pub fn parse_search_json(json: &Value) -> LoadResult {
    let Some(items) = json.get("data").and_then(Value::as_array) else {
        return LoadResult::empty();
    };
    let mut tracks = Vec::new();
    for item in items {
        if let Some(info) = map_track(item) {
            match try_build_track(info) {
                Ok(t) => tracks.push(t),
                Err(err) => return err,
            }
        }
    }
    if tracks.is_empty() {
        LoadResult::empty()
    } else {
        LoadResult::Search(tracks)
    }
}

pub fn parse_collection_json(json: &Value, kind: &str) -> LoadResult {
    let Some(items) = json
        .get("tracks")
        .and_then(|t| t.get("data"))
        .and_then(Value::as_array)
    else {
        return LoadResult::empty();
    };
    let mut tracks = Vec::new();
    for item in items {
        if let Some(info) = map_track(item) {
            match try_build_track(info) {
                Ok(t) => tracks.push(t),
                Err(err) => return err,
            }
        }
    }
    if tracks.is_empty() {
        return LoadResult::empty();
    }
    let name = json
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(if kind == "album" {
            "Deezer Album"
        } else {
            "Deezer Playlist"
        })
        .to_string();
    LoadResult::Playlist(PlaylistData {
        info: PlaylistInfo {
            name,
            selected_track: 0,
        },
        plugin_info: serde_json::Map::new(),
        tracks,
    })
}

pub fn map_track(item: &Value) -> Option<TrackInfo> {
    let id = item.get("id")?.as_u64()?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Unknown Title")
        .to_string();
    let author = item
        .get("artist")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("Unknown Artist")
        .to_string();
    let duration_secs = item.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let uri = item
        .get("link")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let artwork_url = item
        .get("album")
        .and_then(|a| a.get("cover_xl").or_else(|| a.get("cover_big")))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let isrc = item
        .get("isrc")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Some(TrackInfo {
        identifier: id.to_string(),
        is_seekable: true,
        author,
        length: duration_secs.saturating_mul(1000),
        is_stream: false,
        position: 0,
        title,
        uri,
        artwork_url,
        isrc,
        source_name: "deezer".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_deezer_urls() {
        assert_eq!(
            parse_deezer_url("https://www.deezer.com/en/track/3135556?utm=1"),
            Some(("track", "3135556".into()))
        );
        assert_eq!(
            parse_deezer_url("https://www.deezer.com/playlist/908622995"),
            Some(("playlist", "908622995".into()))
        );
        assert_eq!(parse_deezer_url("https://example.com/track/abc"), None);
    }

    #[test]
    fn maps_deezer_search_payload() {
        let payload = json!({
            "data": [{
                "id": 3135556,
                "title": "Harder, Better, Faster, Stronger",
                "duration": 224,
                "link": "https://www.deezer.com/track/3135556",
                "isrc": "GBDUW0000059",
                "artist": { "name": "Daft Punk" },
                "album": { "cover_xl": "https://e-cdns-images.dzcdn.net/cover.jpg" }
            }]
        });
        match parse_search_json(&payload) {
            LoadResult::Search(tracks) => {
                assert_eq!(tracks.len(), 1);
                let t = &tracks[0].info;
                assert_eq!(t.identifier, "3135556");
                assert_eq!(t.author, "Daft Punk");
                assert_eq!(t.length, 224_000);
                assert_eq!(t.isrc.as_deref(), Some("GBDUW0000059"));
                assert_eq!(t.source_name, "deezer");
            }
            other => panic!("expected Search, got {other:?}"),
        }
    }
}
