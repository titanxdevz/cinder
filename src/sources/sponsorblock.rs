use crate::sources::url_encode;
use serde::Deserialize;
use std::time::Duration;
use tracing::debug;

const SPONSORBLOCK_TIMEOUT: Duration = Duration::from_secs(4);
const SPONSORBLOCK_CATEGORIES: &str =
    r#"["sponsor","intro","outro","selfpromo","interaction"]"#;

/// A skippable segment returned by the SponsorBlock API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipSegment {
    pub category: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub uuid: String,
}

#[derive(Debug, Deserialize)]
struct RawSegment {
    #[serde(default)]
    category: String,
    #[serde(default)]
    segment: Vec<f64>,
    #[serde(rename = "UUID", default)]
    uuid: String,
}

/// Fetch skip segments for a YouTube video ID from the public SponsorBlock API.
///
/// Returns an empty `Vec` cleanly on 404, timeout, network error, or invalid JSON.
pub async fn fetch_skip_segments(client: &reqwest::Client, video_id: &str) -> Vec<SkipSegment> {
    let id = video_id.trim();
    if id.is_empty() {
        return Vec::new();
    }

    let url = format!(
        "https://sponsor.ajay.app/api/skipSegments?videoID={}&categories={}",
        url_encode(id),
        url_encode(SPONSORBLOCK_CATEGORIES),
    );

    let resp = match client
        .get(&url)
        .timeout(SPONSORBLOCK_TIMEOUT)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            debug!(video_id = %id, status = %r.status(), "SponsorBlock returned non-success");
            return Vec::new();
        }
        Err(err) => {
            debug!(video_id = %id, error = %err, "SponsorBlock request failed");
            return Vec::new();
        }
    };

    match resp.text().await {
        Ok(body) => parse_skip_segments(&body),
        Err(err) => {
            debug!(video_id = %id, error = %err, "SponsorBlock body read failed");
            Vec::new()
        }
    }
}

/// Parse a SponsorBlock `skipSegments` JSON array into sorted, validated segments.
pub fn parse_skip_segments(json: &str) -> Vec<SkipSegment> {
    let Ok(raw_list) = serde_json::from_str::<Vec<RawSegment>>(json) else {
        return Vec::new();
    };

    let mut segments: Vec<SkipSegment> = raw_list
        .into_iter()
        .filter_map(|raw| {
            if raw.segment.len() < 2 {
                return None;
            }
            let start = raw.segment[0];
            let end = raw.segment[1];
            if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
                return None;
            }
            Some(SkipSegment {
                category: raw.category,
                start_ms: (start * 1000.0).round() as u64,
                end_ms: (end * 1000.0).round() as u64,
                uuid: raw.uuid,
            })
        })
        .collect();

    segments.sort_by_key(|s| (s.start_ms, s.end_ms));
    segments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_sorts_valid_segments() {
        let json = r#"[
            {"category":"outro","segment":[180.5,200.0],"UUID":"u2"},
            {"category":"sponsor","segment":[10.25,25.75],"UUID":"u1"}
        ]"#;
        let segs = parse_skip_segments(json);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].category, "sponsor");
        assert_eq!(segs[0].start_ms, 10250);
        assert_eq!(segs[0].end_ms, 25750);
        assert_eq!(segs[0].uuid, "u1");
        assert_eq!(segs[1].category, "outro");
        assert_eq!(segs[1].start_ms, 180500);
        assert_eq!(segs[1].end_ms, 200000);
    }

    #[test]
    fn handles_empty_invalid_and_inverted_segments() {
        assert!(parse_skip_segments("").is_empty());
        assert!(parse_skip_segments("not json").is_empty());
        assert!(parse_skip_segments("[]").is_empty());

        let bad = r#"[
            {"category":"sponsor","segment":[50.0,10.0],"UUID":"inv"},
            {"category":"intro","segment":[5.0],"UUID":"short"},
            {"category":"selfpromo","segment":[-1.0,5.0],"UUID":"neg"}
        ]"#;
        assert!(parse_skip_segments(bad).is_empty());
    }
}
