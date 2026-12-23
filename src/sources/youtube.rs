use super::{is_youtube_host, load_error, playlist_result, try_build_track};
use crate::config::Config;
use crate::protocol::{LoadResult, Severity, Track, TrackInfo};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
enum Profile {
    Producer,
    AndroidVr,
    Ios,
    Web,
    Music,
}

fn client_info(profile: Profile) -> (&'static str, &'static str, Value) {
    let browser =
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/133.0.0.0 Safari/537.36";
    match profile {
        Profile::Producer => (
            "92",
            "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
            json!({"clientName":"IOS_PRODUCER","clientVersion":"0.147.945","deviceMake":"Apple","deviceModel":"iPhone16,2","osName":"iPhone","osVersion":"18.3.2.22D82"})),
        Profile::Music => ("67", browser, json!({"clientName":"WEB_REMIX","clientVersion":"1.20250312.01.00"})),
        Profile::AndroidVr => (
            "28",
            "com.google.android.apps.youtube.vr.oculus/1.60.19 (Linux; U; Android 12; en_US; Quest 3 Build/SQ3A.220605.009.A1)",
            json!({"clientName":"ANDROID_VR","clientVersion":"1.60.19","androidSdkVersion":32,"osName":"Android","osVersion":"12","deviceModel":"Quest 3"})),
        Profile::Ios => (
            "5",
            "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X; en_US)",
            json!({"clientName":"IOS","clientVersion":"20.10.4","deviceModel":"iPhone16,2","osName":"iPhone","osVersion":"18.3.2.22D82"})),
        Profile::Web => ("1", browser,
            json!({"clientName":"WEB","clientVersion":"2.20250312.04.00"})),
    }
}

async fn request(
    client: &Client,
    endpoint: &str,
    profile: Profile,
    mut body: Value,
) -> Result<Value, String> {
    let (number, agent, mut context) = client_info(profile);
    if matches!(profile, Profile::Producer) {
        context["userAgent"] = json!(agent);
    }
    body["context"] = json!({"client":context});
    body["context"]["client"]["hl"] = json!("en");
    client
        .post(format!("https://www.youtube.com/youtubei/v1/{endpoint}"))
        .timeout(Duration::from_secs(20))
        .header("User-Agent", agent)
        .header("X-YouTube-Client-Name", number)
        .header(
            "X-YouTube-Client-Version",
            context["clientVersion"].as_str().unwrap(),
        )
        .json(&body)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())
}

fn failure(message: String) -> LoadResult {
    load_error(message, Severity::Common, "InnerTubeError")
}

pub async fn search(client: &Client, _cfg: &Config, query: &str, music: bool) -> LoadResult {
    let body = json!({"query":query});
    if music {
        // Prefer the Music songs shelf. Fall back to WEB if unavailable.
        let songs = json!({"query":query,"params":"EgWKAQIIAWoKEAkQBRAKEAMQBA%3D%3D"});
        if let Ok(data) = request(client, "search", Profile::Music, songs).await {
            match parse_collection(&data, false) {
                Ok(result @ LoadResult::Search(_)) => return result,
                Err(e) => return e,
                _ => {}
            }
        }
    }
    match request(client, "search", Profile::Web, body).await {
        Ok(data) => parse_collection(&data, false).unwrap_or_else(|e| e),
        Err(e) => failure(e),
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
pub(super) fn is_video_id(id: &str) -> bool {
    id.len() == 11 && valid_id(id)
}

#[derive(Debug, PartialEq)]
enum Target {
    Video(String),
    Playlist(String),
}
fn target(input: &str) -> Option<Target> {
    if is_video_id(input) {
        return Some(Target::Video(input.into()));
    }
    let url = Url::parse(input).ok()?;
    let host = url.host_str()?;
    if !is_youtube_host(host) || !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let param = |key: &str| {
        url.query_pairs()
            .find(|(k, v)| k == key && valid_id(v))
            .map(|(_, v)| v.into_owned())
    };
    if let Some(list) = param("list") {
        return Some(Target::Playlist(list));
    }
    let mut path = url.path_segments()?;
    let first = path.next()?;
    let id = if host == "youtu.be" || host.ends_with(".youtu.be") {
        first.into()
    } else if matches!(first, "shorts" | "embed" | "live" | "v") {
        path.next()?.to_owned()
    } else {
        param("v")?
    };
    is_video_id(&id).then_some(Target::Video(id))
}

pub async fn load_url(client: &Client, _cfg: &Config, url: &str) -> LoadResult {
    load_window(client, url, 0, usize::MAX).await
}
pub(crate) async fn load_window(
    client: &Client,
    url: &str,
    offset: usize,
    count: usize,
) -> LoadResult {
    match target(url) {
        Some(Target::Playlist(id)) if id.strip_prefix("RD").is_some_and(is_video_id) => {
            let video = &id[2..];
            match request(
                client,
                "next",
                Profile::Web,
                json!({"videoId":video,"playlistId":id}),
            )
            .await
            {
                Ok(data) => parse_radio(&data, video).unwrap_or_else(|e| e),
                Err(e) => failure(e),
            }
        }
        Some(Target::Playlist(id)) => match request(
            client,
            "browse",
            Profile::Web,
            json!({"browseId":format!("VL{id}")}),
        )
        .await
        {
            Ok(data) => parse_window(&data, true, offset, count).unwrap_or_else(|e| e),
            Err(e) => failure(e),
        },
        Some(Target::Video(id)) => {
            match player(client, &id, |data| track_info(&data["videoDetails"])).await {
                Ok(info) => try_build_track(info)
                    .map(LoadResult::Track)
                    .unwrap_or_else(|e| e),
                Err(e) => failure(e),
            }
        }
        None => LoadResult::empty(),
    }
}

async fn player<T>(
    client: &Client,
    id: &str,
    extract: impl Fn(&Value) -> Option<T>,
) -> Result<T, String> {
    if !is_video_id(id) {
        return Err("Invalid YouTube video ID".into());
    }
    let mut errors = Vec::new();
    for profile in [Profile::AndroidVr, Profile::Ios, Profile::Web] {
        match request(
            client,
            "player",
            profile,
            json!({"videoId":id,"contentCheckOk":true,"racyCheckOk":true}),
        )
        .await
        {
            Err(e) => errors.push(e),
            Ok(data) => {
                let status = &data["playabilityStatus"];
                if status["status"].as_str().is_none_or(|s| s == "OK") {
                    if let Some(result) = extract(&data) {
                        return Ok(result);
                    }
                }
                errors.push(
                    status["reason"]
                        .as_str()
                        .unwrap_or("No usable player data")
                        .into(),
                );
            }
        }
    }
    Err(format!("YouTube player failed: {}", errors.join(", ")))
}

/// Metadata success does not imply that the CDN will serve audio.
/// Keep the client identity on range reads and commit only after decoded PCM.
pub async fn open_audio(
    client: &Client,
    id: &str,
    start_ms: u64,
) -> anyhow::Result<crate::audio::AudioPipeline> {
    open_with(client, id, start_ms, &Default::default(), true).await
}

pub async fn open_with(
    client: &Client,
    id: &str,
    start_ms: u64,
    settings: &crate::config::LavalinkConfig,
    passthrough: bool,
) -> anyhow::Result<crate::audio::AudioPipeline> {
    use crate::audio::{AudioPipeline, PipelineConfig};
    anyhow::ensure!(is_video_id(id), "invalid video ID");
    use futures_util::{stream, StreamExt};
    let attempts = stream::iter([
        Profile::Producer,
        Profile::AndroidVr,
        Profile::Ios,
        Profile::Web,
    ])
    .enumerate()
    .map(|(index, profile)| async move {
        if index != 0 {
            tokio::time::sleep(Duration::from_millis(450)).await;
        }
        let attempt = async {
            let mut tried = std::collections::HashSet::new();
            for refresh in 0..2 {
                let data = request(
                    client,
                    "player",
                    profile,
                    json!({"videoId":id,"contentCheckOk":true,"racyCheckOk":true}),
                )
                .await
                .map_err(|_| "player request failed")?;
                let urls = ranked_urls(&data, passthrough);
                if urls.is_empty() {
                    return Err("no direct audio format");
                }
                let mut expired = false;
                for url in urls
                    .into_iter()
                    .filter(|u| !tried.contains(*u))
                    .take(3)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
                {
                    tried.insert(url.clone());
                    let mut config = PipelineConfig::new(url).with_start_position_ms(start_ms);
                    config.settings = settings.clone();
                    config.user_agent = Some(client_info(profile).1.into());
                    match AudioPipeline::open(config).await {
                        Ok(p) => return Ok(p),
                        Err(e) => {
                            expired |= e.to_string().contains("HTTP 403");
                        }
                    }
                }
                if !expired || refresh == 1 {
                    break;
                }
                REFRESHES.fetch_add(1, Ordering::Relaxed);
            }
            Err("media formats unavailable")
        };
        let result = tokio::time::timeout(Duration::from_secs(5), attempt)
            .await
            .unwrap_or(Err("profile timeout"));
        (profile, result)
    })
    .buffer_unordered(2);
    futures_util::pin_mut!(attempts);
    while let Some((profile, result)) = attempts.next().await {
        match result {
            Ok(p) => {
                OPENS.fetch_add(1, Ordering::Relaxed);
                tracing::info!(?profile, "YouTube audio decoded");
                return Ok(p);
            }
            Err(reason) => {
                FAILURES.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(?profile, reason, "YouTube audio candidate failed");
            }
        }
    }
    anyhow::bail!("no YouTube client produced audio")
}
use std::sync::atomic::{AtomicU64, Ordering};
static OPENS: AtomicU64 = AtomicU64::new(0);
static FAILURES: AtomicU64 = AtomicU64::new(0);
static REFRESHES: AtomicU64 = AtomicU64::new(0);
pub(crate) fn counters() -> [u64; 3] {
    [&OPENS, &FAILURES, &REFRESHES].map(|v| v.load(Ordering::Relaxed))
}

#[cfg(test)]
fn best_audio(data: &Value) -> Option<String> {
    ranked_urls(data, true).first().map(|s| s.to_string())
}
fn ranked_urls(data: &Value, passthrough: bool) -> Vec<&str> {
    let mut candidates: Vec<_> = data["streamingData"]["adaptiveFormats"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|f| {
            let url = f["url"].as_str()?;
            if !matches!(Url::parse(url).ok()?.scheme(), "http" | "https") {
                return None;
            }
            let mime = f["mimeType"].as_str()?;
            let rank = match mime.split(';').next()? {
                "audio/webm" if mime.contains("opus") => 2,
                "audio/mp4" => 1,
                other if other.starts_with("audio/") => 0,
                _ => return None,
            };
            let rate = f["bitrate"].as_u64().unwrap_or(0);
            Some((((passthrough && rank == 2) as u8, rate, rank), url))
        })
        .collect();
    candidates.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    let mut seen = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter_map(|(_, u)| seen.insert(u).then_some(u))
        .collect()
}

#[test]
fn fallback_order() {
    let a = json!({"url":"https://a.test","mimeType":"audio/mp4","bitrate":200});
    let b = json!({"url":"https://b.test","mimeType":"audio/webm; codecs=opus","bitrate":100});
    let data = json!({"streamingData":{"adaptiveFormats":[a,b,a]}});
    assert_eq!(
        ranked_urls(&data, true),
        ["https://b.test", "https://a.test"]
    );
    assert_eq!(
        ranked_urls(&data, false),
        ["https://a.test", "https://b.test"]
    );
}

fn label(v: &Value) -> Option<String> {
    let s = match v.as_str().or_else(|| v["simpleText"].as_str()) {
        Some(s) => s.to_owned(),
        None => v["runs"]
            .as_array()?
            .iter()
            .filter_map(|r| r["text"].as_str())
            .collect(),
    };
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}
fn duration(v: &Value) -> Option<u64> {
    let seconds = v["lengthSeconds"]
        .as_u64()
        .or_else(|| v["lengthSeconds"].as_str()?.parse().ok())
        .or_else(|| {
            label(&v["lengthText"])?
                .split(':')
                .try_fold(0u64, |n, p| n.checked_mul(60)?.checked_add(p.parse().ok()?))
        })?;
    seconds.checked_mul(1000)
}
fn track_info(v: &Value) -> Option<TrackInfo> {
    let id = v["videoId"].as_str().filter(|s| valid_id(s))?;
    let title = label(&v["title"])?;
    let author = [
        "author",
        "ownerText",
        "shortBylineText",
        "longBylineText",
        "channelTitle",
    ]
    .iter()
    .find_map(|key| label(&v[*key]))
    .unwrap_or_else(|| "Unknown Artist".into());
    let is_stream = v["isLive"] == true
        || v["badges"].as_array().is_some_and(|badges| {
            badges.iter().any(|b| {
                let badge = &b["metadataBadgeRenderer"];
                badge["style"] == "BADGE_STYLE_TYPE_LIVE_NOW" || badge["label"] == "LIVE"
            })
        })
        || v["thumbnailOverlays"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|i| i["thumbnailOverlayTimeStatusRenderer"]["style"] == "LIVE")
        });
    let artwork_url = v["thumbnail"]["thumbnails"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .rev()
                .find_map(|t| t["url"].as_str().filter(|s| !s.is_empty()))
        })
        .map(str::to_owned)
        .or_else(|| Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")));
    Some(TrackInfo {
        identifier: id.into(),
        title,
        author,
        is_stream,
        is_seekable: !is_stream,
        length: if is_stream {
            0
        } else {
            duration(v).unwrap_or_default()
        },
        position: 0,
        uri: Some(format!("https://www.youtube.com/watch?v={id}")),
        artwork_url,
        isrc: None,
        source_name: "youtube".into(),
    })
}

fn music_info(item: &Value) -> Option<TrackInfo> {
    let column =
        |i: usize| &item["flexColumns"][i]["musicResponsiveListItemFlexColumnRenderer"]["text"];
    let details = column(1)["runs"].as_array()?;
    let id = item["playlistItemData"]["videoId"].as_str().or_else(|| {
        column(0)["runs"][0]["navigationEndpoint"]["watchEndpoint"]["videoId"].as_str()
    })?;
    track_info(&json!({
        "videoId": id, "title": column(0), "author": details.first()?["text"],
        "lengthText": details.last()?["text"],
        "thumbnail": item["thumbnail"]["musicThumbnailRenderer"]["thumbnail"]
    }))
}

fn collect(v: &Value, key: &str, limit: usize, tracks: &mut Vec<Track>) -> Result<(), LoadResult> {
    collect_page(v, key, limit, tracks, &mut 0)
}
fn collect_page(
    v: &Value,
    key: &str,
    limit: usize,
    tracks: &mut Vec<Track>,
    skip: &mut usize,
) -> Result<(), LoadResult> {
    if tracks.len() >= limit {
        return Ok(());
    }
    match v {
        Value::Array(items) => {
            for item in items {
                if tracks.len() >= limit {
                    break;
                }
                collect_page(item, key, limit, tracks, skip)?
            }
        }
        Value::Object(map) => {
            for (k, item) in map {
                if tracks.len() >= limit {
                    break;
                }
                if key == "videoRenderer" && k == "musicResponsiveListItemRenderer" {
                    if let Some(info) = music_info(item) {
                        tracks.push(try_build_track(info)?);
                    }
                } else if k == key {
                    if let Some(info) = track_info(item) {
                        if *skip > 0 {
                            *skip -= 1;
                            continue;
                        }
                        tracks.push(try_build_track(info)?)
                    }
                } else {
                    collect_page(item, key, limit, tracks, skip)?
                }
            }
        }
        _ => (),
    }
    Ok(())
}

fn parse_radio(data: &Value, seed: &str) -> Result<LoadResult, LoadResult> {
    let mut tracks = Vec::new();
    collect(data, "playlistPanelVideoRenderer", 50, &mut tracks)?;
    let mut seen = std::collections::HashSet::new();
    tracks.retain(|t| t.info.identifier != seed && seen.insert(t.info.identifier.clone()));
    if tracks.is_empty() {
        return Ok(LoadResult::empty());
    }
    Ok(playlist_result("YouTube Radio", 0, tracks))
}

fn parse_collection(data: &Value, playlist: bool) -> Result<LoadResult, LoadResult> {
    parse_window(data, playlist, 0, usize::MAX)
}
fn parse_window(
    data: &Value,
    playlist: bool,
    mut offset: usize,
    count: usize,
) -> Result<LoadResult, LoadResult> {
    let mut tracks = Vec::new();
    let (key, limit) = if playlist {
        ("playlistVideoRenderer", usize::MAX)
    } else {
        ("videoRenderer", 10)
    };
    collect_page(data, key, limit.min(count), &mut tracks, &mut offset)?;
    if tracks.is_empty() {
        return Ok(LoadResult::empty());
    }
    if !playlist {
        return Ok(LoadResult::Search(tracks));
    }
    let name = label(&data["metadata"]["playlistMetadataRenderer"]["title"])
        .or_else(|| label(&data["header"]["playlistHeaderRenderer"]["title"]))
        .unwrap_or_else(|| "YouTube Playlist".into());
    Ok(playlist_result(name, 0, tracks))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn radio_excludes_seed_and_repeated_upload_ids() {
        let data = json!({"contents":(["seed","other","other"].map(|id|json!({"playlistPanelVideoRenderer":{"videoId":id,"title":"Music"}})))});
        let LoadResult::Playlist(p) = parse_radio(&data, "seed").unwrap() else {
            panic!()
        };
        assert_eq!(p.tracks.len(), 1);
        assert_eq!(p.tracks[0].info.identifier, "other");
    }
    #[test]
    fn identifiers() {
        let id = "aB_12-34567";
        for input in [
            id,
            "https://youtu.be/aB_12-34567?t=5",
            "https://music.youtube.com/watch?t=2&v=aB_12-34567#t",
            "https://youtube.com/shorts/aB_12-34567",
            "https://www.youtube-nocookie.com/embed/aB_12-34567",
            "https://youtube.com/live/aB_12-34567",
        ] {
            assert_eq!(target(input), Some(Target::Video(id.into())));
        }
        for input in [
            "https://youtube.com/playlist?list=PL_x",
            "https://youtube.com/watch?v=aB_12-34567&list=PL_x",
        ] {
            assert_eq!(target(input), Some(Target::Playlist("PL_x".into())));
        }
        for input in [
            "short",
            "abcdefghij!",
            "https://notyoutube.com/watch?v=aB_12-34567",
            "https://youtu.be/",
            "https://youtube.com/playlist?list=",
        ] {
            assert_eq!(target(input), None);
        }
    }
    #[test]
    fn music_song() {
        let column = |runs: Value| json!({"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":runs}}});
        let item = json!({"musicResponsiveListItemRenderer":{
            "playlistItemData":{"videoId":"song"},
            "flexColumns":[column(json!([{"text":"Title"}])),column(json!([{"text":"Artist"},{"text":" • "},{"text":"2:01"}]))]
        }});
        let LoadResult::Search(t) = parse_collection(&item, false).unwrap() else {
            panic!()
        };
        assert_eq!(t[0].info.length, 121000);
        assert_eq!(t[0].info.author, "Artist");
    }
    #[test]
    fn nested_search() {
        let data = json!({"contents":[{"items":[{"videoRenderer":{"title":"missing id"}},{"videoRenderer":{
            "videoId":"one","title":{"runs":[{"text":"A "},{"text":"song"}]},"ownerText":{"runs":[{"text":"Singer"}]},
            "lengthText":{"simpleText":"1:02:03"},"thumbnail":{"thumbnails":[{"url":"small"},{"url":"large"}]}
        }},{"videoRenderer":{"videoId":"two","title":{"simpleText":"Concert"},"lengthSeconds":"123","badges":[{"metadataBadgeRenderer":{"style":"BADGE_STYLE_TYPE_LIVE_NOW"}}]}}]}]});
        let LoadResult::Search(t) = parse_collection(&data, false).unwrap() else {
            panic!()
        };
        assert_eq!(t.len(), 2);
        let a = &t[0].info;
        assert_eq!(a.title, "A song");
        assert_eq!(a.author, "Singer");
        assert_eq!(a.length, 3723000);
        assert_eq!(a.artwork_url.as_deref(), Some("large"));
        assert!(t[1].info.is_stream && !t[1].info.is_seekable);
        assert_eq!(t[1].info.length, 0);
    }
    #[test]
    fn search_limit_and_encoding_failure() {
        let item = json!({"videoRenderer":{"videoId":"x","title":"Song"}});
        let LoadResult::Search(t) = parse_collection(&json!(vec![item; 12]), false).unwrap() else {
            panic!()
        };
        assert_eq!(t.len(), 10);
        assert!(parse_collection(
            &json!({"videoRenderer":{"videoId":"x","title":"a".repeat(70000)}}),
            false
        )
        .is_err());
    }
    #[test]
    fn playlist_order() {
        let data = json!({"metadata":{"playlistMetadataRenderer":{"title":"Mix"}},"contents":[
            {"playlistVideoRenderer":{"videoId":"one","title":"First","shortBylineText":{"simpleText":"Artist"},"lengthSeconds":"93"}},
            {"playlistVideoRenderer":{}},{"playlistVideoRenderer":{"videoId":"two","title":"Second","lengthText":{"runs":[{"text":"3:01"}]}}}]});
        let LoadResult::Playlist(p) = parse_collection(&data, true).unwrap() else {
            panic!()
        };
        let LoadResult::Playlist(page) = parse_window(&data, true, 1, 1).unwrap() else {
            panic!()
        };
        assert_eq!(page.tracks, p.tracks[1..]);
        assert_eq!(p.info.name, "Mix");
        assert_eq!(p.tracks.len(), 2);
        assert_eq!(p.tracks[0].info.author, "Artist");
        assert_eq!(p.tracks[0].info.length, 93000);
        assert_eq!(p.tracks[1].info.title, "Second");
        assert_eq!(p.tracks[1].info.length, 181000);
    }
    #[test]
    fn direct_audio() {
        let opus = r#"audio/webm; codecs="opus""#;
        let mut formats = vec![
            json!({"mimeType":opus,"signatureCipher":"abc","bitrate":999}),
            json!({"mimeType":"video/mp4","url":"https://x/video"}),
            json!({"mimeType":opus,"url":""}),
        ];
        let select =
            |items: &[Value]| best_audio(&json!({"streamingData":{"adaptiveFormats":items}}));
        assert_eq!(select(&formats), None);
        formats.push(json!({"mimeType":"audio/mp4","bitrate":256,"url":"https://x/mp4"}));
        assert_eq!(select(&formats).unwrap(), "https://x/mp4");
        formats.push(
            json!({"mimeType":opus,"bitrate":160,"url":"https://x/high","signatureCipher":"abc"}),
        );
        formats.push(json!({"mimeType":opus,"bitrate":64,"url":"https://x/low"}));
        assert_eq!(select(&formats).unwrap(), "https://x/high");
    }
    #[test]
    fn player_details() {
        let info=track_info(&json!({"videoId":"abc","title":"Event","author":"Host","isLive":true,"lengthSeconds":"30"})).unwrap();
        assert!(info.is_stream);
        assert_eq!(info.length, 0);
        assert_eq!(info.author, "Host");
    }
}

#[cfg(test)]
mod playback_checks {
    #[tokio::test]
    #[ignore = "live network required"]
    async fn youtube_pcm_to_opus() {
        let client = reqwest::Client::new();
        let mut encoder = crate::audio::OpusEncoder::new().unwrap();
        for offset in [0, 30000] {
            let mut pipe = super::open_audio(&client, "xtJcd3xPJn4", offset)
                .await
                .unwrap();
            let mut peak = 0f32;
            for _ in 0..250 {
                let crate::audio::AudioFrame::Pcm(pcm) = pipe.next_frame().await.unwrap().unwrap()
                else {
                    panic!("expected AAC")
                };
                peak = peak.max(pcm.iter().map(|v| v.abs()).fold(0f32, f32::max));
                assert!(!encoder.encode_float(&pcm).unwrap().is_empty());
            }
            assert!(peak > 0.003);
            eprintln!("offset={offset} frames=250 peak={peak}");
            drop(pipe);
        }
    }
}
