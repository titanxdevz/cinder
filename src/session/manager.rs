use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::protocol::{
    FrameStats, LoadException, OutgoingMessage, PlayerEvent, PlayerResponse, SessionResponse,
    Severity, StatsResponse, Track, TrackEndReason, UpdatePlayerRequest, UpdateSessionRequest,
};

use super::player::Player;

const WS_CHANNEL_CAPACITY: usize = 256;
const MAX_QUEUED_EVENTS: usize = 1024;
static IDS: AtomicU64 = AtomicU64::new(1);
fn serial() -> u64 {
    IDS.fetch_add(1, Ordering::Relaxed)
}
#[derive(Debug, Clone, Copy)]
pub enum PlaybackEnd {
    Finished,
    Failed(&'static str),
    Stuck(u64),
}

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
        if self.tx.is_none() && !self.resuming {
            return;
        }
        if !self.event_queue.is_empty() {
            self.event_queue.retain(|old|!matches!((old,&msg),
                (OutgoingMessage::Stats(_),OutgoingMessage::Stats(_))) &&
                !matches!((old,&msg),(OutgoingMessage::PlayerUpdate{guild_id:a,..},OutgoingMessage::PlayerUpdate{guild_id:b,..}) if a==b));
        }
        if self.event_queue.len() >= MAX_QUEUED_EVENTS {
            if let Some(i) = self
                .event_queue
                .iter()
                .position(|m| !matches!(m, OutgoingMessage::Event(_)))
            {
                self.event_queue.remove(i);
            } else if matches!(msg, OutgoingMessage::Event(_)) {
                tracing::error!("session lifecycle backlog exhausted; forcing resync");
                self.tx = None;
                self.resuming = false;
                self.event_queue.clear();
                return;
            } else {
                return;
            }
        }
        self.event_queue.push_back(msg);
        self.flush_queued_events();
    }
    fn flush_queued_events(&mut self) {
        let Some(tx) = &self.tx else { return };
        while let Some(msg) = self.event_queue.pop_front() {
            if let Err(err) = tx.try_send(msg) {
                self.event_queue.push_front(err.into_inner());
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
    sent: AtomicU64,
    missed: AtomicU64,
    late: AtomicU64,
    udp_errors: AtomicU64,
}

impl SessionManager {
    pub fn new(default_timeout_secs: u64, max_players_per_session: usize) -> Self {
        Self {
            sessions: DashMap::new(),
            default_timeout_secs,
            max_players_per_session,
            next_conn_id: AtomicU64::new(1),
            sent: AtomicU64::new(0),
            missed: AtomicU64::new(0),
            late: AtomicU64::new(0),
            udp_errors: AtomicU64::new(0),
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
                    let _ = session
                        .tx
                        .as_ref()
                        .unwrap()
                        .try_send(OutgoingMessage::Ready {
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
            self.sessions.remove_if(session_id, |_, s| {
                s.conn_id == conn_id && !s.connected && !s.resuming
            });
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

        expired
            .into_iter()
            .filter(|id| self.sessions.remove_if(id, |_, s| s.is_expired()).is_some())
            .count()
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

    pub fn session_user_id(&self, session_id: &str) -> Option<String> {
        self.sessions.get(session_id).map(|s| s.user_id.clone())
    }

    pub fn upsert_and_update_player(
        &self,
        session_id: &str,
        guild_id: &str,
        req: &UpdatePlayerRequest,
        no_replace: bool,
        resolved_track: Option<Option<Track>>,
    ) -> Result<PlayerResponse, SessionError> {
        self.update_with_playback(session_id, guild_id, req, no_replace, resolved_track)
            .map(|(player, _)| player)
    }

    /// Decide whether to restart audio under the same lock as noReplace.
    pub(crate) fn update_with_playback(
        &self,
        session_id: &str,
        guild_id: &str,
        req: &UpdatePlayerRequest,
        no_replace: bool,
        resolved_track: Option<Option<Track>>,
    ) -> Result<(PlayerResponse, bool), SessionError> {
        let mut session = self
            .sessions
            .get_mut(session_id)
            .ok_or(SessionError::SessionNotFound)?;

        if !session.players.contains_key(guild_id)
            && session.players.len() >= self.max_players_per_session
        {
            return Err(SessionError::MaxPlayersExceeded);
        }

        let (resp, events, restart) = {
            let player = session
                .players
                .entry(guild_id.to_string())
                .or_insert_with(|| Player::new(guild_id.to_string()));
            let restart = match &resolved_track {
                Some(Some(_)) => !no_replace || player.track.is_none(),
                Some(None) => false,
                None => req.position.is_some() && player.track.is_some(),
            };
            if restart
                || matches!(resolved_track, Some(None))
                || req.voice.as_ref().is_some_and(|v| v != &player.voice)
            {
                player.generation = serial();
                player.sending = false;
            }
            let outcome = player.apply_update(req, no_replace, resolved_track);
            (player.to_response(), outcome.events, restart)
        };

        for ev in events {
            session.enqueue_or_send(ev);
        }

        Ok((resp, restart))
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

    pub fn bind_worker(&self, sid: &str, gid: &str) -> u64 {
        let id = serial();
        if let Some(mut s) = self.sessions.get_mut(sid) {
            if let Some(p) = s.players.get_mut(gid) {
                p.worker_id = id;
                p.connected = false;
                p.sending = false;
                p.ping = -1;
            }
        }
        id
    }
    pub fn generation(&self, sid: &str, gid: &str) -> Option<u64> {
        Some(self.sessions.get(sid)?.players.get(gid)?.generation)
    }
    pub fn tick_players(&self) {
        for mut s in self.sessions.iter_mut() {
            s.flush_queued_events();
            if !s.connected {
                continue;
            }
            let mut events = Vec::new();
            for p in s.players.values_mut() {
                if p.track.is_some() && p.last_updated.elapsed() >= Duration::from_secs(5) {
                    p.last_updated = Instant::now();
                    events.push(OutgoingMessage::PlayerUpdate {
                        guild_id: p.guild_id.clone(),
                        state: p.to_state(),
                    });
                }
            }
            for e in events {
                s.enqueue_or_send(e)
            }
        }
    }
    pub fn record_gap(&self, interval: Duration) {
        if interval >= Duration::from_millis(40) {
            self.late.fetch_add(1, Ordering::Relaxed);
        }
    }
    pub fn send_error(&self) {
        self.udp_errors.fetch_add(1, Ordering::Relaxed);
    }
    pub fn transport_metrics(&self) -> String {
        format!(
            "cinder_audio_gaps_40ms_total {}\ncinder_audio_udp_errors_total {}\n",
            self.late.load(Ordering::Relaxed),
            self.udp_errors.load(Ordering::Relaxed)
        )
    }
    pub fn frame_stats(&self) -> FrameStats {
        let missed = self.missed.swap(0, Ordering::Relaxed) as i64;
        FrameStats {
            sent: self.sent.swap(0, Ordering::Relaxed) as i64,
            nulled: missed,
            deficit: missed,
        }
    }
}

#[derive(Clone)]
pub struct Feedback {
    pub sessions: std::sync::Arc<SessionManager>,
    pub sid: String,
    pub gid: String,
    pub worker: u64,
    pub generation: u64,
}
impl Feedback {
    fn update(&self, track: bool, f: impl FnOnce(&mut Player, &mut Vec<OutgoingMessage>)) -> bool {
        let Some(mut session) = self.sessions.sessions.get_mut(&self.sid) else {
            return false;
        };
        let Some(p) = session.players.get_mut(&self.gid) else {
            return false;
        };
        if p.worker_id != self.worker
            || (track && (p.generation != self.generation || p.track.is_none()))
        {
            return false;
        }
        let mut events = Vec::new();
        f(p, &mut events);
        for e in events {
            session.enqueue_or_send(e)
        }
        true
    }
    fn state(p: &Player) -> OutgoingMessage {
        OutgoingMessage::PlayerUpdate {
            guild_id: p.guild_id.clone(),
            state: p.to_state(),
        }
    }
    pub fn ready(&self) {
        self.update(false, |p, e| {
            p.connected = true;
            e.push(Self::state(p))
        });
    }
    pub fn ping(&self, ms: i64) {
        self.update(false, |p, _| p.ping = ms);
    }
    pub fn closed(&self, code: u16, reason: String, remote: bool) {
        self.update(false, |p, e| {
            p.connected = false;
            p.sending = false;
            p.ping = -1;
            e.push(Self::state(p));
            e.push(OutgoingMessage::Event(PlayerEvent::WebSocketClosedEvent {
                guild_id: p.guild_id.clone(),
                code,
                reason,
                by_remote: remote,
            }));
        });
    }
    pub fn position(&self) -> Option<(u64, Option<u64>)> {
        let s = self.sessions.sessions.get(&self.sid)?;
        let p = s.players.get(&self.gid)?;
        (p.worker_id == self.worker && p.generation == self.generation && p.track.is_some())
            .then_some((p.position, p.end_time))
    }
    pub fn sent(&self) {
        self.sessions.sent.fetch_add(1, Ordering::Relaxed);
        self.update(true, |p, e| {
            p.position = p.position.saturating_add(20);
            let resumed = !p.sending;
            p.sending = true;
            if !p.started {
                p.started = true;
                e.push(OutgoingMessage::Event(PlayerEvent::TrackStartEvent {
                    guild_id: p.guild_id.clone(),
                    track: p.track.clone().unwrap(),
                }));
            }
            if resumed {
                e.push(Self::state(p))
            }
        });
    }
    pub fn missed(&self) {
        self.sessions.missed.fetch_add(1, Ordering::Relaxed);
    }
    pub fn buffering(&self) {
        self.update(true, |p, e| {
            if p.sending {
                p.sending = false;
                e.push(Self::state(p))
            }
        });
    }
    pub(crate) fn advance(&mut self, next: Track) -> bool {
        let generation = serial();
        let advanced = self.update(true, |p, e| {
            let previous = p.track.replace(next).unwrap();
            p.position = 0;
            p.started = false;
            p.sending = false;
            p.generation = generation;
            p.end_time = None;
            p.last_updated = Instant::now();
            e.push(OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                guild_id: p.guild_id.clone(),
                track: previous,
                reason: TrackEndReason::Finished,
            }));
        });
        if advanced {
            self.generation = generation;
        }
        advanced
    }

    pub fn finish(&self, reason: PlaybackEnd) {
        self.update(true, |p, e| {
            let guild_id = p.guild_id.clone();
            let track = p.track.take().unwrap();
            p.started = false;
            p.sending = false;
            p.position = 0;
            p.end_time = None;
            let end = match reason {
                PlaybackEnd::Finished => Some(TrackEndReason::Finished),
                PlaybackEnd::Failed(message) => {
                    e.push(OutgoingMessage::Event(PlayerEvent::TrackExceptionEvent {
                        guild_id: guild_id.clone(),
                        track: track.clone(),
                        exception: LoadException {
                            message: Some(message.into()),
                            severity: Severity::Common,
                            cause: "AudioPlayback".into(),
                            cause_stack_trace: None,
                        },
                    }));
                    Some(TrackEndReason::LoadFailed)
                }
                PlaybackEnd::Stuck(threshold_ms) => {
                    // lavalink-client advances the queue on Stuck itself.
                    e.push(OutgoingMessage::Event(PlayerEvent::TrackStuckEvent {
                        guild_id: guild_id.clone(),
                        track: track.clone(),
                        threshold_ms,
                    }));
                    None
                }
            };
            if let Some(reason) = end {
                e.push(OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                    guild_id,
                    track,
                    reason,
                }));
            }
            e.push(Self::state(p))
        });
    }
}

impl SessionManager {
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
    use crate::protocol::{PlayerEvent, TrackInfo};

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
    fn queued_transition_rejects_stale_generation() {
        let mgr = std::sync::Arc::new(SessionManager::new(60, 10));
        let (sid, _, _, _rx) = mgr.create_or_resume("user".into(), None, None);
        mgr.upsert_and_update_player(
            &sid,
            "g",
            &Default::default(),
            false,
            Some(Some(sample_track(5000, false))),
        )
        .unwrap();
        let mut fb = Feedback {
            sessions: mgr.clone(),
            sid: sid.clone(),
            gid: "g".into(),
            worker: mgr.bind_worker(&sid, "g"),
            generation: mgr.generation(&sid, "g").unwrap(),
        };
        fb.sent();
        let mut stale = fb.clone();
        assert!(fb.advance(sample_track(6000, false)));
        assert!(!stale.advance(sample_track(1000, false)));
        assert_eq!(fb.position(), Some((0, None)));
        assert_eq!(
            mgr.get_player(&sid, "g")
                .unwrap()
                .track
                .unwrap()
                .info
                .length,
            6000
        );
    }
    #[test]
    fn late_voice_join_restores_paused_track_and_position() {
        use crate::voice::worker::VoiceCommand;
        let mgr = SessionManager::new(60, 10);
        let (sid, _, _, _rx) = mgr.create_or_resume("user".into(), None, None);
        let play = UpdatePlayerRequest {
            paused: Some(true),
            position: Some(1234),
            ..Default::default()
        };
        mgr.upsert_and_update_player(
            &sid,
            "guild",
            &play,
            false,
            Some(Some(sample_track(5000, false))),
        )
        .unwrap();
        let join = UpdatePlayerRequest {
            voice: Some(crate::protocol::VoiceState {
                token: "test".into(),
                endpoint: "example.invalid".into(),
                session_id: "session".into(),
                channel_id: Some("42".into()),
            }),
            ..Default::default()
        };
        let (player, restart) = mgr
            .update_with_playback(&sid, "guild", &join, false, None)
            .unwrap();
        assert!(!restart);
        let http = reqwest::Client::new();
        assert!(matches!(
            VoiceCommand::for_update(&http, &player, true, false, None),
            Some(VoiceCommand::Play {
                paused: true,
                start_ms: 1234,
                ..
            })
        ));
        assert!(VoiceCommand::for_update(&http, &player, restart, false, None).is_none());
    }

    #[test]
    fn no_replace_preserves_audio_but_seek_restarts_it() {
        let mgr = SessionManager::new(60, 10);
        let (sid, _, _, _rx) = mgr.create_or_resume("user".into(), None, None);
        let req = UpdatePlayerRequest::default();
        for expected in [true, false] {
            let track = Some(Some(sample_track(5000, false)));
            let (_, restart) = mgr
                .update_with_playback(&sid, "guild", &req, true, track)
                .unwrap();
            assert_eq!(restart, expected);
        }
        let seek = UpdatePlayerRequest {
            position: Some(700),
            ..Default::default()
        };
        let (_, restart) = mgr
            .update_with_playback(&sid, "guild", &seek, false, None)
            .unwrap();
        assert!(restart);
    }

    #[test]
    fn displaced_socket_disconnect_does_not_clobber_resumed_session() {
        let mgr = SessionManager::new(60, 10);
        let (sid, conn1, resumed1, mut rx1) = mgr.create_or_resume("user-1".into(), None, None);
        assert!(!resumed1);
        assert!(matches!(
            rx1.try_recv(),
            Ok(OutgoingMessage::Ready { resumed: false, .. })
        ));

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
        assert!(matches!(
            rx2.try_recv(),
            Ok(OutgoingMessage::Ready { resumed: true, .. })
        ));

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

    #[test]
    fn full_channel_replays_terminal_event_after_capacity_returns() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut s = Session::new("s".into(), "u".into(), None, 30, 1, tx);
        let event = OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
            guild_id: "g".into(),
            track: sample_track(100, false),
            reason: TrackEndReason::Finished,
        });
        s.enqueue_or_send(event.clone());
        s.enqueue_or_send(event.clone());
        assert_eq!(s.event_queue.len(), 1);
        assert_eq!(rx.try_recv().unwrap(), event);
        s.flush_queued_events();
        assert_eq!(rx.try_recv().unwrap(), event);
        assert!(s.event_queue.is_empty());
    }
    #[test]
    fn repeated_lifecycle_cleanup() {
        let mgr = SessionManager::new(60, 10);
        for _ in 0..1000 {
            let (id, conn, _, _rx) = mgr.create_or_resume("u".into(), None, None);
            mgr.upsert_and_update_player(
                &id,
                "g",
                &Default::default(),
                false,
                Some(Some(sample_track(100, false))),
            )
            .unwrap();
            mgr.destroy_player(&id, "g").unwrap();
            mgr.disconnect(&id, conn);
        }
        assert_eq!(mgr.counts(), (0, 0, 0));
    }

    #[tokio::test]
    async fn sent_frames_own_clock_and_completion() {
        let mgr = std::sync::Arc::new(SessionManager::new(60, 10));
        let (sid, _, _, mut rx) = mgr.create_or_resume("user".into(), None, None);
        let play = || {
            mgr.upsert_and_update_player(
                &sid,
                "g",
                &Default::default(),
                false,
                Some(Some(sample_track(20, false))),
            )
            .unwrap()
        };
        play();
        let fb = Feedback {
            sessions: mgr.clone(),
            sid: sid.clone(),
            gid: "g".into(),
            worker: mgr.bind_worker(&sid, "g"),
            generation: mgr.generation(&sid, "g").unwrap(),
        };
        fb.ready();
        tokio::time::sleep(Duration::from_millis(30)).await;
        mgr.tick_players();
        assert_eq!(fb.position(), Some((0, None)));
        assert_eq!(mgr.counts().2, 0);
        fb.sent();
        assert_eq!(fb.position(), Some((20, None)));
        assert_eq!(mgr.counts().2, 1);
        fb.finish(PlaybackEnd::Finished);
        fb.finish(PlaybackEnd::Finished);
        assert_eq!(fb.position(), None);
        let mut ends = 0;
        while let Ok(e) = rx.try_recv() {
            if matches!(e, OutgoingMessage::Event(PlayerEvent::TrackEndEvent { .. })) {
                ends += 1
            }
        }
        assert_eq!(ends, 1);
        play();
        fb.sent();
        fb.finish(PlaybackEnd::Failed("stale"));
        assert!(mgr.get_player(&sid, "g").unwrap().track.is_some());
        assert_eq!(mgr.get_player(&sid, "g").unwrap().state.position, 0);
    }
}
