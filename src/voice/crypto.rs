//! RFC 3550 RTP header encoding and Discord `aead_xchacha20_poly1305_rtpsize` packet crypto.

use byteorder::{BigEndian, ByteOrder};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use thiserror::Error;

/// Discord transport encryption mode name.
pub const AEAD_XCHACHA20_POLY1305_RTPSIZE: &str = "aead_xchacha20_poly1305_rtpsize";
/// Base RFC 3550 RTP header size in bytes (without CSRC list or header extension).
pub const RTP_HEADER_SIZE: usize = 12;
/// RTP version field (always 2).
pub const RTP_VERSION: u8 = 2;
/// Discord Opus payload type.
pub const RTP_PAYLOAD_TYPE_OPUS: u8 = 0x78;
/// XChaCha20-Poly1305 secret key length.
pub const XCHACHA20_KEY_SIZE: usize = 32;
/// XChaCha20-Poly1305 nonce length.
pub const XCHACHA20_NONCE_SIZE: usize = 24;
/// Poly1305 authentication tag length.
pub const XCHACHA20_TAG_SIZE: usize = 16;
/// Trailing nonce counter size appended by Discord's `rtpsize` mode.
pub const NONCE_SUFFIX_SIZE: usize = 4;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("invalid key length: expected {XCHACHA20_KEY_SIZE} bytes, got {0}")]
    InvalidKeyLength(usize),
    #[error("packet too short: got {0} bytes")]
    PacketTooShort(usize),
    #[error("invalid RTP version: expected {RTP_VERSION}, got {0}")]
    InvalidRtpVersion(u8),
    #[error("XChaCha20-Poly1305 encryption failed")]
    EncryptFailed,
    #[error("XChaCha20-Poly1305 decryption/authentication failed")]
    DecryptFailed,
    #[error("XChaCha20-Poly1305 32-bit nonce counter exhausted; rekey required")]
    NonceExhausted,
}

/// 12-byte RFC 3550 RTP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeader {
    pub version: u8,
    pub padding: bool,
    pub extension: bool,
    pub csrc_count: u8,
    pub marker: bool,
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
}

impl RtpHeader {
    /// Creates a standard Discord Opus RTP header (`version = 2`, `payload_type = 0x78`).
    pub fn new(sequence: u16, timestamp: u32, ssrc: u32) -> Self {
        Self {
            version: RTP_VERSION,
            padding: false,
            extension: false,
            csrc_count: 0,
            marker: false,
            payload_type: RTP_PAYLOAD_TYPE_OPUS,
            sequence,
            timestamp,
            ssrc,
        }
    }

    /// Serializes the RTP header into 12 big-endian bytes.
    pub fn encode(&self) -> [u8; RTP_HEADER_SIZE] {
        let mut buf = [0u8; RTP_HEADER_SIZE];
        buf[0] = ((self.version & 0x03) << 6)
            | (u8::from(self.padding) << 5)
            | (u8::from(self.extension) << 4)
            | (self.csrc_count & 0x0F);
        buf[1] = (u8::from(self.marker) << 7) | (self.payload_type & 0x7F);
        BigEndian::write_u16(&mut buf[2..4], self.sequence);
        BigEndian::write_u32(&mut buf[4..8], self.timestamp);
        BigEndian::write_u32(&mut buf[8..12], self.ssrc);
        buf
    }

    /// Parses a 12-byte RFC 3550 RTP header.
    pub fn decode(bytes: &[u8]) -> Result<Self, CryptoError> {
        if bytes.len() < RTP_HEADER_SIZE {
            return Err(CryptoError::PacketTooShort(bytes.len()));
        }
        let version = (bytes[0] >> 6) & 0x03;
        if version != RTP_VERSION {
            return Err(CryptoError::InvalidRtpVersion(version));
        }
        Ok(Self {
            version,
            padding: (bytes[0] & 0x20) != 0,
            extension: (bytes[0] & 0x10) != 0,
            csrc_count: bytes[0] & 0x0F,
            marker: (bytes[1] & 0x80) != 0,
            payload_type: bytes[1] & 0x7F,
            sequence: BigEndian::read_u16(&bytes[2..4]),
            timestamp: BigEndian::read_u32(&bytes[4..8]),
            ssrc: BigEndian::read_u32(&bytes[8..12]),
        })
    }
}

/// Real `aead_xchacha20_poly1305_rtpsize` packet sealer/opener backed by `XChaCha20Poly1305`.
///
/// Packet layout (Discord Voice specification):
/// `[RTP header (12 B + CSRC + optional 4 B ext preamble)][ciphertext + 16 B tag][4 B BE nonce]`
///
/// The 24-byte XChaCha20 nonce stores the 4-byte big-endian counter at bytes `0..4`,
/// with the remaining 20 bytes zeroed.
pub struct VoiceCipher {
    cipher: XChaCha20Poly1305,
    nonce_counter: Option<u32>,
}

impl VoiceCipher {
    pub fn new(key: [u8; XCHACHA20_KEY_SIZE]) -> Self {
        Self {
            cipher: XChaCha20Poly1305::new(&key.into()),
            nonce_counter: Some(0),
        }
    }

    pub fn from_slice(key: &[u8]) -> Result<Self, CryptoError> {
        let key_arr: [u8; XCHACHA20_KEY_SIZE] = key
            .try_into()
            .map_err(|_| CryptoError::InvalidKeyLength(key.len()))?;
        Ok(Self::new(key_arr))
    }

    /// Returns the next nonce value that will be used by `seal_rtpsize`, or `None` if exhausted.
    pub fn next_nonce(&self) -> Option<u32> {
        self.nonce_counter
    }

    /// Encrypts `payload` and returns a complete `aead_xchacha20_poly1305_rtpsize` UDP packet.
    ///
    /// Uses `checked_add(1)` on the 32-bit nonce counter so nonce reuse is impossible.
    pub fn seal_rtpsize(
        &mut self,
        header: &RtpHeader,
        payload: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let header_bytes = header.encode();
        let nonce_val = self.nonce_counter.ok_or(CryptoError::NonceExhausted)?;
        self.nonce_counter = nonce_val.checked_add(1);

        let nonce = expand_nonce(nonce_val);
        let ciphertext = self
            .cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: payload,
                    aad: &header_bytes,
                },
            )
            .map_err(|_| CryptoError::EncryptFailed)?;

        let mut packet = Vec::with_capacity(RTP_HEADER_SIZE + ciphertext.len() + NONCE_SUFFIX_SIZE);
        packet.extend_from_slice(&header_bytes);
        packet.extend_from_slice(&ciphertext);
        packet.extend_from_slice(&nonce_val.to_be_bytes());
        Ok(packet)
    }

    /// Verifies and decrypts an `aead_xchacha20_poly1305_rtpsize` UDP packet.
    ///
    /// Properly handles RTP CSRC lists and the 4-byte extension preamble in AAD per
    /// Discord's `rtpsize` specification.
    pub fn open_rtpsize(&self, packet: &[u8]) -> Result<(RtpHeader, Vec<u8>), CryptoError> {
        let min_len = RTP_HEADER_SIZE + XCHACHA20_TAG_SIZE + NONCE_SUFFIX_SIZE;
        if packet.len() < min_len {
            return Err(CryptoError::PacketTooShort(packet.len()));
        }

        let header = RtpHeader::decode(&packet[..RTP_HEADER_SIZE])?;
        let mut aad_len = RTP_HEADER_SIZE + (header.csrc_count as usize) * 4;
        if header.extension {
            aad_len += 4;
        }

        if packet.len() < aad_len + XCHACHA20_TAG_SIZE + NONCE_SUFFIX_SIZE {
            return Err(CryptoError::PacketTooShort(packet.len()));
        }

        let nonce_start = packet.len() - NONCE_SUFFIX_SIZE;
        let nonce_val = BigEndian::read_u32(&packet[nonce_start..]);
        let nonce = expand_nonce(nonce_val);

        let aad = &packet[..aad_len];
        let ciphertext = &packet[aad_len..nonce_start];

        let plaintext = self
            .cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: ciphertext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::DecryptFailed)?;

        Ok((header, plaintext))
    }
}

fn expand_nonce(counter: u32) -> [u8; XCHACHA20_NONCE_SIZE] {
    let mut nonce = [0u8; XCHACHA20_NONCE_SIZE];
    BigEndian::write_u32(&mut nonce[0..4], counter);
    nonce
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_key(seed: u8) -> [u8; XCHACHA20_KEY_SIZE] {
        let mut key = [0u8; XCHACHA20_KEY_SIZE];
        for (i, b) in key.iter_mut().enumerate() {
            *b = seed.wrapping_add((i as u8).wrapping_mul(7));
        }
        key
    }

    #[test]
    fn rtp_header_round_trip() {
        let h = RtpHeader::new(42, 96_000, 0xDEAD_BEEF);
        let enc = h.encode();
        assert_eq!(enc[0], 0x80); // v=2, no padding/ext/csrc
        assert_eq!(enc[1], RTP_PAYLOAD_TYPE_OPUS);
        let dec = RtpHeader::decode(&enc).unwrap();
        assert_eq!(dec, h);
    }

    #[test]
    fn rtpsize_seal_and_open_round_trip() {
        let key = test_key(0x11);
        let mut sender = VoiceCipher::new(key);
        let receiver = VoiceCipher::new(key);

        let header = RtpHeader::new(100, 4800, 123456);
        let opus_frame = b"\xf8\xff\xfehello-discord-voice";

        let packet = sender.seal_rtpsize(&header, opus_frame).unwrap();
        assert_eq!(
            packet.len(),
            RTP_HEADER_SIZE + opus_frame.len() + XCHACHA20_TAG_SIZE + NONCE_SUFFIX_SIZE
        );

        let (dec_header, dec_payload) = receiver.open_rtpsize(&packet).unwrap();
        assert_eq!(dec_header, header);
        assert_eq!(dec_payload, opus_frame);
    }

    #[test]
    fn sequential_packets_use_distinct_nonces() {
        let key = test_key(0x11);
        let mut cipher = VoiceCipher::new(key);
        let h = RtpHeader::new(1, 960, 7);
        let p1 = cipher.seal_rtpsize(&h, b"same-payload").unwrap();
        let p2 = cipher.seal_rtpsize(&h, b"same-payload").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(&p1[p1.len() - 4..], &0u32.to_be_bytes());
        assert_eq!(&p2[p2.len() - 4..], &1u32.to_be_bytes());
    }

    #[test]
    fn nonce_counter_exhaustion_refuses_wraparound() {
        let key = test_key(0x11);
        let mut cipher = VoiceCipher::new(key);
        cipher.nonce_counter = Some(u32::MAX);
        let h = RtpHeader::new(1, 960, 7);
        let last = cipher.seal_rtpsize(&h, b"final-packet").unwrap();
        assert_eq!(&last[last.len() - 4..], &u32::MAX.to_be_bytes());
        assert_eq!(cipher.next_nonce(), None);
        assert!(matches!(
            cipher.seal_rtpsize(&h, b"must-fail"),
            Err(CryptoError::NonceExhausted)
        ));
    }

    #[test]
    fn tampered_packet_and_wrong_key_fail() {
        let key = test_key(0x11);
        let wrong_key = test_key(0x99);
        let mut sender = VoiceCipher::new(key);
        let receiver = VoiceCipher::new(key);
        let wrong_receiver = VoiceCipher::new(wrong_key);

        let h = RtpHeader::new(5, 1920, 99);
        let mut packet = sender.seal_rtpsize(&h, b"secret-audio").unwrap();

        assert!(wrong_receiver.open_rtpsize(&packet).is_err());

        // Flip a byte in the ciphertext.
        packet[RTP_HEADER_SIZE] ^= 0xFF;
        assert!(receiver.open_rtpsize(&packet).is_err());
    }

    #[test]
    fn invalid_key_and_truncated_packet_rejected() {
        assert!(matches!(
            VoiceCipher::from_slice(&[0u8; 16]),
            Err(CryptoError::InvalidKeyLength(16))
        ));
        let receiver = VoiceCipher::new([0u8; XCHACHA20_KEY_SIZE]);
        assert!(matches!(
            receiver.open_rtpsize(&[0u8; 10]),
            Err(CryptoError::PacketTooShort(10))
        ));
    }

    #[test]
    fn open_rtpsize_handles_extension_preamble_in_aad() {
        let key = [7u8; XCHACHA20_KEY_SIZE];
        let cipher = XChaCha20Poly1305::new(&key.into());
        let mut header = RtpHeader::new(1, 960, 42);
        header.extension = true;

        let mut aad = header.encode().to_vec();
        aad.extend_from_slice(&[0xBE, 0xDE, 0x00, 0x01]); // 4-byte RFC 5285 preamble
        let nonce_val = 9u32;
        let nonce = expand_nonce(nonce_val);
        let plaintext = b"\x01\x02\x03\x04opus";

        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .unwrap();

        let mut packet = aad;
        packet.extend_from_slice(&ct);
        packet.extend_from_slice(&nonce_val.to_be_bytes());

        let receiver = VoiceCipher::new(key);
        let (dec_h, dec_p) = receiver.open_rtpsize(&packet).unwrap();
        assert_eq!(dec_h, header);
        assert_eq!(dec_p, plaintext);
    }
}
