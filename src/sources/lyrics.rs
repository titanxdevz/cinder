use crate::sources::url_encode as encode_query_component;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

const LRCLIB_API: &str = "https://lrclib.net/api";

/// LavaLyrics-compatible lyrics payload returned from built-in LRCLIB lookup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LyricsResult {
    pub source_name: String,
    pub provider: String,
    pub text: Option<String>,
    pub lines: Vec<LyricLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub timestamp: u64,
    pub duration: Option<u64>,
    pub line: String,
}

/// Fetch synced or plain lyrics from LRCLIB (no API key required).
pub async fn fetch_lyrics(
    client: &reqwest::Client,
    track_name: &str,
    artist_name: &str,
) -> Option<LyricsResult> {
    let url = format!(
        "{LRCLIB_API}/get?track_name={}&artist_name={}",
        encode_query_component(track_name),
        encode_query_component(artist_name),
    );
    let resp = client
        .get(&url)
        .header(
            "User-Agent",
            "cinder/0.2 (https://github.com/titanxdevz/cinder)",
        )
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: Value = resp.json().await.ok()?;
    parse_lrclib_response(&json)
}

pub fn parse_lrclib_response(json: &Value) -> Option<LyricsResult> {
    let plain = json
        .get("plainLyrics")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let synced = json
        .get("syncedLyrics")
        .and_then(Value::as_str)
        .unwrap_or("");
    let lines = parse_lrc(synced);

    if plain.is_none() && lines.is_empty() {
        return None;
    }
    Some(LyricsResult {
        source_name: "lrclib".to_string(),
        provider: "lrclib.net".to_string(),
        text: plain,
        lines,
    })
}

/// Parse `[mm:ss.xx] line` LRC format into timestamped `LyricLine`s.
pub fn parse_lrc(lrc: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for raw in lrc.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix('[') else {
            continue;
        };
        let Some((ts, text)) = rest.split_once(']') else {
            continue;
        };
        let Some(ms) = parse_lrc_timestamp(ts) else {
            continue;
        };
        out.push(LyricLine {
            timestamp: ms,
            duration: None,
            line: text.trim().to_string(),
        });
    }
    out.sort_by_key(|l| l.timestamp);
    out
}

fn parse_lrc_timestamp(ts: &str) -> Option<u64> {
    let (min_s, sec_s) = ts.split_once(':')?;
    let mins: u64 = min_s.trim().parse().ok()?;
    let secs: f64 = sec_s.trim().parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some(
        mins.saturating_mul(60_000)
            .saturating_add((secs * 1000.0).round() as u64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_lrc_lines_and_sorts() {
        let lrc = "[01:02.50] Second line\n[00:10.00] First line\nnot a timestamp\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].timestamp, 10_000);
        assert_eq!(lines[0].line, "First line");
        assert_eq!(lines[1].timestamp, 62_500);
        assert_eq!(lines[1].line, "Second line");
    }

    #[test]
    fn parses_lrclib_payload() {
        let payload = json!({
            "plainLyrics": "Hello world",
            "syncedLyrics": "[00:05.20] Hello world"
        });
        let res = parse_lrclib_response(&payload).unwrap();
        assert_eq!(res.source_name, "lrclib");
        assert_eq!(res.text.as_deref(), Some("Hello world"));
        assert_eq!(res.lines.len(), 1);
    }

    #[test]
    fn empty_lrclib_returns_none() {
        assert!(parse_lrclib_response(&json!({})).is_none());
    }
}
