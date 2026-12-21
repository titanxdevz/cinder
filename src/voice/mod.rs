pub mod crypto;
pub mod dave;
pub mod gateway;
pub mod udp;
pub mod worker;

pub use crypto::{
    CryptoError, RtpHeader, VoiceCipher, AEAD_XCHACHA20_POLY1305_RTPSIZE, NONCE_SUFFIX_SIZE,
    RTP_HEADER_SIZE, RTP_PAYLOAD_TYPE_OPUS, RTP_VERSION, XCHACHA20_KEY_SIZE, XCHACHA20_NONCE_SIZE,
    XCHACHA20_TAG_SIZE,
};
pub use dave::{
    DaveConfig, DaveEpochState, DaveSession, DAVE_CLOSE_CODE_REQUIRED,
    DAVE_PROTOCOL_VERSION_DISABLED, DAVE_PROTOCOL_VERSION_V1,
};
pub use gateway::{
    Heartbeat, HeartbeatAck, Hello, Identify, Ready, Resume, SelectProtocol, SelectProtocolData,
    SessionDescription, Speaking, VoiceGatewayPayload, OP_CLIENT_DISCONNECT, OP_HEARTBEAT,
    OP_HEARTBEAT_ACK, OP_HELLO, OP_IDENTIFY, OP_READY, OP_RESUME, OP_RESUMED, OP_SELECT_PROTOCOL,
    OP_SESSION_DESCRIPTION, OP_SPEAKING,
};
pub use udp::{
    build_ip_discovery_request, discover_ip, discover_ip_with_timeout, parse_ip_discovery_response,
    IpDiscoveryResult, UdpError, VoiceUdpClient, IP_DISCOVERY_LENGTH, IP_DISCOVERY_PACKET_SIZE,
    IP_DISCOVERY_TIMEOUT, IP_DISCOVERY_TYPE_REQUEST, IP_DISCOVERY_TYPE_RESPONSE,
};
