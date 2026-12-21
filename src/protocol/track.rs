use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
use std::io::Cursor;
use thiserror::Error;

use crate::protocol::rest::{Track, TrackInfo};

pub const TRACK_INFO_VERSIONED: u8 = 1;
pub const TRACK_INFO_VERSION_V1: u8 = 1;
pub const TRACK_INFO_VERSION_V2: u8 = 2;
pub const TRACK_INFO_VERSION_V3: u8 = 3;

#[derive(Debug, Error)]
pub enum TrackCodecError {
    #[error("invalid base64 encoding: {0}")]
    Base64(#[from] base64::DecodeError),
    #[error("unexpected end of track data")]
    UnexpectedEof,
    #[error("declared message length {declared} exceeds available bytes {available}")]
    LengthMismatch { declared: usize, available: usize },
    #[error("unsupported track info version: {0}")]
    UnsupportedVersion(u8),
    #[error("invalid modified UTF-8 string")]
    InvalidUtf8,
    #[error("string byte length {0} exceeds u16::MAX (65535)")]
    StringTooLong(usize),
    #[error("track message size {0} exceeds 30-bit maximum")]
    MessageTooLarge(usize),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Decoded representation of a Lavalink v4 binary track payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTrack {
    pub version: u8,
    pub flags: u8,
    pub info: TrackInfo,
}

impl DecodedTrack {
    /// Convert this decoded track back into a protocol `Track` with a freshly encoded string.
    pub fn into_track(self) -> Result<Track, TrackCodecError> {
        let encoded = encode_track_with_version(&self.info, self.version)?;
        Ok(Track {
            encoded,
            info: self.info,
            plugin_info: serde_json::Map::new(),
            user_data: serde_json::Map::new(),
        })
    }
}

/// Encode a `TrackInfo` into a base64 Lavalink v4 binary track string (version 3).
pub fn encode_track(info: &TrackInfo) -> Result<String, TrackCodecError> {
    encode_track_with_version(info, TRACK_INFO_VERSION_V3)
}

/// Encode a `TrackInfo` into a base64 Lavalink binary track string using the given version (1, 2, or 3).
pub fn encode_track_with_version(info: &TrackInfo, version: u8) -> Result<String, TrackCodecError> {
    if !matches!(
        version,
        TRACK_INFO_VERSION_V1 | TRACK_INFO_VERSION_V2 | TRACK_INFO_VERSION_V3
    ) {
        return Err(TrackCodecError::UnsupportedVersion(version));
    }

    let mut payload = Vec::with_capacity(128);
    payload.write_u8(version)?;

    write_modified_utf8(&mut payload, &info.title)?;
    write_modified_utf8(&mut payload, &info.author)?;
    payload.write_i64::<BigEndian>(info.length as i64)?;
    write_modified_utf8(&mut payload, &info.identifier)?;
    payload.write_u8(u8::from(info.is_stream))?;

    if version >= TRACK_INFO_VERSION_V2 {
        write_nullable_utf8(&mut payload, info.uri.as_deref())?;
    }
    if version >= TRACK_INFO_VERSION_V3 {
        write_nullable_utf8(&mut payload, info.artwork_url.as_deref())?;
        write_nullable_utf8(&mut payload, info.isrc.as_deref())?;
    }

    write_modified_utf8(&mut payload, &info.source_name)?;
    payload.write_i64::<BigEndian>(info.position as i64)?;

    let message_size = payload.len();
    if message_size > 0x3FFF_FFFF {
        return Err(TrackCodecError::MessageTooLarge(message_size));
    }

    let header = (u32::from(TRACK_INFO_VERSIONED) << 30) | (message_size as u32);
    let mut out = Vec::with_capacity(4 + message_size);
    out.write_u32::<BigEndian>(header)?;
    out.extend_from_slice(&payload);

    Ok(BASE64_STANDARD.encode(out))
}

/// Decode a base64 Lavalink v4 binary track string into `TrackInfo`.
pub fn decode_track(encoded: &str) -> Result<TrackInfo, TrackCodecError> {
    decode_track_full(encoded).map(|d| d.info)
}

/// Decode a base64 Lavalink v4 binary track string, preserving version and header flags.
pub fn decode_track_full(encoded: &str) -> Result<DecodedTrack, TrackCodecError> {
    let bytes = BASE64_STANDARD.decode(encoded.trim())?;
    if bytes.len() < 4 {
        return Err(TrackCodecError::UnexpectedEof);
    }

    let mut header_cursor = Cursor::new(&bytes[..4]);
    let header = header_cursor.read_u32::<BigEndian>()?;
    let flags = ((header & 0xC000_0000) >> 30) as u8;
    let message_size = (header & 0x3FFF_FFFF) as usize;

    let available = bytes.len() - 4;
    if message_size > available {
        return Err(TrackCodecError::LengthMismatch {
            declared: message_size,
            available,
        });
    }

    let msg = &bytes[4..4 + message_size];
    let mut cursor = Cursor::new(msg);

    let version = if (flags & TRACK_INFO_VERSIONED) != 0 {
        read_u8(&mut cursor)?
    } else {
        TRACK_INFO_VERSION_V1
    };

    if !matches!(
        version,
        TRACK_INFO_VERSION_V1 | TRACK_INFO_VERSION_V2 | TRACK_INFO_VERSION_V3
    ) {
        return Err(TrackCodecError::UnsupportedVersion(version));
    }

    let title = read_modified_utf8(&mut cursor)?;
    let author = read_modified_utf8(&mut cursor)?;
    let length_raw = read_i64(&mut cursor)?;
    let identifier = read_modified_utf8(&mut cursor)?;
    let is_stream = read_u8(&mut cursor)? != 0;

    let uri = if version >= TRACK_INFO_VERSION_V2 {
        read_nullable_utf8(&mut cursor)?
    } else {
        None
    };

    let (artwork_url, isrc) = if version >= TRACK_INFO_VERSION_V3 {
        let art = read_nullable_utf8(&mut cursor)?;
        let code = read_nullable_utf8(&mut cursor)?;
        (art, code)
    } else {
        (None, None)
    };

    let source_name = read_modified_utf8(&mut cursor)?;

    let remaining = msg.len().saturating_sub(cursor.position() as usize);
    let position = if remaining == 0 {
        0
    } else if remaining >= 8 {
        // Position is always written last as an 8-byte big-endian i64.
        // Skipping any intermediate source-specific details (e.g. HTTP probeInfo)
        // keeps decoding compatible with tracks emitted by Lavaplayer/Lavalink.
        let mut pos_cursor = Cursor::new(&msg[msg.len() - 8..]);
        pos_cursor.read_i64::<BigEndian>()?.max(0) as u64
    } else {
        return Err(TrackCodecError::UnexpectedEof);
    };

    let info = TrackInfo {
        identifier,
        is_seekable: !is_stream,
        author,
        length: length_raw.max(0) as u64,
        is_stream,
        position,
        title,
        uri,
        artwork_url,
        isrc,
        source_name,
    };

    Ok(DecodedTrack {
        version,
        flags,
        info,
    })
}

fn read_u8(cursor: &mut Cursor<&[u8]>) -> Result<u8, TrackCodecError> {
    cursor.read_u8().map_err(|_| TrackCodecError::UnexpectedEof)
}

fn read_u16(cursor: &mut Cursor<&[u8]>) -> Result<u16, TrackCodecError> {
    cursor
        .read_u16::<BigEndian>()
        .map_err(|_| TrackCodecError::UnexpectedEof)
}

fn read_i64(cursor: &mut Cursor<&[u8]>) -> Result<i64, TrackCodecError> {
    cursor
        .read_i64::<BigEndian>()
        .map_err(|_| TrackCodecError::UnexpectedEof)
}

fn write_nullable_utf8(out: &mut Vec<u8>, value: Option<&str>) -> Result<(), TrackCodecError> {
    match value {
        Some(s) => {
            out.write_u8(1)?;
            write_modified_utf8(out, s)?;
        }
        None => {
            out.write_u8(0)?;
        }
    }
    Ok(())
}

fn read_nullable_utf8(cursor: &mut Cursor<&[u8]>) -> Result<Option<String>, TrackCodecError> {
    let present = read_u8(cursor)? != 0;
    if present {
        Ok(Some(read_modified_utf8(cursor)?))
    } else {
        Ok(None)
    }
}

/// Encode a Rust string using Java DataOutput modified UTF-8 with u16 big-endian length prefix.
pub fn write_modified_utf8(out: &mut Vec<u8>, s: &str) -> Result<(), TrackCodecError> {
    let mut buf = Vec::with_capacity(s.len());
    for ch in s.chars() {
        let code = ch as u32;
        if (0x0001..=0x007F).contains(&code) {
            buf.push(code as u8);
        } else if code == 0x0000 || (0x0080..=0x07FF).contains(&code) {
            buf.push((0xC0 | ((code >> 6) & 0x1F)) as u8);
            buf.push((0x80 | (code & 0x3F)) as u8);
        } else if code <= 0xFFFF {
            buf.push((0xE0 | ((code >> 12) & 0x0F)) as u8);
            buf.push((0x80 | ((code >> 6) & 0x3F)) as u8);
            buf.push((0x80 | (code & 0x3F)) as u8);
        } else {
            // Supplementary code point -> UTF-16 surrogate pair -> CESU-8 (2 x 3 bytes).
            let mut surrogates = [0u16; 2];
            for unit in ch.encode_utf16(&mut surrogates) {
                let u = u32::from(*unit);
                buf.push((0xE0 | ((u >> 12) & 0x0F)) as u8);
                buf.push((0x80 | ((u >> 6) & 0x3F)) as u8);
                buf.push((0x80 | (u & 0x3F)) as u8);
            }
        }
    }

    if buf.len() > u16::MAX as usize {
        return Err(TrackCodecError::StringTooLong(buf.len()));
    }

    out.write_u16::<BigEndian>(buf.len() as u16)?;
    out.extend_from_slice(&buf);
    Ok(())
}

/// Decode a Java DataInput modified UTF-8 string with u16 big-endian length prefix.
pub fn read_modified_utf8(cursor: &mut Cursor<&[u8]>) -> Result<String, TrackCodecError> {
    let byte_len = read_u16(cursor)? as usize;
    let start = cursor.position() as usize;
    let data = *cursor.get_ref();
    if start + byte_len > data.len() {
        return Err(TrackCodecError::UnexpectedEof);
    }

    let bytes = &data[start..start + byte_len];
    cursor.set_position((start + byte_len) as u64);

    let mut units = Vec::with_capacity(byte_len);
    let mut i = 0;
    while i < bytes.len() {
        let b1 = bytes[i];
        if (b1 & 0x80) == 0 {
            if b1 == 0 {
                return Err(TrackCodecError::InvalidUtf8);
            }
            units.push(u16::from(b1));
            i += 1;
        } else if (b1 & 0xE0) == 0xC0 {
            if i + 1 >= bytes.len() {
                return Err(TrackCodecError::InvalidUtf8);
            }
            let b2 = bytes[i + 1];
            if (b2 & 0xC0) != 0x80 {
                return Err(TrackCodecError::InvalidUtf8);
            }
            let unit = (u16::from(b1 & 0x1F) << 6) | u16::from(b2 & 0x3F);
            units.push(unit);
            i += 2;
        } else if (b1 & 0xF0) == 0xE0 {
            if i + 2 >= bytes.len() {
                return Err(TrackCodecError::InvalidUtf8);
            }
            let b2 = bytes[i + 1];
            let b3 = bytes[i + 2];
            if (b2 & 0xC0) != 0x80 || (b3 & 0xC0) != 0x80 {
                return Err(TrackCodecError::InvalidUtf8);
            }
            let unit =
                (u16::from(b1 & 0x0F) << 12) | (u16::from(b2 & 0x3F) << 6) | u16::from(b3 & 0x3F);
            units.push(unit);
            i += 3;
        } else {
            return Err(TrackCodecError::InvalidUtf8);
        }
    }

    String::from_utf16(&units).map_err(|_| TrackCodecError::InvalidUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_info() -> TrackInfo {
        TrackInfo {
            identifier: "dQw4w9WgXcQ".into(),
            is_seekable: true,
            author: "Rick Astley".into(),
            length: 212_000,
            is_stream: false,
            position: 12_345,
            title: "Never Gonna Give You Up".into(),
            uri: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".into()),
            artwork_url: Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".into()),
            isrc: Some("GBARL9300135".into()),
            source_name: "youtube".into(),
        }
    }

    #[test]
    fn round_trip_v3_full() {
        let info = sample_info();
        let encoded = encode_track(&info).expect("encode v3");
        let decoded = decode_track_full(&encoded).expect("decode v3");
        assert_eq!(decoded.version, 3);
        assert_eq!(decoded.flags, 1);
        assert_eq!(decoded.info, info);
    }

    #[test]
    fn round_trip_v3_with_none_fields_and_unicode() {
        let info = TrackInfo {
            identifier: "stream-1".into(),
            is_seekable: false,
            author: "DJ 🎵 Null\0Byte".into(),
            length: 0,
            is_stream: true,
            position: 0,
            title: "Live Radio — 日本語 🔥".into(),
            uri: None,
            artwork_url: None,
            isrc: None,
            source_name: "http".into(),
        };
        let encoded = encode_track(&info).expect("encode unicode v3");
        let decoded = decode_track(&encoded).expect("decode unicode v3");
        assert_eq!(decoded, info);
    }

    #[test]
    fn round_trip_v2() {
        let mut info = sample_info();
        info.artwork_url = None;
        info.isrc = None;
        let encoded = encode_track_with_version(&info, 2).expect("encode v2");
        let decoded = decode_track_full(&encoded).expect("decode v2");
        assert_eq!(decoded.version, 2);
        assert_eq!(decoded.info, info);
    }

    #[test]
    fn round_trip_v1_unversioned_header() {
        let mut payload = Vec::new();
        write_modified_utf8(&mut payload, "Old Track").unwrap();
        write_modified_utf8(&mut payload, "Legacy Artist").unwrap();
        payload.write_i64::<BigEndian>(90_000).unwrap();
        write_modified_utf8(&mut payload, "legacy-id").unwrap();
        payload.write_u8(0).unwrap();
        write_modified_utf8(&mut payload, "soundcloud").unwrap();
        payload.write_i64::<BigEndian>(4_200).unwrap();

        let header = payload.len() as u32; // flags = 0 (unversioned v1)
        let mut raw = Vec::with_capacity(4 + payload.len());
        raw.write_u32::<BigEndian>(header).unwrap();
        raw.extend_from_slice(&payload);

        let b64 = BASE64_STANDARD.encode(raw);
        let decoded = decode_track_full(&b64).expect("decode legacy v1");
        assert_eq!(decoded.version, 1);
        assert_eq!(decoded.flags, 0);
        assert_eq!(decoded.info.title, "Old Track");
        assert_eq!(decoded.info.author, "Legacy Artist");
        assert_eq!(decoded.info.length, 90_000);
        assert_eq!(decoded.info.identifier, "legacy-id");
        assert_eq!(decoded.info.uri, None);
        assert_eq!(decoded.info.artwork_url, None);
        assert_eq!(decoded.info.isrc, None);
        assert_eq!(decoded.info.source_name, "soundcloud");
        assert_eq!(decoded.info.position, 4_200);
    }

    #[test]
    fn decode_handles_source_details_before_position() {
        let info = sample_info();
        let mut payload = Vec::new();
        payload.write_u8(3).unwrap();
        write_modified_utf8(&mut payload, &info.title).unwrap();
        write_modified_utf8(&mut payload, &info.author).unwrap();
        payload.write_i64::<BigEndian>(info.length as i64).unwrap();
        write_modified_utf8(&mut payload, &info.identifier).unwrap();
        payload.write_u8(0).unwrap();
        write_nullable_utf8(&mut payload, info.uri.as_deref()).unwrap();
        write_nullable_utf8(&mut payload, info.artwork_url.as_deref()).unwrap();
        write_nullable_utf8(&mut payload, info.isrc.as_deref()).unwrap();
        write_modified_utf8(&mut payload, &info.source_name).unwrap();
        // Simulate HTTP source probeInfo before trailing position
        write_modified_utf8(&mut payload, "mp3").unwrap();
        payload
            .write_i64::<BigEndian>(info.position as i64)
            .unwrap();

        let header = (1u32 << 30) | (payload.len() as u32);
        let mut raw = Vec::with_capacity(4 + payload.len());
        raw.write_u32::<BigEndian>(header).unwrap();
        raw.extend_from_slice(&payload);

        let b64 = BASE64_STANDARD.encode(raw);
        let decoded = decode_track(&b64).expect("decode with probeInfo");
        assert_eq!(decoded, info);
    }

    #[test]
    fn invalid_inputs_return_errors() {
        assert!(decode_track("!!!not-base64!!!").is_err());
        assert!(decode_track(&BASE64_STANDARD.encode([0u8, 1u8])).is_err());
        let bad_len = BASE64_STANDARD.encode(0x4000_00FFu32.to_be_bytes());
        assert!(matches!(
            decode_track(&bad_len),
            Err(TrackCodecError::LengthMismatch { .. })
        ));
    }

    #[test]
    fn truncated_position_returns_error() {
        let info = sample_info();
        let mut payload = Vec::new();
        payload.write_u8(3).unwrap();
        write_modified_utf8(&mut payload, &info.title).unwrap();
        write_modified_utf8(&mut payload, &info.author).unwrap();
        payload.write_i64::<BigEndian>(info.length as i64).unwrap();
        write_modified_utf8(&mut payload, &info.identifier).unwrap();
        payload.write_u8(0).unwrap();
        write_nullable_utf8(&mut payload, info.uri.as_deref()).unwrap();
        write_nullable_utf8(&mut payload, info.artwork_url.as_deref()).unwrap();
        write_nullable_utf8(&mut payload, info.isrc.as_deref()).unwrap();
        write_modified_utf8(&mut payload, &info.source_name).unwrap();
        // Only 4 bytes instead of required 8-byte i64 position
        payload.extend_from_slice(&[0u8, 0, 0, 1]);

        let header = (1u32 << 30) | (payload.len() as u32);
        let mut raw = Vec::with_capacity(4 + payload.len());
        raw.write_u32::<BigEndian>(header).unwrap();
        raw.extend_from_slice(&payload);

        let b64 = BASE64_STANDARD.encode(raw);
        assert!(matches!(
            decode_track(&b64),
            Err(TrackCodecError::UnexpectedEof)
        ));
    }

    #[test]
    fn modified_utf8_encodes_nul_as_c0_80() {
        let mut out = Vec::new();
        write_modified_utf8(&mut out, "a\0b").unwrap();
        assert_eq!(out, vec![0x00, 0x04, b'a', 0xC0, 0x80, b'b']);
        let mut cursor = Cursor::new(out.as_slice());
        assert_eq!(read_modified_utf8(&mut cursor).unwrap(), "a\0b");
    }
}
