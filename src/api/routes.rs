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
    let mut body = state.monitor.render_prometheus(sessions, players, playing);
    body.push_str(&state.sessions.transport_metrics());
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
            (
                StatusCode::OK,
                Json(serde_json::json!({ "reloaded": true })),
            )
                .into_response()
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

pub async fn lyrics(State(state): State<Arc<AppState>>, Query(q): Query<LyricsQuery>) -> Response {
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

    let filters = vec!["volume", "equalizer"]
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
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub identifier: String,
}

pub async fn load_tracks(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LoadTracksQuery>,
) -> Json<LoadResult> {
    let cfg = state.config.read().await.clone();
    if cfg.sources.youtube && (query.offset.is_some() || query.limit.is_some()) {
        if let crate::sources::IdentifierKind::YouTubeUrl(url) =
            crate::sources::classify_identifier(&query.identifier)
        {
            return Json(
                crate::sources::youtube::load_window(
                    &state.http,
                    &url,
                    query.offset.unwrap_or(0),
                    query.limit.unwrap_or(50).clamp(1, 100),
                )
                .await,
            );
        }
    }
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

// Striped locks keep PATCH/DELETE ordered across async resolver and command dispatch.
fn player_lock(sid: &str, gid: &str) -> &'static tokio::sync::Mutex<()> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    static LOCKS: [tokio::sync::Mutex<()>; 1024] =
        [const { tokio::sync::Mutex::const_new(()) }; 1024];
    let mut h = DefaultHasher::new();
    (sid, gid).hash(&mut h);
    &LOCKS[h.finish() as usize % LOCKS.len()]
}
fn validate_update(req: &UpdatePlayerRequest) -> Result<(), &'static str> {
    if let Some(v) = &req.voice {
        if v.endpoint.trim().is_empty()
            || v.session_id.trim().is_empty()
            || v.token.trim().is_empty()
            || v.channel_id
                .as_deref()
                .and_then(|v| v.parse::<u64>().ok())
                .is_none_or(|n| n == 0)
        {
            return Err("Voice update requires endpoint, token, sessionId and channelId");
        }
    }
    if req.end_time == Some(Some(0)) {
        return Err("endTime must be positive");
    }
    if req.volume.is_some_and(|v| v > 1000) {
        return Err("volume must be in 0..1000");
    }
    if let Some(f) = &req.filters {
        let mut others = f.clone();
        others.equalizer = None;
        others.volume = None;
        if others != Default::default() {
            return Err("Unsupported audio effect. Supported filters are volume and equalizer");
        }
        if f.volume.is_some_and(|v| !(0.0..=5.0).contains(&v))
            || f.equalizer
                .iter()
                .flatten()
                .any(|b| b.band >= 15 || !(-0.25..=1.0).contains(&b.gain))
        {
            return Err("Invalid volume or equalizer band");
        }
    }
    Ok(())
}

pub async fn update_player(
    State(state): State<Arc<AppState>>,
    Path((session_id, guild_id)): Path<(String, String)>,
    Query(query): Query<UpdatePlayerQuery>,
    Json(req): Json<UpdatePlayerRequest>,
) -> Response {
    let path = format!("/v4/sessions/{}/players/{}", session_id, guild_id);
    let _guard = player_lock(&session_id, &guild_id).lock().await;
    if !state.sessions.has_session(&session_id) {
        return json_error(StatusCode::NOT_FOUND, &path, "Session not found");
    }
    if let Err(msg) = validate_update(&req) {
        return json_error(StatusCode::BAD_REQUEST, &path, msg);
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

    let current = state.sessions.get_player(&session_id, &guild_id);
    let target = resolved_track
        .as_ref()
        .and_then(|v| v.as_ref())
        .or_else(|| current.as_ref()?.track.as_ref());
    if let Some(track) = target {
        let pos = req.position.unwrap_or_else(|| {
            if resolved_track.is_some() {
                0
            } else {
                current.as_ref().map_or(0, |p| p.state.position)
            }
        });
        if req.position.is_some()
            && pos > 0
            && (!track.info.is_seekable || (track.info.length > 0 && pos >= track.info.length))
        {
            return json_error(
                StatusCode::BAD_REQUEST,
                &path,
                "Invalid seek for this track",
            );
        }
        if req.end_time.flatten().is_some_and(|end| end <= pos) {
            return json_error(
                StatusCode::BAD_REQUEST,
                &path,
                "endTime must follow position",
            );
        }
    }
    let stop = matches!(resolved_track, Some(None));
    match state.sessions.update_with_playback(
        &session_id,
        &guild_id,
        &req,
        query.no_replace,
        resolved_track,
    ) {
        Ok((player, restart)) => {
            let mut spawned = false;
            let key = (session_id.clone(), guild_id.clone());

            // 1. Spawn / reconnect real Discord Voice Gateway v8 worker when voice state arrives.
            if req.voice.is_some()
                || restart
                || (player.track.is_some()
                    && state
                        .voice_workers
                        .get(&key)
                        .is_some_and(|w| w.tx.is_closed()))
            {
                let voice = &player.voice;
                if !voice.token.is_empty()
                    && !voice.endpoint.is_empty()
                    && !voice.session_id.is_empty()
                {
                    if let Some(user_id) = state.sessions.session_user_id(&session_id) {
                        let params = crate::voice::worker::VoiceConnectParams {
                            channel_id: voice.channel_id.clone(),
                            guild_id: guild_id.clone(),
                            user_id,
                            session_id: voice.session_id.clone(),
                            token: voice.token.clone(),
                            endpoint: voice.endpoint.clone(),
                        };
                        let needs_spawn = state
                            .voice_workers
                            .get(&key)
                            .map(|w| w.tx.is_closed() || w.params != params)
                            .unwrap_or(true);
                        if needs_spawn {
                            if let Some((_, old)) = state.voice_workers.remove(&key) {
                                let _ = old
                                    .tx
                                    .try_send(crate::voice::worker::VoiceCommand::Shutdown);
                            }
                            let fb = crate::session::manager::Feedback {
                                sessions: state.sessions.clone(),
                                sid: session_id.clone(),
                                gid: guild_id.clone(),
                                worker: state.sessions.bind_worker(&session_id, &guild_id),
                                generation: 0,
                            };
                            let handle = crate::voice::worker::VoiceWorkerHandle::spawn(
                                params,
                                fb,
                                state.config.read().await.clone(),
                            );
                            state.voice_workers.insert(key.clone(), handle);
                            spawned = true;
                        }
                    }
                }
            }

            // A voice-only PATCH may arrive after a track or replace a dead worker.
            if let Some(worker) = state.voice_workers.get(&key).map(|w| w.tx.clone()) {
                use crate::voice::worker::VoiceCommand;
                if spawned || restart || req.volume.is_some() || req.filters.is_some() {
                    let _ = worker.send(VoiceCommand::mix(&player)).await;
                }
                let command = VoiceCommand::for_update(
                    &state.http,
                    &player,
                    spawned || restart,
                    stop,
                    req.paused,
                );
                if let Some(mut command) = command {
                    if let VoiceCommand::Play { generation, .. } = &mut command {
                        *generation = state
                            .sessions
                            .generation(&session_id, &guild_id)
                            .unwrap_or_default();
                    }
                    if worker.send(command).await.is_err() {
                        tracing::warn!(%guild_id, "voice worker closed before player update");
                    }
                }
            }

            (StatusCode::OK, Json(player)).into_response()
        }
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
    let _guard = player_lock(&session_id, &guild_id).lock().await;
    if let Some((_, worker)) = state
        .voice_workers
        .remove(&(session_id.clone(), guild_id.clone()))
    {
        let _ = worker
            .tx
            .try_send(crate::voice::worker::VoiceCommand::Shutdown);
    }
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

pub async fn queue_next(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthIdentity>,
    Path((sid, gid)): Path<(String, String)>,
    Json(encoded): Json<Option<String>>,
) -> StatusCode {
    if !auth.is_admin {
        return StatusCode::FORBIDDEN;
    }
    let _guard = player_lock(&sid, &gid).lock().await;
    let Some(generation) = state.sessions.generation(&sid, &gid) else {
        return StatusCode::NOT_FOUND;
    };
    let Some(tx) = state
        .voice_workers
        .get(&(sid.clone(), gid.clone()))
        .map(|w| w.tx.clone())
    else {
        return StatusCode::CONFLICT;
    };
    let next = if let Some(encoded) = encoded {
        let Ok(info) = decode_track(&encoded) else {
            return StatusCode::BAD_REQUEST;
        };
        if info.is_stream
            || !matches!(
                info.source_name.as_str(),
                "youtube" | "youtubemusic" | "spotify" | "deezer" | "jiosaavn" | "soundcloud"
            )
        {
            return StatusCode::BAD_REQUEST;
        }
        let cfg = state.config.read().await;
        if !cfg.sources.youtube {
            return StatusCode::FORBIDDEN;
        }
        let Some(current) = state.sessions.get_player(&sid, &gid).and_then(|p| p.track) else {
            return StatusCode::CONFLICT;
        };
        if current.info.is_stream || current.info.length == 0 {
            return StatusCode::CONFLICT;
        }
        Some(Box::new(Track {
            encoded,
            info,
            plugin_info: Default::default(),
            user_data: Default::default(),
        }))
    } else {
        None
    };
    match tx.try_send(crate::voice::worker::VoiceCommand::Queue(generation, next)) {
        Ok(()) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}
