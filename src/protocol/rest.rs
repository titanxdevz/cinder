use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::protocol::filters::Filters;

/// Lavalink v4 Track object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub encoded: String,
    pub info: TrackInfo,
    #[serde(default)]
    pub plugin_info: Map<String, Value>,
    #[serde(default)]
    pub user_data: Map<String, Value>,
}

/// Lavalink v4 TrackInfo object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackInfo {
    pub identifier: String,
    pub is_seekable: bool,
    pub author: String,
    pub length: u64,
    pub is_stream: bool,
    pub position: u64,
    pub title: String,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub isrc: Option<String>,
    pub source_name: String,
}

/// Lavalink v4 PlaylistInfo object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistInfo {
    pub name: String,
    pub selected_track: i32,
}

/// Lavalink v4 Playlist data payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistData {
    pub info: PlaylistInfo,
    #[serde(default)]
    pub plugin_info: Map<String, Value>,
    pub tracks: Vec<Track>,
}

/// Exception severity as defined by Lavalink v4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Common,
    Suspicious,
    Fault,
}

/// Lavalink v4 Exception object used by `loadtracks` error responses and `TrackExceptionEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadException {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub severity: Severity,
    pub cause: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause_stack_trace: Option<String>,
}

/// Lavalink v4 `GET /v4/loadtracks` response.
#[derive(Debug, Clone, PartialEq)]
pub enum LoadResult {
    Track(Track),
    Playlist(PlaylistData),
    Search(Vec<Track>),
    Empty,
    Error(LoadException),
}

impl Serialize for LoadResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("LoadResult", 2)?;
        match self {
            LoadResult::Track(track) => {
                s.serialize_field("loadType", "track")?;
                s.serialize_field("data", track)?;
            }
            LoadResult::Playlist(playlist) => {
                s.serialize_field("loadType", "playlist")?;
                s.serialize_field("data", playlist)?;
            }
            LoadResult::Search(tracks) => {
                s.serialize_field("loadType", "search")?;
                s.serialize_field("data", tracks)?;
            }
            LoadResult::Empty => {
                s.serialize_field("loadType", "empty")?;
                s.serialize_field("data", &serde_json::json!({}))?;
            }
            LoadResult::Error(exception) => {
                s.serialize_field("loadType", "error")?;
                s.serialize_field("data", exception)?;
            }
        }
        s.end()
    }
}

impl<'de> Deserialize<'de> for LoadResult {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawLoadResult {
            load_type: String,
            #[serde(default)]
            data: Option<Value>,
        }

        let raw = RawLoadResult::deserialize(deserializer)?;
        match raw.load_type.as_str() {
            "track" => {
                let data = raw
                    .data
                    .ok_or_else(|| serde::de::Error::missing_field("data"))?;
                serde_json::from_value(data)
                    .map(LoadResult::Track)
                    .map_err(serde::de::Error::custom)
            }
            "playlist" => {
                let data = raw
                    .data
                    .ok_or_else(|| serde::de::Error::missing_field("data"))?;
                serde_json::from_value(data)
                    .map(LoadResult::Playlist)
                    .map_err(serde::de::Error::custom)
            }
            "search" => {
                let data = raw
                    .data
                    .ok_or_else(|| serde::de::Error::missing_field("data"))?;
                serde_json::from_value(data)
                    .map(LoadResult::Search)
                    .map_err(serde::de::Error::custom)
            }
            "empty" => Ok(LoadResult::Empty),
            "error" => {
                let data = raw
                    .data
                    .ok_or_else(|| serde::de::Error::missing_field("data"))?;
                serde_json::from_value(data)
                    .map(LoadResult::Error)
                    .map_err(serde::de::Error::custom)
            }
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["track", "playlist", "search", "empty", "error"],
            )),
        }
    }
}

impl LoadResult {
    pub fn empty() -> Self {
        Self::Empty
    }

    pub fn error(message: impl Into<String>, severity: Severity, cause: impl Into<String>) -> Self {
        Self::Error(LoadException {
            message: Some(message.into()),
            severity,
            cause: cause.into(),
            cause_stack_trace: None,
        })
    }
}

/// Lavalink v4 `GET /v4/info` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoResponse {
    pub version: VersionInfo,
    pub build_time: u64,
    pub git: GitInfo,
    pub jvm: String,
    pub lavaplayer: String,
    pub source_managers: Vec<String>,
    pub filters: Vec<String>,
    pub plugins: Vec<PluginInfo>,
}

impl InfoResponse {
    pub fn cinder_default(source_managers: Vec<String>) -> Self {
        Self {
            version: VersionInfo {
                semver: "4.0.8".into(),
                major: 4,
                minor: 0,
                patch: 8,
                pre_release: None,
                build: None,
            },
            build_time: 0,
            git: GitInfo {
                branch: "main".into(),
                commit: "unknown".into(),
                commit_time: 0,
            },
            jvm: "rust".into(),
            lavaplayer: "cinder-audio".into(),
            source_managers,
            filters: vec![
                "volume".into(),
                "equalizer".into(),
                "karaoke".into(),
                "timescale".into(),
                "tremolo".into(),
                "vibrato".into(),
                "rotation".into(),
                "distortion".into(),
                "channelMix".into(),
                "lowPass".into(),
            ],
            plugins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionInfo {
    pub semver: String,
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_release: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitInfo {
    pub branch: String,
    pub commit: String,
    pub commit_time: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub name: String,
    pub version: String,
}

/// Lavalink v4 `GET /v4/stats` response and WebSocket `stats` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsResponse {
    pub players: u64,
    pub playing_players: u64,
    pub uptime: u64,
    pub memory: MemoryStats,
    pub cpu: CpuStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_stats: Option<FrameStats>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryStats {
    pub free: u64,
    pub used: u64,
    pub allocated: u64,
    pub reservable: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuStats {
    pub cores: usize,
    pub system_load: f64,
    pub lavalink_load: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameStats {
    pub sent: i64,
    pub nulled: i64,
    pub deficit: i64,
}

/// Lavalink v4 Player object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerResponse {
    pub guild_id: String,
    pub track: Option<Track>,
    pub volume: u16,
    pub paused: bool,
    pub state: PlayerState,
    pub voice: VoiceState,
    pub filters: Filters,
}

/// Lavalink v4 PlayerState object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerState {
    pub time: u64,
    pub position: u64,
    pub connected: bool,
    pub ping: i64,
}

/// Lavalink v4 VoiceState object.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceState {
    pub token: String,
    pub endpoint: String,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
}

/// Helper deserializer so JSON distinguishes an omitted field (`None`),
/// an explicit `null` (`Some(None)`), and a value (`Some(Some(v))`).
fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Nested `track` update object for `PATCH /v4/sessions/{sessionId}/players/{guildId}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePlayerTrack {
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub encoded: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_data: Option<Map<String, Value>>,
}

/// Request body for `PATCH /v4/sessions/{sessionId}/players/{guildId}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePlayerRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<UpdatePlayerTrack>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u64>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_time: Option<Option<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<Filters>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<VoiceState>,
}

/// Request body for `PATCH /v4/sessions/{sessionId}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resuming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
}

/// Response body for `PATCH /v4/sessions/{sessionId}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResponse {
    pub resuming: bool,
    pub timeout: u64,
}

/// Response body for `GET /v4/routeplanner/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutePlannerStatus {
    pub class: Option<String>,
    pub details: Option<RoutePlannerDetails>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutePlannerDetails {
    pub ip_block: IpBlock,
    pub failing_addresses: Vec<FailingAddress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotate_index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_address_index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_index: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpBlock {
    #[serde(rename = "type")]
    pub block_type: String,
    pub size: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailingAddress {
    pub failing_address: String,
    pub failing_timestamp: u64,
    pub failing_time: String,
}

impl RoutePlannerStatus {
    pub fn idle() -> Self {
        Self {
            class: None,
            details: None,
        }
    }
}

/// Lavalink v4 standard error response body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorResponse {
    pub timestamp: u64,
    pub status: u16,
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    pub message: String,
    pub path: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_result_variants_match_lavalink_v4_schema() {
        let empty = serde_json::to_value(LoadResult::Empty).unwrap();
        assert_eq!(
            empty,
            serde_json::json!({ "loadType": "empty", "data": {} })
        );

        let empty_roundtrip: LoadResult = serde_json::from_value(empty).unwrap();
        assert_eq!(empty_roundtrip, LoadResult::Empty);
        let empty_legacy: LoadResult =
            serde_json::from_value(serde_json::json!({ "loadType": "empty" })).unwrap();
        assert_eq!(empty_legacy, LoadResult::Empty);

        let err = serde_json::to_value(LoadResult::error(
            "yt-dlp not found",
            Severity::Common,
            "missing binary",
        ))
        .unwrap();
        assert_eq!(err["loadType"], "error");
        assert_eq!(err["data"]["severity"], "common");
        assert_eq!(err["data"]["message"], "yt-dlp not found");
    }

    #[test]
    fn info_response_has_cinder_identity() {
        let info = InfoResponse::cinder_default(vec!["http".into(), "youtube".into()]);
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(v["jvm"], "rust");
        assert_eq!(v["lavaplayer"], "cinder-audio");
        assert_eq!(v["version"]["semver"], "4.0.8");
    }

    #[test]
    fn update_player_distinguishes_omitted_null_and_value() {
        let omitted: UpdatePlayerRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.end_time, None);
        assert_eq!(omitted.track, None);

        let cleared: UpdatePlayerRequest =
            serde_json::from_str(r#"{"track":{"encoded":null},"endTime":null}"#).unwrap();
        assert_eq!(cleared.track.unwrap().encoded, Some(None));
        assert_eq!(cleared.end_time, Some(None));

        let set: UpdatePlayerRequest =
            serde_json::from_str(r#"{"track":{"encoded":"AAAA"},"endTime":5000}"#).unwrap();
        assert_eq!(set.track.unwrap().encoded, Some(Some("AAAA".into())));
        assert_eq!(set.end_time, Some(Some(5000)));
    }
}
