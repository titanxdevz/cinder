use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::protocol::ErrorResponse;

use super::AppState;

fn error_response(status: StatusCode, path: &str, message: &str) -> Response {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let body = ErrorResponse {
        timestamp,
        status: status.as_u16(),
        error: status
            .canonical_reason()
            .unwrap_or("Error")
            .to_string(),
        trace: None,
        message: message.to_string(),
        path: path.to_string(),
    };
    (status, Json(body)).into_response()
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let user_id = match headers
        .get("user-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "/v4/websocket",
                "Missing required User-Id header",
            );
        }
    };

    let client_name = headers
        .get("client-name")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let resume_id = headers
        .get("session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    ws.on_upgrade(move |socket| handle_socket(socket, state, user_id, client_name, resume_id))
}

async fn handle_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    user_id: String,
    client_name: Option<String>,
    resume_id: Option<String>,
) {
    let (session_id, conn_id, resumed, mut rx) =
        state
            .sessions
            .create_or_resume(user_id, client_name, resume_id);

    tracing::info!(session_id = %session_id, conn_id = conn_id, resumed = resumed, "WebSocket connected");

    let (mut sender, mut receiver) = socket.split();

    loop {
        tokio::select! {
            outbound = rx.recv() => {
                match outbound {
                    Some(msg) => {
                        match serde_json::to_string(&msg) {
                            Ok(text) => {
                                if sender.send(Message::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                tracing::error!(session_id = %session_id, error = %err, "Failed to serialize WS message");
                            }
                        }
                    }
                    None => break,
                }
            }
            inbound = receiver.next() => {
                match inbound {
                    Some(Ok(Message::Ping(payload))) => {
                        if sender.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {
                        // Lavalink v4 clients send commands over REST; ignore other WS frames.
                    }
                    Some(Err(err)) => {
                        tracing::debug!(session_id = %session_id, error = %err, "WebSocket receive error");
                        break;
                    }
                }
            }
        }
    }

    let _ = sender.close().await;
    state.sessions.disconnect(&session_id, conn_id);
    tracing::info!(session_id = %session_id, conn_id = conn_id, "WebSocket disconnected");
}
