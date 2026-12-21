use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::protocol::{
    Filters, OutgoingMessage, PlayerEvent, PlayerResponse, PlayerState, Track, TrackEndReason,
    UpdatePlayerRequest, VoiceState,
};

/// Result of applying an `UpdatePlayerRequest` to a `Player`.
#[derive(Debug, Default)]
pub struct UpdateOutcome {
    pub events: Vec<OutgoingMessage>,
}

/// In-memory state for a single guild audio player inside a session.
#[derive(Debug, Clone)]
pub struct Player {
    pub guild_id: String,
    pub track: Option<Track>,
    pub volume: u16,
    pub paused: bool,
    pub filters: Filters,
    pub voice: VoiceState,
    pub position: u64,
    pub end_time: Option<u64>,
    pub last_updated: Instant,
    pub connected: bool,
    pub ping: i64,
    #[allow(dead_code)]
    pub active_preset: Option<String>,
    #[allow(dead_code)]
    pub source_circuit_note: Option<String>,
}

impl Player {
    pub fn new(guild_id: String) -> Self {
        Self {
            guild_id,
            track: None,
            volume: 100,
            paused: false,
            filters: Filters::default(),
            voice: VoiceState::default(),
            position: 0,
            end_time: None,
            last_updated: Instant::now(),
            connected: false,
            ping: -1,
            active_preset: None,
            source_circuit_note: None,
        }
    }

    #[allow(dead_code)]
    pub fn set_active_preset(&mut self, preset: Option<String>) {
        self.active_preset = preset;
    }

    #[allow(dead_code)]
    pub fn set_source_circuit_note(&mut self, note: Option<String>) {
        self.source_circuit_note = note;
    }

    pub fn is_playing(&self) -> bool {
        self.track.is_some() && !self.paused
    }

    /// Computes the live playback position in milliseconds.
    pub fn current_position(&self) -> u64 {
        let Some(ref track) = self.track else {
            return 0;
        };
        if self.paused {
            return self.position;
        }
        let elapsed_ms = self.last_updated.elapsed().as_millis() as u64;
        let pos = self.position.saturating_add(elapsed_ms);

        let limit = match (self.end_time, track.info.is_stream, track.info.length) {
            (Some(end), _, _) => Some(end),
            (None, false, len) if len > 0 => Some(len),
            _ => None,
        };

        match limit {
            Some(max) => pos.min(max),
            None => pos,
        }
    }

    pub fn to_state(&self) -> PlayerState {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        PlayerState {
            time: now_ms,
            position: self.current_position(),
            connected: self.connected,
            ping: self.ping,
        }
    }

    pub fn to_response(&self) -> PlayerResponse {
        PlayerResponse {
            guild_id: self.guild_id.clone(),
            track: self.track.clone(),
            volume: self.volume,
            paused: self.paused,
            state: self.to_state(),
            voice: self.voice.clone(),
            filters: self.filters.clone(),
        }
    }

    /// Applies a PATCH update to this player.
    ///
    /// `resolved_track`:
    /// - `None`: track field not requested (leave current track untouched)
    /// - `Some(None)`: explicitly stop/clear current track
    /// - `Some(Some(track))`: replace current track (unless `no_replace && self.track.is_some()`)
    pub fn apply_update(
        &mut self,
        req: &UpdatePlayerRequest,
        no_replace: bool,
        resolved_track: Option<Option<Track>>,
    ) -> UpdateOutcome {
        let mut outcome = UpdateOutcome::default();

        // Snapshot current position before mutating timing/paused/track.
        let prev_pos = self.current_position();
        self.position = prev_pos;
        self.last_updated = Instant::now();

        if let Some(track_action) = resolved_track {
            match track_action {
                None => {
                    if let Some(old) = self.track.take() {
                        outcome
                            .events
                            .push(OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                                guild_id: self.guild_id.clone(),
                                track: old,
                                reason: TrackEndReason::Stopped,
                            }));
                    }
                    self.position = 0;
                    self.end_time = None;
                }
                Some(new_track) => {
                    if no_replace && self.track.is_some() {
                        // Do not replace currently playing track.
                    } else {
                        if let Some(old) = self.track.replace(new_track.clone()) {
                            outcome
                                .events
                                .push(OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                                    guild_id: self.guild_id.clone(),
                                    track: old,
                                    reason: TrackEndReason::Replaced,
                                }));
                        }
                        self.position = req.position.unwrap_or(0);
                        self.end_time = req.end_time.flatten();
                        self.last_updated = Instant::now();
                        outcome
                            .events
                            .push(OutgoingMessage::Event(PlayerEvent::TrackStartEvent {
                                guild_id: self.guild_id.clone(),
                                track: new_track,
                            }));
                    }
                }
            }
        } else {
            if let Some(pos) = req.position {
                self.position = pos;
                self.last_updated = Instant::now();
            }
            if let Some(end_opt) = req.end_time {
                self.end_time = end_opt;
            }
        }

        if let Some(volume) = req.volume {
            self.volume = volume.min(1000);
        }

        if let Some(paused) = req.paused {
            self.paused = paused;
            self.last_updated = Instant::now();
        }

        if let Some(ref filters) = req.filters {
            self.filters = filters.clone();
        }

        if let Some(ref voice) = req.voice {
            self.voice = voice.clone();
            // Mark voice connected when token, endpoint, and session_id are present.
            self.connected = !voice.token.is_empty()
                && !voice.endpoint.is_empty()
                && !voice.session_id.is_empty();
        }

        outcome.events.push(OutgoingMessage::PlayerUpdate {
            guild_id: self.guild_id.clone(),
            state: self.to_state(),
        });

        outcome
    }

    /// Emits a `TrackEndEvent` if a track was active when destroying the player,
    /// and clears playback/preset state cleanly.
    pub fn take_destroyed_event(&mut self) -> Option<OutgoingMessage> {
        self.position = 0;
        self.end_time = None;
        self.paused = false;
        self.connected = false;
        self.active_preset = None;
        self.source_circuit_note = None;
        self.filters = Filters::default();
        self.track.take().map(|track| {
            OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                guild_id: self.guild_id.clone(),
                track,
                reason: TrackEndReason::Stopped,
            })
        })
    }

    /// Checks whether the current track has reached its `end_time` or `length`.
    /// If finished, clears the track and returns `TrackEndEvent(Finished)` + `PlayerUpdate`.
    pub fn check_finished(&mut self) -> Option<Vec<OutgoingMessage>> {
        let track = self.track.as_ref()?;
        if self.paused {
            return None;
        }

        let limit = match (self.end_time, track.info.is_stream, track.info.length) {
            (Some(end), _, _) => end,
            (None, false, len) if len > 0 => len,
            _ => return None,
        };

        let elapsed_ms = self.last_updated.elapsed().as_millis() as u64;
        let raw_pos = self.position.saturating_add(elapsed_ms);
        if raw_pos < limit {
            return None;
        }

        let finished_track = self.track.take()?;
        self.position = 0;
        self.end_time = None;
        self.last_updated = Instant::now();

        Some(vec![
            OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
                guild_id: self.guild_id.clone(),
                track: finished_track,
                reason: TrackEndReason::Finished,
            }),
            OutgoingMessage::PlayerUpdate {
                guild_id: self.guild_id.clone(),
                state: self.to_state(),
            },
        ])
    }
}
