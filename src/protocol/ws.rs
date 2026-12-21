use serde::{Deserialize, Serialize};

use crate::protocol::rest::{LoadException, PlayerState, StatsResponse, Track};

/// Outgoing Lavalink v4 WebSocket message envelope tagged by `op`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum OutgoingMessage {
    Ready {
        resumed: bool,
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    Stats(StatsResponse),
    PlayerUpdate {
        #[serde(rename = "guildId")]
        guild_id: String,
        state: PlayerState,
    },
    Event(PlayerEvent),
}

/// Lavalink v4 TrackEndEvent reason values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackEndReason {
    Finished,
    LoadFailed,
    Stopped,
    Replaced,
    Cleanup,
}

/// Outgoing Lavalink v4 WebSocket event payloads tagged by `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PlayerEvent {
    TrackStartEvent {
        #[serde(rename = "guildId")]
        guild_id: String,
        track: Track,
    },
    TrackEndEvent {
        #[serde(rename = "guildId")]
        guild_id: String,
        track: Track,
        reason: TrackEndReason,
    },
    TrackExceptionEvent {
        #[serde(rename = "guildId")]
        guild_id: String,
        track: Track,
        exception: LoadException,
    },
    TrackStuckEvent {
        #[serde(rename = "guildId")]
        guild_id: String,
        track: Track,
        #[serde(rename = "thresholdMs")]
        threshold_ms: u64,
    },
    WebSocketClosedEvent {
        #[serde(rename = "guildId")]
        guild_id: String,
        code: u16,
        reason: String,
        #[serde(rename = "byRemote")]
        by_remote: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::rest::{Severity, TrackInfo};
    use serde_json::Map;

    fn sample_track() -> Track {
        Track {
            encoded: "AAAA".into(),
            info: TrackInfo {
                identifier: "abc".into(),
                is_seekable: true,
                author: "Artist".into(),
                length: 1000,
                is_stream: false,
                position: 0,
                title: "Song".into(),
                uri: None,
                artwork_url: None,
                isrc: None,
                source_name: "http".into(),
            },
            plugin_info: Map::new(),
            user_data: Map::new(),
        }
    }

    #[test]
    fn ready_message_format() {
        let msg = OutgoingMessage::Ready {
            resumed: false,
            session_id: "sess-123".into(),
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["op"], "ready");
        assert_eq!(v["resumed"], false);
        assert_eq!(v["sessionId"], "sess-123");
    }

    #[test]
    fn player_update_format() {
        let msg = OutgoingMessage::PlayerUpdate {
            guild_id: "12345".into(),
            state: PlayerState {
                time: 1000,
                position: 500,
                connected: true,
                ping: 42,
            },
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert_eq!(v["op"], "playerUpdate");
        assert_eq!(v["guildId"], "12345");
        assert_eq!(v["state"]["ping"], 42);
    }

    #[test]
    fn event_formats() {
        let ev = OutgoingMessage::Event(PlayerEvent::TrackEndEvent {
            guild_id: "99".into(),
            track: sample_track(),
            reason: TrackEndReason::Finished,
        });
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["op"], "event");
        assert_eq!(v["type"], "TrackEndEvent");
        assert_eq!(v["guildId"], "99");
        assert_eq!(v["reason"], "finished");

        let exc = OutgoingMessage::Event(PlayerEvent::TrackExceptionEvent {
            guild_id: "99".into(),
            track: sample_track(),
            exception: LoadException {
                message: Some("boom".into()),
                severity: Severity::Fault,
                cause: "io".into(),
                cause_stack_trace: None,
            },
        });
        let ve = serde_json::to_value(&exc).unwrap();
        assert_eq!(ve["type"], "TrackExceptionEvent");
        assert_eq!(ve["exception"]["severity"], "fault");

        let ws_closed = OutgoingMessage::Event(PlayerEvent::WebSocketClosedEvent {
            guild_id: "99".into(),
            code: 4017,
            reason: "DAVE required".into(),
            by_remote: true,
        });
        let vw = serde_json::to_value(&ws_closed).unwrap();
        assert_eq!(vw["type"], "WebSocketClosedEvent");
        assert_eq!(vw["code"], 4017);
        assert_eq!(vw["byRemote"], true);
    }
}
