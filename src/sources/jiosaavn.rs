use crate::protocol::{LoadResult, PlaylistData, PlaylistInfo, Severity, TrackInfo};
use crate::sources::{try_build_track, url_encode as encode_query_component};
use serde_json::Value;
use std::time::Duration;

const JIOSAAVN_API: &str = "https://www.jiosaavn.com/api.php";

/// Resolve `jssearch:<query>` or JioSaavn URLs using the public web JSON API.
pub async fn load_jiosaavn(client: &reqwest::Client, identifier: &str) -> LoadResult {
    let trimmed = identifier.trim();
    if let Some(query) = trimmed
        .strip_prefix("jssearch:")
        .or_else(|| trimmed.strip_prefix("JSSEARCH:"))
        .map(str::trim)
    {
        if query.is_empty() {
            return LoadResult::empty();
        }
        let url = format!(
            "{JIOSAAVN_API}?__call=search.getResults&_format=json&_marker=0&api_version=4&ctx=web6dot0&q={}&p=1&n=10",
            encode_query_component(query)
        );
        return fetch_search(client, &url).await;
    }

    // Fallback: search by URL token / slug
    let slug = trimmed
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(trimmed);
    if slug.is_empty() {
        return LoadResult::empty();
    }
    let url = format!(
        "{JIOSAAVN_API}?__call=webapi.get&token={}&type=song&_format=json&_marker=0&api_version=4&ctx=web6dot0",
        encode_query_component(slug)
    );
    fetch_single_or_playlist(client, &url).await
}

async fn fetch_search(client: &reqwest::Client, url: &str) -> LoadResult {
    let resp = match client
        .get(url)
        .header("User-Agent", "Mozilla/5.0")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return LoadResult::error(
                format!("JioSaavn request failed: {err}"),
                Severity::Common,
                "JioSaavnRequestError",
            );
        }
    };
    if !resp.status().is_success() {
        return LoadResult::error(
            format!("JioSaavn returned HTTP {}", resp.status()),
            Severity::Common,
            "JioSaavnHttpError",
        );
    }
    let json: Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            return LoadResult::error(
                format!("JioSaavn JSON parse failed: {err}"),
                Severity::Common,
                "JioSaavnParseError",
            );
        }
    };
    parse_search_json(&json)
}

async fn fetch_single_or_playlist(client: &reqwest::Client, url: &str) -> LoadResult {
    let resp = match client
        .get(url)
        .header("User-Agent", "Mozilla/5.0")
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return LoadResult::error(
                format!("JioSaavn request failed: {err}"),
                Severity::Common,
                "JioSaavnRequestError",
            );
        }
    };
    if !resp.status().is_success() {
        return LoadResult::empty();
    }
    let json: Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return LoadResult::empty(),
    };
    parse_songs_payload(&json)
}

pub fn parse_search_json(json: &Value) -> LoadResult {
    let Some(items) = json.get("results").and_then(Value::as_array) else {
        return LoadResult::empty();
    };
    let mut tracks = Vec::new();
    for item in items {
        if let Some(info) = map_song(item) {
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

pub fn parse_songs_payload(json: &Value) -> LoadResult {
    let list = json
        .get("songs")
        .or_else(|| json.get("list"))
        .and_then(Value::as_array);
    let Some(items) = list else {
        return LoadResult::empty();
    };
    let mut tracks = Vec::new();
    for item in items {
        if let Some(info) = map_song(item) {
            match try_build_track(info) {
                Ok(t) => tracks.push(t),
                Err(err) => return err,
            }
        }
    }
    if tracks.is_empty() {
        LoadResult::empty()
    } else if tracks.len() == 1 {
        LoadResult::Track(tracks.remove(0))
    } else {
        let name = json
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("JioSaavn Playlist")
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
}

pub fn map_song(item: &Value) -> Option<TrackInfo> {
    let id = item.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let title = item
        .get("title")
        .or_else(|| item.get("song"))
        .and_then(Value::as_str)
        .unwrap_or("Unknown Title")
        .replace("&quot;", "\"")
        .replace("&amp;", "&");
    let author = item
        .get("more_info")
        .and_then(|m| m.get("artistMap"))
        .and_then(|a| a.get("primary_artists"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .or_else(|| {
            item.get("subtitle")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "Unknown Artist".to_string());
    let duration_secs: u64 = item
        .get("more_info")
        .and_then(|m| m.get("duration"))
        .and_then(|d| {
            d.as_u64()
                .or_else(|| d.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0);
    let uri = item
        .get("perma_url")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let artwork_url = item
        .get("image")
        .and_then(Value::as_str)
        .map(|s| s.replace("150x150", "500x500").replace("50x50", "500x500"));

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
        isrc: None,
        source_name: "jiosaavn".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_jiosaavn_search_payload() {
        let payload = json!({
            "results": [{
                "id": "abc123",
                "title": "Kesariya &amp; More",
                "perma_url": "https://www.jiosaavn.com/song/kesariya/abc123",
                "image": "https://c.saavncdn.com/191/test-150x150.jpg",
                "more_info": {
                    "duration": "268",
                    "artistMap": {
                        "primary_artists": [{"name": "Arijit Singh"}, {"name": "Pritam"}]
                    }
                }
            }]
        });
        match parse_search_json(&payload) {
            LoadResult::Search(tracks) => {
                assert_eq!(tracks.len(), 1);
                let t = &tracks[0].info;
                assert_eq!(t.identifier, "abc123");
                assert_eq!(t.title, "Kesariya & More");
                assert_eq!(t.author, "Arijit Singh, Pritam");
                assert_eq!(t.length, 268_000);
                assert_eq!(t.source_name, "jiosaavn");
                assert!(t.artwork_url.as_deref().unwrap().contains("500x500"));
            }
            other => panic!("expected Search, got {other:?}"),
        }
    }

    #[test]
    fn empty_results_return_empty() {
        assert!(matches!(parse_search_json(&json!({})), LoadResult::Empty));
    }
}
