//! Discord Voice Gateway v8 JSON payload structs.

use serde::{Deserialize, Serialize};

pub const OP_IDENTIFY: u8 = 0;
pub const OP_SELECT_PROTOCOL: u8 = 1;
pub const OP_READY: u8 = 2;
pub const OP_HEARTBEAT: u8 = 3;
pub const OP_SESSION_DESCRIPTION: u8 = 4;
pub const OP_SPEAKING: u8 = 5;
pub const OP_HEARTBEAT_ACK: u8 = 6;
pub const OP_RESUME: u8 = 7;
pub const OP_HELLO: u8 = 8;
pub const OP_RESUMED: u8 = 9;
pub const OP_CLIENT_DISCONNECT: u8 = 13;

/// Generic envelope for Discord Voice Gateway v8 messages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoiceGatewayPayload<T> {
    pub op: u8,
    pub d: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
}

impl<T> VoiceGatewayPayload<T> {
    pub fn new(op: u8, d: T) -> Self {
        Self { op, d, seq: None }
    }
}

impl VoiceGatewayPayload<Identify> {
    pub fn identify(d: Identify) -> Self {
        Self::new(OP_IDENTIFY, d)
    }
}

impl VoiceGatewayPayload<SelectProtocol> {
    pub fn select_protocol(d: SelectProtocol) -> Self {
        Self::new(OP_SELECT_PROTOCOL, d)
    }
}

impl VoiceGatewayPayload<Heartbeat> {
    pub fn heartbeat(t: u64, seq_ack: Option<i64>) -> Self {
        Self::new(OP_HEARTBEAT, Heartbeat { t, seq_ack })
    }
}

impl VoiceGatewayPayload<Speaking> {
    pub fn speaking(speaking: u32, delay: u32, ssrc: u32) -> Self {
        Self::new(
            OP_SPEAKING,
            Speaking {
                speaking,
                delay,
                ssrc,
            },
        )
    }
}

impl VoiceGatewayPayload<Resume> {
    pub fn resume(d: Resume) -> Self {
        Self::new(OP_RESUME, d)
    }
}

/// Op 0 — Identify (client -> server).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identify {
    pub server_id: String,
    pub user_id: String,
    pub session_id: String,
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_dave_protocol_version: Option<u16>,
}

/// Op 1 — Select Protocol (client -> server).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectProtocol {
    pub protocol: String,
    pub data: SelectProtocolData,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SelectProtocolData {
    pub address: String,
    pub port: u16,
    pub mode: String,
}

/// Op 2 — Ready (server -> client).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ready {
    pub ssrc: u32,
    pub ip: String,
    pub port: u16,
    pub modes: Vec<String>,
}

/// Op 3 — Heartbeat (client -> server).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Heartbeat {
    pub t: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq_ack: Option<i64>,
}

/// Op 4 — Session Description (server -> client).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionDescription {
    pub mode: String,
    pub secret_key: Vec<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dave_protocol_version: Option<u16>,
}

impl SessionDescription {
    /// Returns the 32-byte transport secret key if its length matches `32`.
    pub fn secret_key_array(&self) -> Option<[u8; 32]> {
        self.secret_key.as_slice().try_into().ok()
    }
}

/// Op 5 — Speaking (bidirectional).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Speaking {
    pub speaking: u32,
    pub delay: u32,
    pub ssrc: u32,
}

/// Op 6 — Heartbeat ACK (server -> client).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatAck {
    pub t: u64,
}

/// Op 7 — Resume (client -> server).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Resume {
    pub server_id: String,
    pub session_id: String,
    pub token: String,
    pub seq_ack: i64,
}

/// Op 8 — Hello (server -> client).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hello {
    pub heartbeat_interval: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub v: Option<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_round_trip() {
        let msg = VoiceGatewayPayload::identify(Identify {
            server_id: "123456789".into(),
            user_id: "987654321".into(),
            session_id: "abc".into(),
            token: "tok".into(),
            max_dave_protocol_version: Some(0),
        });
        let json = serde_json::to_string(&msg).unwrap();
        let dec: VoiceGatewayPayload<Identify> = serde_json::from_str(&json).unwrap();
        assert_eq!(dec.op, OP_IDENTIFY);
        assert_eq!(dec, msg);
    }

    #[test]
    fn select_protocol_round_trip() {
        let msg = VoiceGatewayPayload::select_protocol(SelectProtocol {
            protocol: "udp".into(),
            data: SelectProtocolData {
                address: "203.0.113.10".into(),
                port: 50000,
                mode: "aead_xchacha20_poly1305_rtpsize".into(),
            },
        });
        let json = serde_json::to_string(&msg).unwrap();
        let dec: VoiceGatewayPayload<SelectProtocol> = serde_json::from_str(&json).unwrap();
        assert_eq!(dec.op, OP_SELECT_PROTOCOL);
        assert_eq!(dec, msg);
    }

    #[test]
    fn ready_deserialize() {
        let raw = r#"{"op":2,"d":{"ssrc":42,"ip":"162.159.130.233","port":50001,"modes":["aead_xchacha20_poly1305_rtpsize"]}}"#;
        let dec: VoiceGatewayPayload<Ready> = serde_json::from_str(raw).unwrap();
        assert_eq!(dec.op, OP_READY);
        assert_eq!(dec.d.ssrc, 42);
        assert_eq!(dec.d.port, 50001);
        assert_eq!(dec.d.modes.len(), 1);
    }

    #[test]
    fn heartbeat_and_ack_round_trip() {
        let hb = VoiceGatewayPayload::heartbeat(1_700_000_000_000, Some(3));
        let json = serde_json::to_string(&hb).unwrap();
        let dec: VoiceGatewayPayload<Heartbeat> = serde_json::from_str(&json).unwrap();
        assert_eq!(dec.op, OP_HEARTBEAT);
        assert_eq!(dec, hb);

        let ack_raw = r#"{"op":6,"d":{"t":1700000000000}}"#;
        let ack: VoiceGatewayPayload<HeartbeatAck> = serde_json::from_str(ack_raw).unwrap();
        assert_eq!(ack.op, OP_HEARTBEAT_ACK);
        assert_eq!(ack.d.t, 1_700_000_000_000);
    }

    #[test]
    fn session_description_deserialize_and_key() {
        let key = vec![1u8; 32];
        let raw = serde_json::json!({
            "op": 4,
            "d": {
                "mode": "aead_xchacha20_poly1305_rtpsize",
                "secret_key": key,
                "dave_protocol_version": 0
            }
        });
        let dec: VoiceGatewayPayload<SessionDescription> = serde_json::from_value(raw).unwrap();
        assert_eq!(dec.op, OP_SESSION_DESCRIPTION);
        assert_eq!(dec.d.secret_key_array(), Some([1u8; 32]));
        assert_eq!(dec.d.dave_protocol_version, Some(0));
    }

    #[test]
    fn speaking_resume_and_hello_round_trip() {
        let sp = VoiceGatewayPayload::speaking(1, 0, 77);
        let sp_dec: VoiceGatewayPayload<Speaking> =
            serde_json::from_str(&serde_json::to_string(&sp).unwrap()).unwrap();
        assert_eq!(sp_dec, sp);

        let res = VoiceGatewayPayload::resume(Resume {
            server_id: "1".into(),
            session_id: "s".into(),
            token: "t".into(),
            seq_ack: 12,
        });
        let res_dec: VoiceGatewayPayload<Resume> =
            serde_json::from_str(&serde_json::to_string(&res).unwrap()).unwrap();
        assert_eq!(res_dec, res);

        let hello_raw = r#"{"op":8,"d":{"heartbeat_interval":41250.0,"v":8}}"#;
        let hello: VoiceGatewayPayload<Hello> = serde_json::from_str(hello_raw).unwrap();
        assert_eq!(hello.op, OP_HELLO);
        assert!((hello.d.heartbeat_interval - 41250.0).abs() < f64::EPSILON);
        assert_eq!(hello.d.v, Some(8));
    }
}
