use crate::config::Config;
use crate::protocol::{LoadResult, Severity, Track, TrackInfo};
use crate::sources::{load_error, playlist_result, try_build_track};
use serde::Deserialize;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::process::Command;
use tracing::{debug, warn};

const YTDLP_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_SEARCH_LIMIT: usize = 10;

#[derive(Debug, Deserialize)]
struct YtDlpEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    is_live: Option<bool>,
    #[serde(default)]
    live_status: Option<String>,
    #[serde(default)]
    webpage_url: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<YtDlpThumbnail>,
    #[serde(default)]
    entries: Option<Vec<YtDlpEntry>>,
    #[serde(default, rename = "_type")]
    entry_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct YtDlpThumbnail {
    url: String,
}

/// Search YouTube (or YouTube Music) using `yt-dlp`.
pub async fn search(
    _client: &reqwest::Client,
    cfg: &Config,
    query: &str,
    _music: bool,
) -> LoadResult {
    let target = format!("ytsearch{DEFAULT_SEARCH_LIMIT}:{query}");
    let stdout = match run_yt_dlp(&cfg.sources.yt_dlp_path, &target).await {
        Ok(out) => out,
        Err(err) => return err,
    };

    let tracks = match parse_ytdlp_tracks(&stdout) {
        Ok(t) => t,
        Err(err) => return err,
    };
    if tracks.is_empty() {
        LoadResult::empty()
    } else {
        LoadResult::Search(tracks)
    }
}

/// Resolve a YouTube video or playlist URL using `yt-dlp`.
pub async fn load_url(_client: &reqwest::Client, cfg: &Config, url: &str) -> LoadResult {
    let stdout = match run_yt_dlp(&cfg.sources.yt_dlp_path, url).await {
        Ok(out) => out,
        Err(err) => return err,
    };

    parse_ytdlp_url_result(&stdout, url)
}

async fn run_yt_dlp(yt_dlp_path: &str, target: &str) -> Result<String, LoadResult> {
    let mut cmd = Command::new(yt_dlp_path);
    cmd.args(["--dump-json", "--flat-playlist", "--no-warnings", target])
        .kill_on_drop(true);

    debug!(yt_dlp = %yt_dlp_path, target = %target, "invoking yt-dlp");

    let output = match tokio::time::timeout(YTDLP_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(err)) if err.kind() == ErrorKind::NotFound => {
            return Err(load_error(
                format!(
                    "yt-dlp executable not found at '{yt_dlp_path}'. Install yt-dlp or configure sources.yt_dlp_path in cinder.toml."
                ),
                Severity::Common,
                "YtDlpNotFound",
            ));
        }
        Ok(Err(err)) => {
            warn!(error = %err, yt_dlp = %yt_dlp_path, "failed to spawn yt-dlp");
            return Err(load_error(
                format!("Failed to execute yt-dlp: {err}"),
                Severity::Fault,
                "YtDlpSpawnError",
            ));
        }
        Err(_) => {
            warn!(target = %target, "yt-dlp timed out");
            return Err(load_error(
                "yt-dlp timed out while resolving YouTube media",
                Severity::Common,
                "YtDlpTimeout",
            ));
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.lines().last().unwrap_or("yt-dlp exited with an error").trim();
        debug!(status = %output.status, stderr = %msg, "yt-dlp returned error");
        return Err(load_error(
            format!("YouTube resolution failed: {msg}"),
            Severity::Common,
            "YtDlpError",
        ));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Parse newline-delimited or single JSON output from `yt-dlp` into tracks.
pub(crate) fn parse_ytdlp_tracks(stdout: &str) -> Result<Vec<Track>, LoadResult> {
    let mut tracks = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<YtDlpEntry>(trimmed) else {
            continue;
        };
        if let Some(entries) = entry.entries {
            for child in entries {
                if let Some(info) = entry_to_track_info(&child) {
                    tracks.push(try_build_track(info)?);
                }
            }
        } else if let Some(info) = entry_to_track_info(&entry) {
            tracks.push(try_build_track(info)?);
        }
    }
    Ok(tracks)
}

/// Parse `yt-dlp` output for a URL, distinguishing single video vs playlist.
pub(crate) fn parse_ytdlp_url_result(stdout: &str, original_url: &str) -> LoadResult {
    let non_empty: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    if non_empty.is_empty() {
        return LoadResult::empty();
    }

    if non_empty.len() == 1 {
        let Ok(entry) = serde_json::from_str::<YtDlpEntry>(non_empty[0]) else {
            return load_error(
                "Failed to parse yt-dlp JSON output",
                Severity::Fault,
                "YtDlpParseError",
            );
        };

        if entry.entry_type.as_deref() == Some("playlist") || entry.entries.is_some() {
            let name = entry
                .title
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| "YouTube Playlist".to_string());
            let mut tracks = Vec::new();
            for child in entry.entries.unwrap_or_default().iter() {
                if let Some(info) = entry_to_track_info(child) {
                    match try_build_track(info) {
                        Ok(t) => tracks.push(t),
                        Err(err) => return err,
                    }
                }
            }
            return if tracks.is_empty() {
                LoadResult::empty()
            } else {
                playlist_result(name, 0, tracks)
            };
        }

        return match entry_to_track_info(&entry) {
            Some(info) => match try_build_track(info) {
                Ok(t) => LoadResult::Track(t),
                Err(err) => err,
            },
            None => LoadResult::empty(),
        };
    }

    // Multiple lines = flat playlist output from yt-dlp
    let tracks = match parse_ytdlp_tracks(stdout) {
        Ok(t) => t,
        Err(err) => return err,
    };
    if tracks.is_empty() {
        return LoadResult::empty();
    }

    if original_url.contains("list=") {
        playlist_result("YouTube Playlist", 0, tracks)
    } else {
        LoadResult::Search(tracks)
    }
}

fn entry_to_track_info(entry: &YtDlpEntry) -> Option<TrackInfo> {
    let title = entry.title.as_deref()?.trim();
    if title.is_empty() {
        return None;
    }

    let id = entry
        .id
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| entry.webpage_url.as_deref())
        .or_else(|| entry.url.as_deref())?;

    let is_stream = entry.is_live.unwrap_or(false)
        || entry.live_status.as_deref() == Some("is_live");

    let length = if is_stream {
        0
    } else {
        entry
            .duration
            .filter(|d| d.is_finite() && *d >= 0.0)
            .map(|d| (d * 1000.0).round() as u64)
            .unwrap_or(0)
    };

    let author = entry
        .uploader
        .as_deref()
        .or(entry.channel.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown Artist")
        .to_string();

    let uri = entry
        .webpage_url
        .clone()
        .filter(|u| u.starts_with("http"))
        .or_else(|| entry.url.clone().filter(|u| u.starts_with("http")))
        .or_else(|| {
            entry
                .id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|vid| format!("https://www.youtube.com/watch?v={vid}"))
        });

    let artwork_url = entry
        .thumbnail
        .clone()
        .filter(|u| !u.is_empty())
        .or_else(|| entry.thumbnails.last().map(|t| t.url.clone()))
        .or_else(|| {
            entry
                .id
                .as_deref()
                .filter(|s| s.len() == 11)
                .map(|vid| format!("https://i.ytimg.com/vi/{vid}/hqdefault.jpg"))
        });

    Some(TrackInfo {
        identifier: id.to_string(),
        is_seekable: !is_stream,
        author,
        length,
        is_stream,
        position: 0,
        title: title.to_string(),
        uri,
        artwork_url,
        isrc: None,
        source_name: "youtube".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_video_json() {
        let json = r#"{"id":"dQw4w9WgXcQ","title":"Never Gonna Give You Up","uploader":"Rick Astley","duration":213,"webpage_url":"https://www.youtube.com/watch?v=dQw4w9WgXcQ"}"#;
        let result = parse_ytdlp_url_result(json, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        let serialized = serde_json::to_value(&result).unwrap();
        assert_eq!(serialized["loadType"], "track");
        assert_eq!(serialized["data"]["info"]["title"], "Never Gonna Give You Up");
        assert_eq!(serialized["data"]["info"]["author"], "Rick Astley");
        assert_eq!(serialized["data"]["info"]["length"], 213000);
        assert_eq!(serialized["data"]["info"]["sourceName"], "youtube");
    }

    #[test]
    fn parses_ndjson_playlist() {
        let ndjson = concat!(
            r#"{"id":"aaaaaaaaaaa","title":"First","channel":"Chan A","duration":100}"#,
            "\n",
            r#"{"id":"bbbbbbbbbbb","title":"Second","uploader":"Chan B","duration":200}"#,
        );
        let result =
            parse_ytdlp_url_result(ndjson, "https://www.youtube.com/playlist?list=PL123");
        let serialized = serde_json::to_value(&result).unwrap();
        assert_eq!(serialized["loadType"], "playlist");
        assert_eq!(serialized["data"]["tracks"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn parses_embedded_playlist_object() {
        let json = r#"{"_type":"playlist","title":"Chill Mix","entries":[{"id":"ccccccccccc","title":"Song 1","duration":60}]}"#;
        let result = parse_ytdlp_url_result(json, "https://www.youtube.com/playlist?list=PL999");
        let serialized = serde_json::to_value(&result).unwrap();
        assert_eq!(serialized["loadType"], "playlist");
        assert_eq!(serialized["data"]["info"]["name"], "Chill Mix");
        assert_eq!(serialized["data"]["tracks"].as_array().unwrap().len(), 1);
    }
}
