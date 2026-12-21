//! Discord UDP IP discovery (74-byte packet) and async voice UDP sender.

use byteorder::{BigEndian, ByteOrder};
use std::net::SocketAddr;
use std::time::Duration;
use thiserror::Error;
use tokio::net::UdpSocket;

/// Exact byte length of Discord IP discovery request and response packets.
pub const IP_DISCOVERY_PACKET_SIZE: usize = 74;
/// Packet type field for IP discovery request.
pub const IP_DISCOVERY_TYPE_REQUEST: u16 = 0x0001;
/// Packet type field for IP discovery response.
pub const IP_DISCOVERY_TYPE_RESPONSE: u16 = 0x0002;
/// Length field inside the 74-byte packet (74 - 4 = 70).
pub const IP_DISCOVERY_LENGTH: u16 = 70;
/// Default timeout for waiting on the UDP IP discovery response.
pub const IP_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum UdpError {
    #[error("invalid IP discovery packet size: expected {IP_DISCOVERY_PACKET_SIZE}, got {0}")]
    InvalidPacketSize(usize),
    #[error("invalid IP discovery packet type: expected 0x0002, got {0:#06x}")]
    InvalidPacketType(u16),
    #[error("invalid IP discovery length field: expected {IP_DISCOVERY_LENGTH}, got {0}")]
    InvalidLengthField(u16),
    #[error("IP discovery response contained invalid UTF-8 address")]
    InvalidAddressUtf8,
    #[error("IP discovery SSRC mismatch: expected {expected}, got {got}")]
    SsrcMismatch { expected: u32, got: u32 },
    #[error("IP discovery timed out after {0:?}")]
    Timeout(Duration),
    #[error("UDP socket error: {0}")]
    Io(#[from] std::io::Error),
}

/// Parsed external IP/port returned by Discord UDP IP discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpDiscoveryResult {
    pub ssrc: u32,
    pub address: String,
    pub port: u16,
}

/// Builds a 74-byte Discord UDP IP discovery request packet.
pub fn build_ip_discovery_request(ssrc: u32) -> [u8; IP_DISCOVERY_PACKET_SIZE] {
    let mut buf = [0u8; IP_DISCOVERY_PACKET_SIZE];
    BigEndian::write_u16(&mut buf[0..2], IP_DISCOVERY_TYPE_REQUEST);
    BigEndian::write_u16(&mut buf[2..4], IP_DISCOVERY_LENGTH);
    BigEndian::write_u32(&mut buf[4..8], ssrc);
    buf
}

/// Parses a 74-byte Discord UDP IP discovery response packet.
pub fn parse_ip_discovery_response(packet: &[u8]) -> Result<IpDiscoveryResult, UdpError> {
    if packet.len() != IP_DISCOVERY_PACKET_SIZE {
        return Err(UdpError::InvalidPacketSize(packet.len()));
    }
    let packet_type = BigEndian::read_u16(&packet[0..2]);
    if packet_type != IP_DISCOVERY_TYPE_RESPONSE {
        return Err(UdpError::InvalidPacketType(packet_type));
    }
    let length = BigEndian::read_u16(&packet[2..4]);
    if length != IP_DISCOVERY_LENGTH {
        return Err(UdpError::InvalidLengthField(length));
    }
    let ssrc = BigEndian::read_u32(&packet[4..8]);
    let addr_bytes = &packet[8..72];
    let end = addr_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(addr_bytes.len());
    let address = std::str::from_utf8(&addr_bytes[..end])
        .map_err(|_| UdpError::InvalidAddressUtf8)?
        .to_string();
    let port = BigEndian::read_u16(&packet[72..74]);

    Ok(IpDiscoveryResult {
        ssrc,
        address,
        port,
    })
}

/// Performs Discord UDP IP discovery over a connected [`UdpSocket`] using [`IP_DISCOVERY_TIMEOUT`].
pub async fn discover_ip(socket: &UdpSocket, ssrc: u32) -> Result<IpDiscoveryResult, UdpError> {
    discover_ip_with_timeout(socket, ssrc, IP_DISCOVERY_TIMEOUT).await
}

/// Performs Discord UDP IP discovery with an explicit read timeout and verifies the returned SSRC.
pub async fn discover_ip_with_timeout(
    socket: &UdpSocket,
    ssrc: u32,
    timeout: Duration,
) -> Result<IpDiscoveryResult, UdpError> {
    let req = build_ip_discovery_request(ssrc);
    socket.send(&req).await?;

    let mut resp = [0u8; IP_DISCOVERY_PACKET_SIZE];
    let n = tokio::time::timeout(timeout, socket.recv(&mut resp))
        .await
        .map_err(|_| UdpError::Timeout(timeout))??;
    let parsed = parse_ip_discovery_response(&resp[..n])?;
    if parsed.ssrc != ssrc {
        return Err(UdpError::SsrcMismatch {
            expected: ssrc,
            got: parsed.ssrc,
        });
    }
    Ok(parsed)
}

/// Lightweight async UDP client for Discord voice packet transport.
pub struct VoiceUdpClient {
    socket: UdpSocket,
}

impl VoiceUdpClient {
    /// Binds an ephemeral local UDP socket and connects it to the Discord voice endpoint.
    pub async fn connect(remote: SocketAddr) -> Result<Self, UdpError> {
        let bind_addr = if remote.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind_addr).await?;
        socket.connect(remote).await?;
        Ok(Self { socket })
    }

    pub fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    /// Runs the 74-byte UDP IP discovery handshake.
    pub async fn discover_ip(&self, ssrc: u32) -> Result<IpDiscoveryResult, UdpError> {
        discover_ip(&self.socket, ssrc).await
    }

    /// Sends an encrypted voice packet to the connected Discord endpoint.
    pub async fn send_packet(&self, packet: &[u8]) -> Result<usize, UdpError> {
        Ok(self.socket.send(packet).await?)
    }

    /// Receives a packet into `buf`.
    pub async fn recv_packet(&self, buf: &mut [u8]) -> Result<usize, UdpError> {
        Ok(self.socket.recv(buf).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_packet_layout_is_exact() {
        let req = build_ip_discovery_request(0x1234_5678);
        assert_eq!(req.len(), IP_DISCOVERY_PACKET_SIZE);
        assert_eq!(BigEndian::read_u16(&req[0..2]), IP_DISCOVERY_TYPE_REQUEST);
        assert_eq!(BigEndian::read_u16(&req[2..4]), IP_DISCOVERY_LENGTH);
        assert_eq!(BigEndian::read_u32(&req[4..8]), 0x1234_5678);
        assert!(req[8..].iter().all(|&b| b == 0));
    }

    #[test]
    fn parse_valid_response() {
        let mut resp = [0u8; IP_DISCOVERY_PACKET_SIZE];
        BigEndian::write_u16(&mut resp[0..2], IP_DISCOVERY_TYPE_RESPONSE);
        BigEndian::write_u16(&mut resp[2..4], IP_DISCOVERY_LENGTH);
        BigEndian::write_u32(&mut resp[4..8], 999);
        let ip = b"203.0.113.42";
        resp[8..8 + ip.len()].copy_from_slice(ip);
        BigEndian::write_u16(&mut resp[72..74], 51234);

        let parsed = parse_ip_discovery_response(&resp).unwrap();
        assert_eq!(
            parsed,
            IpDiscoveryResult {
                ssrc: 999,
                address: "203.0.113.42".to_string(),
                port: 51234,
            }
        );
    }

    #[test]
    fn parse_rejects_invalid_responses() {
        assert!(matches!(
            parse_ip_discovery_response(&[0u8; 10]),
            Err(UdpError::InvalidPacketSize(10))
        ));

        let mut bad_type = [0u8; IP_DISCOVERY_PACKET_SIZE];
        BigEndian::write_u16(&mut bad_type[0..2], 0x0001);
        BigEndian::write_u16(&mut bad_type[2..4], IP_DISCOVERY_LENGTH);
        assert!(matches!(
            parse_ip_discovery_response(&bad_type),
            Err(UdpError::InvalidPacketType(0x0001))
        ));

        let mut bad_len = [0u8; IP_DISCOVERY_PACKET_SIZE];
        BigEndian::write_u16(&mut bad_len[0..2], IP_DISCOVERY_TYPE_RESPONSE);
        BigEndian::write_u16(&mut bad_len[2..4], 69);
        assert!(matches!(
            parse_ip_discovery_response(&bad_len),
            Err(UdpError::InvalidLengthField(69))
        ));

        let mut bad_utf8 = [0u8; IP_DISCOVERY_PACKET_SIZE];
        BigEndian::write_u16(&mut bad_utf8[0..2], IP_DISCOVERY_TYPE_RESPONSE);
        BigEndian::write_u16(&mut bad_utf8[2..4], IP_DISCOVERY_LENGTH);
        bad_utf8[8] = 0xFF;
        assert!(matches!(
            parse_ip_discovery_response(&bad_utf8),
            Err(UdpError::InvalidAddressUtf8)
        ));
    }

    #[tokio::test]
    async fn discover_ip_loopback_round_trip() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();

        let srv_task = tokio::spawn(async move {
            let mut buf = [0u8; IP_DISCOVERY_PACKET_SIZE];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, IP_DISCOVERY_PACKET_SIZE);
            let ssrc = BigEndian::read_u32(&buf[4..8]);

            let mut resp = [0u8; IP_DISCOVERY_PACKET_SIZE];
            BigEndian::write_u16(&mut resp[0..2], IP_DISCOVERY_TYPE_RESPONSE);
            BigEndian::write_u16(&mut resp[2..4], IP_DISCOVERY_LENGTH);
            BigEndian::write_u32(&mut resp[4..8], ssrc);
            let ip = b"127.0.0.1";
            resp[8..8 + ip.len()].copy_from_slice(ip);
            BigEndian::write_u16(&mut resp[72..74], peer.port());
            server.send_to(&resp, peer).await.unwrap();
        });

        let client = VoiceUdpClient::connect(server_addr).await.unwrap();
        let res = client.discover_ip(77).await.unwrap();
        assert_eq!(res.ssrc, 77);
        assert_eq!(res.address, "127.0.0.1");
        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn discover_ip_rejects_ssrc_mismatch_and_times_out() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();

        let srv_task = tokio::spawn(async move {
            let mut buf = [0u8; IP_DISCOVERY_PACKET_SIZE];
            let (_, peer) = server.recv_from(&mut buf).await.unwrap();
            let mut resp = [0u8; IP_DISCOVERY_PACKET_SIZE];
            BigEndian::write_u16(&mut resp[0..2], IP_DISCOVERY_TYPE_RESPONSE);
            BigEndian::write_u16(&mut resp[2..4], IP_DISCOVERY_LENGTH);
            BigEndian::write_u32(&mut resp[4..8], 999); // wrong SSRC
            resp[8..17].copy_from_slice(b"127.0.0.1");
            BigEndian::write_u16(&mut resp[72..74], peer.port());
            server.send_to(&resp, peer).await.unwrap();
        });

        let client = VoiceUdpClient::connect(server_addr).await.unwrap();
        let err = discover_ip_with_timeout(client.socket(), 77, Duration::from_millis(200))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            UdpError::SsrcMismatch {
                expected: 77,
                got: 999
            }
        ));
        srv_task.await.unwrap();

        // Silent peer should time out cleanly.
        let blackhole = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let bh_client = VoiceUdpClient::connect(blackhole.local_addr().unwrap())
            .await
            .unwrap();
        let err = discover_ip_with_timeout(bh_client.socket(), 1, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, UdpError::Timeout(_)));
    }
}
