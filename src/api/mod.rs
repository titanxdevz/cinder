pub mod metrics;
pub mod routes;
pub mod ws;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    extract::{Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use tokio::sync::RwLock;
use tower_http::{cors::CorsLayer, trace::TraceLayer};

use crate::config::Config;
use crate::protocol::ErrorResponse;
use crate::session::SessionManager;
use crate::voice::worker::VoiceWorkerHandle;
use dashmap::DashMap;

use self::metrics::SystemMonitor;

/// Authenticated caller identity attached to request extensions by `auth_middleware`.
#[derive(Debug, Clone)]
pub struct AuthIdentity {
    pub is_admin: bool,
    pub tenant_name: String,
    pub max_players: Option<usize>,
    pub allowed_sources: Option<Vec<String>>,
}

/// Shared server state passed to Axum handlers and middleware.
pub struct AppState {
    pub config: Arc<RwLock<Config>>,
    pub config_path: Option<PathBuf>,
    pub sessions: Arc<SessionManager>,
    pub voice_workers: DashMap<(String, String), VoiceWorkerHandle>,
    pub http: reqwest::Client,
    pub monitor: Arc<SystemMonitor>,
    pub started_at: Instant,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let provided = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let identity = if !provided.is_empty() {
        let cfg = state.config.read().await;
        if !cfg.server.password.is_empty()
            && constant_time_eq(provided.as_bytes(), cfg.server.password.as_bytes())
        {
            Some(AuthIdentity {
                is_admin: true,
                tenant_name: "admin".to_string(),
                max_players: None,
                allowed_sources: None,
            })
        } else {
            cfg.tenants.iter().find_map(|tenant| {
                if !tenant.password.is_empty()
                    && constant_time_eq(provided.as_bytes(), tenant.password.as_bytes())
                {
                    Some(AuthIdentity {
                        is_admin: false,
                        tenant_name: tenant.name.clone(),
                        max_players: Some(tenant.max_players),
                        allowed_sources: if tenant.allowed_sources.is_empty() {
                            None
                        } else {
                            Some(tenant.allowed_sources.clone())
                        },
                    })
                } else {
                    None
                }
            })
        }
    } else {
        None
    };

    let Some(identity) = identity else {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let body = ErrorResponse {
            timestamp,
            status: StatusCode::UNAUTHORIZED.as_u16(),
            error: "Unauthorized".to_string(),
            trace: None,
            message: "Invalid or missing Authorization header".to_string(),
            path: req.uri().path().to_string(),
        };
        return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
    };

    req.extensions_mut().insert(identity);
    next.run(req).await
}

pub fn build_router(state: Arc<AppState>, metrics_enabled: bool) -> Router {
    let mut public_routes = Router::new()
        .route("/version", get(routes::version))
        .route("/v4/health", get(routes::health));
    if metrics_enabled {
        public_routes = public_routes.route("/metrics", get(routes::metrics));
        public_routes = public_routes.route(
            "/dashboard",
            get(|| async { axum::response::Html(include_str!("dashboard.html")) }),
        );
    }

    let protected_routes = Router::new()
        .route("/v4/websocket", get(ws::ws_handler))
        .route("/v4/info", get(routes::info))
        .route("/v4/stats", get(routes::stats))
        .route("/v4/presets", get(routes::list_presets))
        .route("/v4/lyrics", get(routes::lyrics))
        .route("/v4/config/reload", post(routes::reload_config))
        .route(
            "/v4/sessions/{sessionId}/players/{guildId}/next",
            post(routes::queue_next),
        )
        .route("/v4/loadtracks", get(routes::load_tracks))
        .route("/v4/decodetrack", get(routes::decode_track_handler))
        .route("/v4/decodetracks", post(routes::decode_tracks_handler))
        .route("/v4/sessions/{sessionId}", patch(routes::update_session))
        .route(
            "/v4/sessions/{sessionId}/players",
            get(routes::list_players),
        )
        .route(
            "/v4/sessions/{sessionId}/players/{guildId}",
            get(routes::get_player)
                .patch(routes::update_player)
                .delete(routes::destroy_player),
        )
        .route("/v4/routeplanner/status", get(routes::routeplanner_status))
        .route(
            "/v4/routeplanner/free/address",
            post(routes::routeplanner_free_address),
        )
        .route(
            "/v4/routeplanner/free/all",
            post(routes::routeplanner_free_all),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    public_routes
        .merge(protected_routes)
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

pub async fn serve(cfg: Config) -> anyhow::Result<()> {
    serve_with_path(cfg, None).await
}

pub async fn serve_with_path(cfg: Config, config_path: Option<PathBuf>) -> anyhow::Result<()> {
    let started_at = Instant::now();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!(
            "cinder/{} (Lavalink v4)",
            env!("CARGO_PKG_VERSION")
        ))
        .build()?;

    let sessions = Arc::new(SessionManager::new(
        cfg.lavalink.session_timeout_secs,
        cfg.lavalink.max_players_per_session,
    ));
    let monitor = Arc::new(SystemMonitor::new(started_at));

    let addr: SocketAddr = format!("{}:{}", cfg.server.host, cfg.server.port).parse()?;
    let stats_interval_secs = cfg.lavalink.stats_interval_secs.max(1);
    let metrics_enabled = cfg.server.metrics_enabled;

    let state = Arc::new(AppState {
        config: Arc::new(RwLock::new(cfg)),
        config_path,
        sessions: sessions.clone(),
        voice_workers: DashMap::new(),
        http,
        monitor: monitor.clone(),
        started_at,
    });

    // Background periodic stats broadcast, track completion ticks, & expired session reaper.
    let bg_state = state.clone();
    let bg_sessions = sessions;
    let bg_monitor = monitor;
    tokio::spawn(async move {
        let mut stats_tick = tokio::time::interval(Duration::from_secs(stats_interval_secs));
        let mut sweep_tick = tokio::time::interval(Duration::from_secs(5));
        let mut player_tick = tokio::time::interval(Duration::from_millis(250));
        stats_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        sweep_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        player_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = stats_tick.tick() => {
                    let (_s, players, playing) = bg_sessions.counts();
                    let mut stats = bg_monitor.collect_stats(players, playing);
                    let frames=bg_sessions.frame_stats();if players>0{stats.frame_stats=Some(frames);}
                    bg_sessions.broadcast_stats(&stats);
                }
                _ = player_tick.tick() => {
                    bg_sessions.tick_players();
                }
                _ = sweep_tick.tick() => {
                    bg_sessions.sweep_expired();
                    reap_voice_workers(&bg_sessions, &bg_state.voice_workers);
                }
            }
        }
    });

    let app = build_router(state, metrics_enabled);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, lavalink = routes::LAVALINK_VERSION, "Cinder server listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    tracing::info!("Cinder server stopped cleanly");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

fn reap_voice_workers(
    sessions: &SessionManager,
    workers: &DashMap<(String, String), VoiceWorkerHandle>,
) {
    workers.retain(|(session_id, _), worker| {
        if worker.tx.is_closed() {
            return false;
        }
        if sessions.has_session(session_id) {
            return true;
        }
        let _ = worker
            .tx
            .try_send(crate::voice::worker::VoiceCommand::Shutdown);
        false
    });
}

#[cfg(test)]
mod worker_tests {
    use super::*;
    use crate::voice::worker::{VoiceCommand, VoiceConnectParams};

    #[test]
    fn reaper_keeps_live_session_and_stops_orphan() {
        let sessions = SessionManager::new(60, 10);
        let (sid, conn, _, _events) = sessions.create_or_resume("user".into(), None, None);
        let workers = DashMap::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let params = VoiceConnectParams {
            channel_id: Some("42".into()),
            guild_id: "guild".into(),
            user_id: "user".into(),
            session_id: "voice".into(),
            token: "test".into(),
            endpoint: "example.invalid".into(),
        };
        workers.insert(
            (sid.clone(), "guild".into()),
            VoiceWorkerHandle { tx, params },
        );
        reap_voice_workers(&sessions, &workers);
        assert_eq!(workers.len(), 1);
        sessions.disconnect(&sid, conn);
        reap_voice_workers(&sessions, &workers);
        assert!(workers.is_empty());
        assert!(matches!(rx.try_recv(), Ok(VoiceCommand::Shutdown)));
    }
}
