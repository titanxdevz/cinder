use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::protocol::{
    OutgoingMessage, PlayerResponse, SessionResponse, StatsResponse, Track, UpdatePlayerRequest,
    UpdateSessionRequest,
};

use super::player::Player;

const WS_CHANNEL_CAPACITY: usize = 256;
const MAX_QUEUED_EVENTS: usize = 128;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("Session not found")]
    SessionNotFound,
    #[error("Maximum players per session exceeded")]
    MaxPlayersExceeded,
}

#[derive(Debug)]
pub struct Session {
    pub id: String,
    pub user_id: String,
    pub client_name: Option<String>,
    pub resuming: bool,
    pub timeout_secs: u64,
    pub connected: bool,
    pub conn_id: u64,
    pub disconnected_at: Option<Instant>,
    pub players: HashMap<String, Player>,
    tx: Option<mpsc::Sender<OutgoingMessage>>,
    event_queue: VecDeque<OutgoingMessage>,
}

impl Session {
    fn new(
        id: String,
        user_id: String,
        client_name: Option<String>,
        default_timeout_secs: u64,
        conn_id: u64,
        tx: mpsc::Sender<OutgoingMessage>,
    ) -> Self {
        Self {
            id,
            user_id,
            client_name,
            resuming: false,
            timeout_secs: default_timeout_secs,
            connected: true,
            conn_id,
            disconnected_at: None,
            players: HashMap::new(),
            tx: Some(tx),
            event_queue: VecDeque::new(),
        }
    }

    fn is_expired(&self) -> bool {
        if self.connected {
            return false;
        }
        if !self.resuming {
            return true;
        }
        match self.disconnected_at {
            Some(at) => at.elapsed() >= Duration::from_secs(self.timeout_secs),
            None => false,
        }
    }

    fn enqueue_or_send(&mut self, msg: OutgoingMessage) {
        if let Some(ref tx) = self.tx {
            match tx.try_send(msg) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!(session_id = %self.id, "WS outbound queue full; dropping message");
                }
                Err(mpsc::error::TrySendError::Closed(msg)) => {
                    self.tx = None;
                    if self.resuming {
                        self.push_event_queue(msg);
                    }
                }
            }
        } else if self.resuming {
            self.push_event_queue(msg);
        }
    }

    fn push_event_queue(&mut self, msg: OutgoingMessage) {
        if self.event_queue.len() >= MAX_QUEUED_EVENTS {
            self.event_queue.pop_front();
        }
        self.event_queue.push_back(msg);
    }

    fn flush_queued_events(&mut self) {
        let Some(ref tx) = self.tx else {
            return;
        };
        while let Some(msg) = self.event_queue.pop_front() {
            if tx.try_send(msg).is_err() {
                break;
            }
        }
    }

    fn to_response(&self) -> SessionResponse {
        SessionResponse {
            resuming: self.resuming,
            timeout: self.timeout_secs,
        }
    }
}

#[derive(Debug)]
pub struct SessionManager {
    sessions: DashMap<String, Session>,
    default_timeout_secs: u64,
    max_players_per_session: usize,
    next_conn_id: AtomicU64,
}

impl SessionManager {
    pub fn new(default_timeout_secs: u64, max_players_per_session: usize) -> Self {
        Self {
            sessions: DashMap::new(),
            default_timeout_secs,
            max_players_per_session,
            next_conn_id: AtomicU64::new(1),
        }
    }

    /// Creates a new session or resumes an existing one when `resume_id` matches a
    /// resumable, unexpired session belonging to the same `user_id`.
    ///
    /// Returns `(session_id, conn_id, resumed, receiver)`.
    pub fn create_or_resume(
        &self,
        user_id: String,
        client_name: Option<String>,
        resume_id: Option<String>,
    ) -> (String, u64, bool, mpsc::Receiver<OutgoingMessage>) {
        let (tx, rx) = mpsc::channel(WS_CHANNEL_CAPACITY);
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);

        if let Some(id) = resume_id {
            if let Some(mut session) = self.sessions.get_mut(&id) {
                if session.resuming && !session.is_expired() && session.user_id == user_id {
                    session.connected = true;
                    session.conn_id = conn_id;
                    session.disconnected_at = None;
                    if client_name.is_some() {
                        session.client_name = client_name;
                    }
                    session.tx = Some(tx);
                    // Send Ready first before flushing buffered events.
                    let _ = session.tx.as_ref().unwrap().try_send(OutgoingMessage::Ready {
                        resumed: true,
                        session_id: id.clone(),
                    });
                    session.flush_queued_events();
                    tracing::info!(session_id = %id, conn_id = conn_id, user_id = %user_id, "Resumed session");
                    return (id, conn_id, true, rx);
                }
            }
        }

        let id = Uuid::new_v4().to_string();
        let _ = tx.try_send(OutgoingMessage::Ready {
            resumed: false,
            session_id: id.clone(),
        });
        let session = Session::new(
            id.clone(),
            user_id.clone(),
            client_name,
            self.default_timeout_secs,
            conn_id,
            tx,
        );
        self.sessions.insert(id.clone(), session);
        tracing::info!(session_id = %id, conn_id = conn_id, user_id = %user_id, "Created session");
        (id, conn_id, false, rx)
    }

    /// Marks a session as disconnected only if `conn_id` matches the currently active
    /// WebSocket connection, preventing displaced sockets from clearing a resumed sender.
    /// Non-resuming sessions are removed immediately; resuming sessions remain until
    /// `timeout_secs` elapses.
    pub fn disconnect(&self, session_id: &str, conn_id: u64) {
        let remove_now = if let Some(mut session) = self.sessions.get_mut(session_id) {
            if session.conn_id != conn_id {
                tracing::debug!(
                    session_id = %session_id,
                    stale_conn_id = conn_id,
                    active_conn_id = session.conn_id,
                    "Ignoring disconnect from displaced WebSocket"
                );
                return;
            }
            session.connected = false;
            session.tx = None;
            session.disconnected_at = Some(Instant::now());
            !session.resuming
        } else {
            return;
        };

        if remove_now {
            self.sessions.remove(session_id);
            tracing::info!(session_id = %session_id, "Removed non-resuming session on disconnect");
        } else {
            tracing::info!(session_id = %session_id, "Session disconnected; keeping for resume window");
        }
    }

    /// Removes expired disconnected sessions and returns how many were dropped.
    pub fn sweep_expired(&self) -> usize {
        let expired: Vec<String> = self
            .sessions
            .iter()
            .filter(|entry| entry.value().is_expired())
            .map(|entry| entry.key().clone())
            .collect();

        let count = expired.len();
        for id in expired {
            self.sessions.remove(&id);
            tracing::info!(session_id = %id, "Expired disconnected session");
        }
        count
    }

    pub fn update_session(
        &self,
        session_id: &str,
        req: UpdateSessionRequest,
    ) -> Option<SessionResponse> {
        let mut session = self.sessions.get_mut(session_id)?;
        if let Some(resuming) = req.resuming {
            session.resuming = resuming;
        }
        if let Some(timeout) = req.timeout {
            session.timeout_secs = timeout;
        }
        Some(session.to_response())
    }

    pub fn list_players(&self, session_id: &str) -> Option<Vec<PlayerResponse>> {
        let session = self.sessions.get(session_id)?;
        Some(session.players.values().map(Player::to_response).collect())
    }

    pub fn get_player(&self, session_id: &str, guild_id: &str) -> Option<PlayerResponse> {
        let session = self.sessions.get(session_id)?;
        session.players.get(guild_id).map(Player::to_response)
    }

    pub fn has_session(&self, session_id: &str) -> bool {
        self.sessions.contains_key(session_id)
    }

    pub fn upsert_and_update_player(
        &self,
        session_id: &str,
        guild_id: &str,
        req: &UpdatePlayerRequest,
        no_replace: bool,
        resolved_track: Option<Option<Track>>,
    ) -> Result<PlayerResponse, SessionError> {
        let mut session = self
            .sessions
            .get_mut(session_id)
            .ok_or(SessionError::SessionNotFound)?;

        if !session.players.contains_key(guild_id)
            && session.players.len() >= self.max_players_per_session
        {
            return Err(SessionError::MaxPlayersExceeded);
        }

        let (resp, events) = {
            let player = session
                .players
                .entry(guild_id.to_string())
                .or_insert_with(|| Player::new(guild_id.to_string()));
            let outcome = player.apply_update(req, no_replace, resolved_track);
            (player.to_response(), outcome.events)
        };

        for ev in events {
            session.enqueue_or_send(ev);
        }

        Ok(resp)
    }

    pub fn destroy_player(&self, session_id: &str, guild_id: &str) -> Result<bool, SessionError> {
        let mut session = self
            .sessions
            .get_mut(session_id)
            .ok_or(SessionError::SessionNotFound)?;

        if let Some(mut player) = session.players.remove(guild_id) {
            if let Some(ev) = player.take_destroyed_event() {
                session.enqueue_or_send(ev);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn broadcast_stats(&self, stats: &StatsResponse) {
        for mut entry in self.sessions.iter_mut() {
            let session = entry.value_mut();
            if session.connected {
                session.enqueue_or_send(OutgoingMessage::Stats(stats.clone()));
            }
        }
    }

    /// Advances track completion checks across all sessions and emits
    /// `TrackEndEvent { reason: Finished }` + `PlayerUpdate` for finished tracks.
    pub fn tick_players(&self) -> usize {
        let mut finished = 0usize;
        for mut entry in self.sessions.iter_mut() {
            let session = entry.value_mut();
            let mut events = Vec::new();
            for player in session.players.values_mut() {
                if let Some(ev) = player.check_finished() {
                    finished += 1;
                    events.extend(ev);
                }
            }
            for ev in events {
                session.enqueue_or_send(ev);
            }
        }
        finished
    }

    /// Returns `(sessions, players, playing_players)`.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut sessions = 0usize;
        let mut players = 0usize;
        let mut playing = 0usize;

        for entry in self.sessions.iter() {
            sessions += 1;
            let s = entry.value();
            players += s.players.len();
            playing += s.players.values().filter(|p| p.is_playing()).count();
        }

        (sessions, players, playing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{PlayerEvent, TrackEndReason, TrackInfo};

    fn sample_track(length_ms: u64, is_stream: bool) -> Track {
        Track {
            encoded: "AAAA".into(),
            info: TrackInfo {
                identifier: "id-1".into(),
                is_seekable: !is_stream,
                author: "Artist".into(),
                length: length_ms,
                is_stream,
                position: 0,
                title: "Song".into(),
                uri: None,
                artwork_url: None,
                isrc: None,
                source_name: "http".into(),
            },
            plugin_info: serde_json::Map::new(),
            user_data: serde_json::Map::new(),
        }
    }

    #[test]
    fn displaced_socket_disconnect_does_not_clobber_resumed_session() {
        let mgr = SessionManager::new(60, 10);
        let (sid, conn1, resumed1, mut rx1) =
            mgr.create_or_resume("user-1".into(), None, None);
        assert!(!resumed1);
        assert!(matches!(rx1.try_recv(), Ok(OutgoingMessage::Ready { resumed: false, .. })));

        mgr.update_session(
            &sid,
            UpdateSessionRequest {
                resuming: Some(true),
                timeout: Some(60),
            },
        )
        .unwrap();

        // Resume while conn1 is still open; conn1 is displaced.
        let (sid2, conn2, resumed2, mut rx2) =
            mgr.create_or_resume("user-1".into(), None, Some(sid.clone()));
        assert_eq!(sid, sid2);
        assert!(resumed2);
        assert_ne!(conn1, conn2);
        assert!(matches!(rx2.try_recv(), Ok(OutgoingMessage::Ready { resumed: true, .. })));

        // Old socket exits and calls disconnect with stale conn1.
        mgr.disconnect(&sid, conn1);

        // Session must remain connected with active conn2 sender intact.
        mgr.broadcast_stats(&StatsResponse {
            players: 0,
            playing_players: 0,
            uptime: 1,
            memory: crate::protocol::MemoryStats {
                free: 1,
                used: 1,
                allocated: 1,
                reservable: 1,
            },
            cpu: crate::protocol::CpuStats {
                cores: 1,
                system_load: 0.0,
                lavalink_load: 0.0,
            },
            frame_stats: None,
        });
        assert!(matches!(rx2.try_recv(), Ok(OutgoingMessage::Stats(_))));

        // Active socket disconnecting with conn2 marks disconnected (kept for resume window).
        mgr.disconnect(&sid, conn2);
        assert!(mgr.has_session(&sid));
    }

    #[tokio::test]
    async fn tick_players_emits_track_end_finished() {
        let mgr = SessionManager::new(60, 10);
        let (sid, _conn, _resumed, mut rx) =
            mgr.create_or_resume("user-2".into(), None, None);
        let _ = rx.try_recv(); // Ready

        let req = UpdatePlayerRequest::default();
        mgr.upsert_and_update_player(&sid, "guild-1", &req, false, Some(Some(sample_track(20, false))))
            .unwrap();
        let _ = rx.try_recv(); // TrackStartEvent
        let _ = rx.try_recv(); // PlayerUpdate

        tokio::time::sleep(Duration::from_millis(35)).await;
        let finished = mgr.tick_players();
        assert_eq!(finished, 1);

        let ev = rx.try_recv().expect("expected TrackEndEvent");
        assert!(matches!(
            ev,
            OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                reason: TrackEndReason::Finished,
                ..
            })
        ));
        let upd = rx.try_recv().expect("expected PlayerUpdate");
        assert!(matches!(upd, OutgoingMessage::PlayerUpdate { .. }));
        assert!(mgr.get_player(&sid, "guild-1").unwrap().track.is_none());
    }
}
