//! Provider matching. Only cache public video identifiers, never signed media URLs.
use crate::{
    config::Config,
    protocol::{LoadResult, TrackInfo},
};
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Register before serving requests. Smaller scores rank first. None rejects a match.
pub trait MatchPlugin: Send + Sync {
    fn score(&self, requested: &TrackInfo, candidate: &TrackInfo) -> Option<u64>;
}
static PLUGIN: OnceLock<Box<dyn MatchPlugin>> = OnceLock::new();
pub fn register(plugin: Box<dyn MatchPlugin>) -> Result<(), Box<dyn MatchPlugin>> {
    PLUGIN.set(plugin)
}
type Key = (String, String, u64);
type Entry = (Key, Instant, String);
static CACHE: LazyLock<Mutex<VecDeque<Entry>>> = LazyLock::new(Default::default);
fn normalize(s: &str) -> String {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
fn score(key: &Key, candidate: &TrackInfo) -> Option<u64> {
    let (artist, title, length) = key;
    let delta = length.abs_diff(candidate.length);
    if title.is_empty() || (*length != 0 && delta >= 15000) {
        return None;
    }
    let name = normalize(&candidate.title);
    let contains = |s: &str, q: &str| format!(" {s} ").contains(&format!(" {q} "));
    if !contains(&name, title) {
        return None;
    }
    let artist_match = !artist.is_empty()
        && (contains(&normalize(&candidate.author), artist) || contains(&name, artist));
    let penalty = ["cover", "remix", "karaoke", "live", "slowed"]
        .iter()
        .any(|w| contains(&name, w) && !contains(title, w));
    Some(
        if *length == 0 { 0 } else { delta }
            + u64::from(!artist_match) * 10000
            + u64::from(penalty) * 20000,
    )
}
pub async fn resolve(
    client: &reqwest::Client,
    cfg: &Config,
    info: &TrackInfo,
) -> anyhow::Result<String> {
    anyhow::ensure!(cfg.sources.youtube, "YouTube disabled");
    let key = (normalize(&info.author), normalize(&info.title), info.length);
    let cacheable = PLUGIN.get().is_none() && key.0.len() + key.1.len() <= 512;
    if cacheable {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, id)) = cache
            .iter()
            .find(|(k, t, _)| k == &key && t.elapsed() < Duration::from_secs(300))
        {
            return Ok(id.clone());
        }
    }
    anyhow::ensure!(
        !key.1.is_empty() || PLUGIN.get().is_some(),
        "no matching media for provider"
    );
    let q = format!("{} {} audio", info.author, info.title);
    let LoadResult::Search(matches) = tokio::time::timeout(
        Duration::from_secs(4),
        super::youtube::search(client, cfg, &q, false),
    )
    .await?
    else {
        anyhow::bail!("provider lookup failed")
    };
    let (_, id) = matches
        .into_iter()
        .filter(|t| !t.info.is_stream)
        .filter_map(|t| {
            let rank = match PLUGIN.get() {
                Some(p) => p.score(info, &t.info),
                None => score(&key, &t.info),
            }?;
            Some((rank, t.info.identifier))
        })
        .min_by_key(|v| v.0)
        .ok_or_else(|| anyhow::anyhow!("no matching media for provider"))?;
    if cacheable {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|(k, _, _)| k != &key);
        if cache.len() >= 256 {
            cache.pop_front();
        }
        cache.push_back((key, Instant::now(), id.clone()));
    }
    Ok(id)
}
#[test]
fn token_boundaries() {
    assert_eq!(normalize(" A—Song!  (Official)"), "a song official");
}

#[test]
fn ranking_prefers_artist_and_original() {
    let mut info = TrackInfo {
        identifier: "a".into(),
        is_seekable: true,
        author: "Artist - Topic".into(),
        length: 99000,
        is_stream: false,
        position: 0,
        title: "The Song".into(),
        uri: None,
        artwork_url: None,
        isrc: None,
        source_name: "youtube".into(),
    };
    let key = ("artist".into(), "the song".into(), 100000);
    let original = score(&key, &info).unwrap();
    info.title = "The Song (Cover)".into();
    assert!(score(&key, &info).unwrap() > original);
    info.title = "The Songbook".into();
    assert_eq!(score(&key, &info), None);
}
