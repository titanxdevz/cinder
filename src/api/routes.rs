use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::protocol::{
    decode_track, ErrorResponse, GitInfo, InfoResponse, LoadResult, RoutePlannerStatus, Track,
    UpdatePlayerRequest, UpdateSessionRequest, VersionInfo,
};
use crate::session::SessionError;

use super::{AppState, AuthIdentity};

pub const LAVALINK_VERSION: &str = "4.0.8";

fn json_error(status: StatusCode, path: &str, message: impl Into<String>) -> Response {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let body = ErrorResponse {
        timestamp,
        status: status.as_u16(),
        error: status.canonical_reason().unwrap_or("Error").to_string(),
        trace: None,
        message: message.into(),
        path: path.to_string(),
    };
    (status, Json(body)).into_response()
}

pub async fn version() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        LAVALINK_VERSION,
    )
}

pub async fn metrics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let (sessions, players, playing) = state.sessions.counts();
    let body = state.monitor.render_prometheus(sessions, players, playing);
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
}

pub async fn health(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": LAVALINK_VERSION,
        "uptimeMs": state.started_at.elapsed().as_millis() as u64,
    }))
}

pub async fn reload_config(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthIdentity>,
) -> Response {
    if !auth.is_admin {
        return json_error(
            StatusCode::FORBIDDEN,
            "/v4/config/reload",
            "Admin authorization required to reload config",
        );
    }

    match Config::load(state.config_path.as_deref()) {
        Ok(new_cfg) => {
            *state.config.write().await = new_cfg;
            (StatusCode::OK, Json(serde_json::json!({ "reloaded": true }))).into_response()
        }
        Err(err) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "/v4/config/reload",
            format!("Failed to reload config: {}", err),
        ),
    }
}

pub async fn list_presets() -> Json<serde_json::Value> {
    let items: Vec<serde_json::Value> = crate::presets::list_presets()
        .into_iter()
        .map(|name| {
            serde_json::json!({
                "name": name,
                "filters": crate::presets::lookup_preset(name)
            })
        })
        .collect();
    Json(serde_json::Value::Array(items))
}

#[derive(serde::Deserialize)]
pub struct LyricsQuery {
    pub track: String,
    #[serde(default)]
    pub artist: String,
}

pub async fn lyrics(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LyricsQuery>,
) -> Response {
    if q.track.trim().is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "/v4/lyrics",
            "Missing required query parameter: track",
        );
    }
    match crate::sources::lyrics::fetch_lyrics(&state.http, &q.track, &q.artist).await {
        Some(res) => (StatusCode::OK, Json(res)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

pub async fn info(State(state): State<Arc<AppState>>) -> Json<InfoResponse> {
    let cfg = state.config.read().await;
    let mut source_managers = Vec::new();
    if cfg.sources.http {
        source_managers.push("http".to_string());
    }
    if cfg.sources.soundcloud {
        source_managers.push("soundcloud".to_string());
    }
    if cfg.sources.youtube {
        source_managers.push("youtube".to_string());
    }
    if cfg.sources.spotify {
        source_managers.push("spotify".to_string());
    }
    source_managers.push("jiosaavn".to_string());
    source_managers.push("deezer".to_string());
    source_managers.push("lyrics".to_string());

    let filters = vec![
        "volume",
        "equalizer",
        "karaoke",
        "timescale",
        "tremolo",
        "vibrato",
        "rotation",
        "distortion",
        "channelMix",
        "lowPass",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    Json(InfoResponse {
        version: VersionInfo {
            semver: LAVALINK_VERSION.to_string(),
            major: 4,
            minor: 0,
            patch: 8,
            pre_release: None,
            build: None,
        },
        build_time: 0,
        git: GitInfo {
            branch: "main".to_string(),
            commit: env!("CARGO_PKG_VERSION").to_string(),
            commit_time: 0,
        },
        jvm: "rust".to_string(),
        lavaplayer: "cinder-audio".to_string(),
        source_managers,
        filters,
        plugins: Vec::new(),
    })
}

pub async fn stats(State(state): State<Arc<AppState>>) -> Json<crate::protocol::StatsResponse> {
    let (_sessions, players, playing) = state.sessions.counts();
    Json(state.monitor.collect_stats(players, playing))
}

#[derive(Debug, Deserialize)]
pub struct LoadTracksQuery {
    pub identifier: String,
}

pub async fn load_tracks(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LoadTracksQuery>,
) -> Json<LoadResult> {
    let cfg = state.config.read().await.clone();
    let result = crate::sources::load_tracks(&state.http, &cfg, &query.identifier).await;
    Json(result)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecodeTrackQuery {
    pub encoded_track: Option<String>,
    pub track: Option<String>,
}

pub async fn decode_track_handler(Query(query): Query<DecodeTrackQuery>) -> Response {
    let encoded = match query.encoded_track.or(query.track) {
        Some(t) if !t.is_empty() => t,
        _ => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "/v4/decodetrack",
                "Missing encodedTrack query parameter",
            );
        }
    };

    match decode_track(&encoded) {
        Ok(info) => {
            let track = Track {
                encoded,
                info,
                plugin_info: serde_json::Map::new(),
                user_data: serde_json::Map::new(),
            };
            (StatusCode::OK, Json(track)).into_response()
        }
        Err(err) => json_error(
            StatusCode::BAD_REQUEST,
            "/v4/decodetrack",
            format!("Failed to decode track: {}", err),
        ),
    }
}

pub async fn decode_tracks_handler(Json(encoded_tracks): Json<Vec<String>>) -> Response {
    let mut tracks: Vec<Track> = Vec::with_capacity(encoded_tracks.len());
    for encoded in encoded_tracks {
        match decode_track(&encoded) {
            Ok(info) => tracks.push(Track {
                encoded,
                info,
                plugin_info: serde_json::Map::new(),
                user_data: serde_json::Map::new(),
            }),
            Err(err) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "/v4/decodetracks",
                    format!("Failed to decode track: {}", err),
                );
            }
        }
    }
    (StatusCode::OK, Json(tracks)).into_response()
}

pub async fn update_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
    Json(req): Json<UpdateSessionRequest>,
) -> Response {
    match state.sessions.update_session(&session_id, req) {
        Some(resp) => (StatusCode::OK, Json(resp)).into_response(),
        None => json_error(
            StatusCode::NOT_FOUND,
            &format!("/v4/sessions/{}", session_id),
            "Session not found",
        ),
    }
}

pub async fn list_players(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Response {
    match state.sessions.list_players(&session_id) {
        Some(players) => (StatusCode::OK, Json(players)).into_response(),
        None => json_error(
            StatusCode::NOT_FOUND,
            &format!("/v4/sessions/{}/players", session_id),
            "Session not found",
        ),
    }
}

pub async fn get_player(
    State(state): State<Arc<AppState>>,
    Path((session_id, guild_id)): Path<(String, String)>,
) -> Response {
    let path = format!("/v4/sessions/{}/players/{}", session_id, guild_id);
    if !state.sessions.has_session(&session_id) {
        return json_error(StatusCode::NOT_FOUND, &path, "Session not found");
    }
    match state.sessions.get_player(&session_id, &guild_id) {
        Some(player) => (StatusCode::OK, Json(player)).into_response(),
        None => json_error(StatusCode::NOT_FOUND, &path, "Player not found"),
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePlayerQuery {
    #[serde(default)]
    pub no_replace: bool,
}

pub async fn update_player(
    State(state): State<Arc<AppState>>,
    Path((session_id, guild_id)): Path<(String, String)>,
    Query(query): Query<UpdatePlayerQuery>,
    Json(req): Json<UpdatePlayerRequest>,
) -> Response {
    let path = format!("/v4/sessions/{}/players/{}", session_id, guild_id);
    if !state.sessions.has_session(&session_id) {
        return json_error(StatusCode::NOT_FOUND, &path, "Session not found");
    }

    let resolved_track: Option<Option<Track>> = if let Some(ref track_req) = req.track {
        if track_req.encoded.is_some() && track_req.identifier.is_some() {
            return json_error(
                StatusCode::BAD_REQUEST,
                &path,
                "Cannot specify both encoded and identifier in track payload",
            );
        }

        if let Some(ref encoded_opt) = track_req.encoded {
            match encoded_opt {
                None => Some(None),
                Some(encoded) => match decode_track(encoded) {
                    Ok(info) => {
                        let t = Track {
                            encoded: encoded.clone(),
                            info,
                            plugin_info: serde_json::Map::new(),
                            user_data: track_req.user_data.clone().unwrap_or_default(),
                        };
                        Some(Some(t))
                    }
                    Err(err) => {
                        return json_error(
                            StatusCode::BAD_REQUEST,
                            &path,
                            format!("Invalid encoded track: {}", err),
                        );
                    }
                },
            }
        } else if let Some(ref identifier) = track_req.identifier {
            let cfg = state.config.read().await.clone();
            let loaded = crate::sources::load_tracks(&state.http, &cfg, identifier).await;
            let track = match loaded {
                LoadResult::Track(data) => Some(data),
                LoadResult::Search(mut data) => {
                    if data.is_empty() {
                        None
                    } else {
                        Some(data.remove(0))
                    }
                }
                LoadResult::Playlist(mut data) => {
                    if data.tracks.is_empty() {
                        None
                    } else {
                        Some(data.tracks.remove(0))
                    }
                }
                LoadResult::Empty | LoadResult::Error(_) => None,
            };

            match track {
                Some(mut t) => {
                    if let Some(ref user_data) = track_req.user_data {
                        t.user_data = user_data.clone();
                    }
                    Some(Some(t))
                }
                None => {
                    return json_error(
                        StatusCode::BAD_REQUEST,
                        &path,
                        format!("No playable track found for identifier: {}", identifier),
                    );
                }
            }
        } else {
            None
        }
    } else {
        None
    };

    match state.sessions.upsert_and_update_player(
        &session_id,
        &guild_id,
        &req,
        query.no_replace,
        resolved_track,
    ) {
        Ok(player) => (StatusCode::OK, Json(player)).into_response(),
        Err(SessionError::SessionNotFound) => {
            json_error(StatusCode::NOT_FOUND, &path, "Session not found")
        }
        Err(SessionError::MaxPlayersExceeded) => json_error(
            StatusCode::TOO_MANY_REQUESTS,
            &path,
            "Maximum players per session exceeded",
        ),
    }
}

pub async fn destroy_player(
    State(state): State<Arc<AppState>>,
    Path((session_id, guild_id)): Path<(String, String)>,
) -> Response {
    let path = format!("/v4/sessions/{}/players/{}", session_id, guild_id);
    match state.sessions.destroy_player(&session_id, &guild_id) {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(SessionError::SessionNotFound) => {
            json_error(StatusCode::NOT_FOUND, &path, "Session not found")
        }
        Err(SessionError::MaxPlayersExceeded) => {
            json_error(StatusCode::TOO_MANY_REQUESTS, &path, "Max players exceeded")
        }
    }
}

pub async fn routeplanner_status() -> Json<RoutePlannerStatus> {
    Json(RoutePlannerStatus {
        class: None,
        details: None,
    })
}

pub async fn routeplanner_free_address() -> StatusCode {
    StatusCode::NO_CONTENT
}

pub async fn routeplanner_free_all() -> StatusCode {
    StatusCode::NO_CONTENT
}
