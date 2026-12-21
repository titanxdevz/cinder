# Lavalink v4 — Technical Reference Sheet

Applies to Lavalink v4 and the compatible lavaplayer binary track format. All multibyte binary integers are **big-endian**. All playback times are **milliseconds**.

## 1. Binary track encoding

### Message framing

A Lavalink encoded track is a standard Base64-encoded lavaplayer message.

```text
[header: u32 BE][payload: messageSize bytes]
```

| Header bits | Mask | Meaning |
|---|---|---|
| 31–30 | `0xC0000000` | Message flags |
| 30 | `0x40000000` | Explicit track version present |
| 29–0 | `0x3FFFFFFF` | Payload size in bytes, excluding header |

```rust
let flags = header >> 30;
let message_size = header & 0x3FFF_FFFF;
let versioned = (flags & 1) != 0;
```

For a normal versioned track:

```rust
let header = (1u32 << 30) | payload_len;
```

- Flag value `1` corresponds to `TRACK_INFO_VERSIONED` in lavaplayer, sometimes called `MESSAGE_FLAGS_ALWAYS_PRESENT` in client implementations.
- If the flag is set, read one unsigned version byte.
- If the flag is clear, assume **version 1** without consuming a version byte.
- `messageSize` includes the explicit version byte, when present, and the final position.
- A zero-size message represents end-of-stream.

[MessageInput.java](https://github.com/lavalink-devs/lavaplayer/blob/main/main/src/main/java/com/sedmelluq/discord/lavaplayer/tools/io/MessageInput.java) · [MessageOutput.java](https://github.com/lavalink-devs/lavaplayer/blob/main/main/src/main/java/com/sedmelluq/discord/lavaplayer/tools/io/MessageOutput.java)

### Exact payload field order

Read fields from top to bottom, skipping fields absent from the selected version.

| Order | Field | Binary type | v1 | v2 | v3 |
|---:|---|---|:---:|:---:|:---:|
| 1 | `version` | `u8`, if versioned | ✓* | ✓ | ✓ |
| 2 | `title` | `UTF` | ✓ | ✓ | ✓ |
| 3 | `author` | `UTF` | ✓ | ✓ | ✓ |
| 4 | `length` | `i64 BE` | ✓ | ✓ | ✓ |
| 5 | `identifier` | `UTF` | ✓ | ✓ | ✓ |
| 6 | `isStream` | `bool` | ✓ | ✓ | ✓ |
| 7 | `uri` | `NullableUTF` | — | ✓ | ✓ |
| 8 | `artworkUrl` | `NullableUTF` | — | — | ✓ |
| 9 | `isrc` | `NullableUTF` | — | — | ✓ |
| 10 | `sourceName` | `UTF` | ✓ | ✓ | ✓ |
| 11 | Source-specific details | Variable bytes | ✓ | ✓ | ✓ |
| 12 | `position` | `i64 BE` | ✓ | ✓ | ✓ |

\* Legacy unversioned v1 messages omit the version byte.

Current lavaplayer writes version **3**.

```text
v1 = [version?] title author length identifier isStream
     sourceName sourceDetails position

v2 = version title author length identifier isStream
     uri sourceName sourceDetails position

v3 = version title author length identifier isStream
     uri artworkUrl isrc sourceName sourceDetails position
```

**Source-specific details** are serialized by the corresponding `AudioSourceManager`. They have no universal length prefix or schema and may occupy zero bytes.

For an opaque decoder supporting these versions:

```rust
let payload_end = 4 + message_size as usize;
let position_start = payload_end - 8;

// cursor is immediately after sourceName
let source_details = &bytes[cursor..position_start];
let position = i64::from_be_bytes(
    bytes[position_start..payload_end].try_into()?
);
```

Validate all boundaries before slicing. Preserve source-specific bytes when re-encoding.

[DefaultAudioPlayerManager.java — encodeTrack/decodeTrack](https://github.com/lavalink-devs/lavaplayer/blob/main/main/src/main/java/com/sedmelluq/discord/lavaplayer/player/DefaultAudioPlayerManager.java#L199-L290)

### Primitive encoding

| Type | Representation |
|---|---|
| `u8` | One byte |
| `bool` | One byte, `00` false, `01` true |
| `i64 BE` | Eight-byte signed two's-complement integer |
| `UTF` | `u16 BE` encoded byte length, followed by Java modified UTF-8 |
| `NullableUTF` | `bool` presence flag, followed by `UTF` only when present |

Java `DataInput.readBoolean()` treats any nonzero byte as true. Java writers emit `00` or `01`.

#### Java modified UTF-8

Lavaplayer uses `DataOutput.writeUTF()` and `DataInput.readUTF()`.

| Character | Standard UTF-8 | Java modified UTF-8 |
|---|---|---|
| `A` | `41` | `41` |
| `U+0000` | `00` | `C0 80` |
| `é` | `C3 A9` | `C3 A9` |
| `😀` | `F0 9F 98 80` | `ED A0 BD ED B8 80` |

- Length prefix counts **encoded bytes**.
- Maximum encoded length is `65535` bytes.
- Supplementary Unicode characters are encoded as two UTF-16 surrogate code units, each using three bytes.
- No trailing NUL terminator.

Nullable string examples:

```text
null  = 00
""    = 01 00 00
"A"   = 01 00 01 41
"\0"  = 01 00 02 C0 80
```

[Java DataOutput.writeUTF](https://docs.oracle.com/en/java/javase/21/docs/api/java.base/java/io/DataOutput.html#writeUTF(java.lang.String)) · [Java DataInput](https://docs.oracle.com/en/java/javase/21/docs/api/java.base/java/io/DataInput.html)

### Base64

- RFC 4648 standard alphabet, including `+` and `/`.
- Use canonical `=` padding.
- No line wrapping or whitespace.
- Encode the complete binary message, including its four-byte header.
- Percent-encode Base64 when inserting it into URL query parameters.

```rust
use base64::{engine::general_purpose::STANDARD, Engine};

let bytes = STANDARD.decode(encoded)?;
let encoded = STANDARD.encode(&bytes);
```

[RFC 4648 §4](https://www.rfc-editor.org/rfc/rfc4648#section-4)

---

## 2. REST — `/v4/loadtracks`

```http
GET /v4/loadtracks?identifier=<percent-encoded-identifier>
Authorization: <password>
```

### Response envelope

```json
{
  "loadType": "track",
  "data": {}
}
```

`data` is a discriminated union selected by `loadType`.

| `loadType` | Exact `data` shape |
|---|---|
| `"track"` | `Track` |
| `"playlist"` | `{"info": PlaylistInfo, "pluginInfo": {}, "tracks": [Track, ...]}` |
| `"search"` | `[Track, ...]` |
| `"empty"` | `{}` |
| `"error"` | `Exception` |

### Track

```json
{
  "encoded": "<base64>",
  "info": {
    "identifier": "abc123",
    "isSeekable": true,
    "author": "Artist",
    "length": 180000,
    "isStream": false,
    "position": 0,
    "title": "Track title",
    "uri": "https://example.com/track",
    "artworkUrl": null,
    "isrc": null,
    "sourceName": "youtube"
  },
  "pluginInfo": {},
  "userData": {}
}
```

| Field | Type |
|---|---|
| `encoded` | string |
| `info.identifier` | string |
| `info.isSeekable` | boolean |
| `info.author` | string |
| `info.length` | signed 64-bit integer |
| `info.isStream` | boolean |
| `info.position` | signed 64-bit integer |
| `info.title` | string |
| `info.uri` | string or null |
| `info.artworkUrl` | string or null |
| `info.isrc` | string or null |
| `info.sourceName` | string |
| `pluginInfo` | JSON object |
| `userData` | JSON object |

`isSeekable`, `pluginInfo`, and `userData` have no dedicated fields in the generic binary track layout.

### PlaylistInfo

```json
{
  "name": "Playlist name",
  "selectedTrack": -1
}
```

`selectedTrack` is a zero-based signed index. `-1` means no selected track.

### Exception

```json
{
  "message": "Something went wrong",
  "severity": "fault",
  "cause": "java.lang.RuntimeException: ...",
  "causeStackTrace": "..."
}
```

- `message` may be `null`.
- `severity` is `"common"`, `"suspicious"`, or `"fault"`.
- `cause` is a string.
- Current documentation includes `causeStackTrace`. Accept its omission for compatibility with older nodes.

A successful HTTP response can carry `loadType: "error"` or `"empty"`.

[Lavalink REST — Track Loading](https://lavalink.dev/api/rest.html#track-loading) · [Exception schema](https://lavalink.dev/api/websocket.html#exception)

---

## 3. REST — Track decoding

### Single track

```http
GET /v4/decodetrack?encodedTrack=<percent-encoded-base64>
Authorization: <password>
```

Response:

```text
Track
```

The query parameter is **`encodedTrack`**, case-sensitive.

### Multiple tracks

```http
POST /v4/decodetracks
Authorization: <password>
Content-Type: application/json
```

Request body:

```json
[
  "<base64-track-1>",
  "<base64-track-2>"
]
```

Response:

```text
[Track, Track, ...]
```

The request body is a bare JSON array of strings.

| Context | Property |
|---|---|
| Single decode query | `encodedTrack` |
| Batch decode body | Bare string array |
| Returned Track object | `encoded` |
| Update Player request | `track.encoded` |

[Lavalink REST — Decode Track](https://lavalink.dev/api/rest.html#decode-track) · [Decode Tracks](https://lavalink.dev/api/rest.html#decode-tracks)

---

## 4. REST — Update Player

```http
PATCH /v4/sessions/{sessionId}/players/{guildId}?noReplace=false
Authorization: <password>
Content-Type: application/json
```

Creates or updates the guild player. Returns the resulting `Player` object.

### Request fields

All top-level request fields are optional.

| Field | Type | Semantics |
|---|---|---|
| `track` | object | Track update |
| `track.encoded` | string or null | Play encoded track, `null` stops playback |
| `track.identifier` | string | Resolve and play an identifier |
| `track.userData` | object | Arbitrary data attached to the track |
| `position` | integer | Playback position in ms |
| `endTime` | integer or null | End position in ms, must be positive, `null` clears |
| `volume` | integer | `0–1000`, normal volume `100` |
| `paused` | boolean | Pause or resume |
| `filters` | object | Replaces the complete filter configuration |
| `voice` | object | Discord voice connection credentials |

### Track selection

`track.encoded` and `track.identifier` are **mutually exclusive**.

Play encoded track:

```json
{
  "track": {
    "encoded": "<base64>",
    "userData": {
      "requester": "123456789012345678"
    }
  },
  "position": 0,
  "paused": false,
  "volume": 100
}
```

Play using an identifier:

```json
{
  "track": {
    "identifier": "https://example.com/audio.mp3"
  }
}
```

Stop:

```json
{
  "track": {
    "encoded": null
  }
}
```

Clear end time:

```json
{
  "endTime": null
}
```

Pause without changing track:

```json
{
  "paused": true
}
```

Clear filters:

```json
{
  "filters": {}
}
```

**Omission and explicit null have different semantics.** Omit `track` to leave playback selection unchanged.

The legacy top-level `encodedTrack` and `identifier` fields are deprecated.

### `noReplace`

A URL query parameter, default `false`.

| Value | Behavior |
|---|---|
| `false` | A supplied new track can replace the current track |
| `true` | Preserve an existing playing track when supplying a new one |

### Filters

Supported standard filter keys:

```text
volume
equalizer
karaoke
timescale
tremolo
vibrato
rotation
distortion
channelMix
lowPass
pluginFilters
```

```json
{
  "filters": {
    "volume": 1.0,
    "equalizer": [
      {"band": 0, "gain": 0.15}
    ],
    "timescale": {
      "speed": 1.1,
      "pitch": 1.0,
      "rate": 1.0
    }
  }
}
```

`filters.volume` is a floating-point multiplier. Top-level `volume` is an integer player volume.

### Voice

```json
{
  "voice": {
    "token": "<discord-voice-token>",
    "endpoint": "example.discord.media:443",
    "sessionId": "<discord-voice-session-id>",
    "channelId": "123456789012345678"
  }
}
```

| Field | Discord source |
|---|---|
| `token` | `VOICE_SERVER_UPDATE.token` |
| `endpoint` | `VOICE_SERVER_UPDATE.endpoint` |
| `sessionId` | `VOICE_STATE_UPDATE.session_id` |
| `channelId` | `VOICE_STATE_UPDATE.channel_id` |

Current v4 documentation requires all four values when updating voice. `channelId` can be nullable in returned voice state, but must be non-null when supplied for connection.

The URL `sessionId` is the **Lavalink session ID**. `voice.sessionId` is the **Discord voice session ID**.

[Lavalink REST — Update Player](https://lavalink.dev/api/rest.html#update-player) · [Voice State](https://lavalink.dev/api/rest.html#voice-state) · [Filters](https://lavalink.dev/api/rest.html#filters)

---

## 5. WebSocket — `/v4/websocket`

### Handshake

```http
GET /v4/websocket HTTP/1.1
Authorization: <password>
User-Id: 123456789012345678
Client-Name: my-client/1.0.0
Session-Id: <previous-lavalink-session-id>
```

| Header | Required | Value |
|---|:---:|---|
| `Authorization` | Yes | Raw Lavalink password |
| `User-Id` | Yes | Discord bot user ID |
| `Client-Name` | Yes | `NAME/VERSION` |
| `Session-Id` | No | Previous Lavalink session to resume |

Use `ws://` or `wss://` as appropriate. Lavalink v4 playback commands use REST. WebSocket messages below are server → client.

### `op: "ready"`

```json
{
  "op": "ready",
  "resumed": false,
  "sessionId": "abcdef123456"
}
```

- Store the returned `sessionId`.
- `resumed` reports whether the previous session was successfully resumed.
- Session resumption must be configured through the REST session update endpoint.

### `op: "stats"`

```json
{
  "op": "stats",
  "players": 10,
  "playingPlayers": 4,
  "uptime": 3600000,
  "memory": {
    "free": 100000000,
    "used": 200000000,
    "allocated": 300000000,
    "reservable": 1000000000
  },
  "cpu": {
    "cores": 8,
    "systemLoad": 0.12,
    "lavalinkLoad": 0.05
  },
  "frameStats": {
    "sent": 12000,
    "nulled": 0,
    "deficit": -2
  }
}
```

- `uptime` is milliseconds.
- Memory values are bytes.
- CPU loads are floating-point values.
- `frameStats` may be `null` when there are no players.
- `frameStats` is omitted from REST `/v4/stats`.
- `deficit` is signed and may be negative.

### `op: "playerUpdate"`

```json
{
  "op": "playerUpdate",
  "guildId": "123456789012345678",
  "state": {
    "time": 1700000000000,
    "position": 42000,
    "connected": true,
    "ping": 24
  }
}
```

| Field | Meaning |
|---|---|
| `guildId` | Discord guild snowflake string |
| `state.time` | Unix epoch milliseconds |
| `state.position` | Track position in milliseconds |
| `state.connected` | Discord voice connection status |
| `state.ping` | Voice server latency in ms, `-1` when unavailable |

### `op: "event"`

Common envelope:

```json
{
  "op": "event",
  "type": "TrackStartEvent",
  "guildId": "123456789012345678",
  "track": {}
}
```

Here `track` represents the complete REST `Track` object.

| Exact `type` | Additional fields beyond `op`, `type`, `guildId` |
|---|---|
| `TrackStartEvent` | `track: Track` |
| `TrackEndEvent` | `track: Track`, `reason: TrackEndReason` |
| `TrackExceptionEvent` | `track: Track`, `exception: Exception` |
| `TrackStuckEvent` | `track: Track`, `thresholdMs: integer` |
| `WebSocketClosedEvent` | `code: integer`, `reason: string`, `byRemote: boolean` |

#### TrackEndReason

| JSON value | Meaning | May start next |
|---|---|:---:|
| `"finished"` | Normal completion | Yes |
| `"loadFailed"` | Playback loading failed | Yes |
| `"stopped"` | Explicit stop | No |
| `"replaced"` | Another track replaced it | No |
| `"cleanup"` | Player cleanup | No |

#### TrackExceptionEvent

```json
{
  "op": "event",
  "type": "TrackExceptionEvent",
  "guildId": "123456789012345678",
  "track": {},
  "exception": {
    "message": "Playback failed",
    "severity": "common",
    "cause": "java.lang.RuntimeException: ...",
    "causeStackTrace": "..."
  }
}
```

#### TrackStuckEvent

```json
{
  "op": "event",
  "type": "TrackStuckEvent",
  "guildId": "123456789012345678",
  "track": {},
  "thresholdMs": 10000
}
```

#### WebSocketClosedEvent

```json
{
  "op": "event",
  "type": "WebSocketClosedEvent",
  "guildId": "123456789012345678",
  "code": 4014,
  "reason": "Disconnected",
  "byRemote": true
}
```

This event describes the **Discord voice WebSocket** closing. It does not indicate that the client's Lavalink control WebSocket closed.

[Lavalink WebSocket — Headers and opcodes](https://lavalink.dev/api/websocket.html) · [Events](https://lavalink.dev/api/websocket.html#events)

---

## 6. Rust implementation pitfalls

| Pitfall | Correct handling |
|---|---|
| Standard UTF-8 decoder | Implement Java modified UTF-8 or use a compatible Java CESU-8 codec. |
| NUL character | Encode as `C0 80`. |
| Emoji and supplementary characters | Encode UTF-16 surrogate pairs as six modified UTF-8 bytes. |
| Unpaired Java surrogates | Rust `String` cannot represent them losslessly. Preserve raw bytes or UTF-16 units if required. |
| String length | Count modified UTF-8 bytes and reject lengths above `u16::MAX`. |
| Header signedness | Parse as `u32`, mask with `0x3FFF_FFFF`. |
| Legacy v1 | Consume a version byte only when the version flag is set. |
| Track position | Read the final eight bytes of the declared message payload. |
| Source-specific metadata | Preserve opaque bytes between `sourceName` and `position`. |
| Nullable text | Distinguish `None` from `Some("")`. |
| Base64 query parameters | Percent-encode `+`, `/`, and `=`. |
| PATCH null semantics | Represent omitted, explicit null, and supplied values separately. |
| JSON casing | Use `camelCase` fields and preserve exact event names. |
| Discord snowflakes | Serialize as JSON strings. |
| Negative sentinel values | Use signed types for `selectedTrack`, `ping`, and `deficit`. |
| Track duration | Use `i64`; live streams may use `i64::MAX`. |
| Unknown protocol additions | Allow unknown fields and handle unknown event types gracefully. |
| Malformed binary input | Use checked arithmetic, bounded reads, and validated offsets. |

### Serde patterns

```rust
#[derive(serde::Deserialize)]
#[serde(tag = "loadType", content = "data")]
enum LoadResult {
    #[serde(rename = "track")]
    Track(Track),

    #[serde(rename = "playlist")]
    Playlist(Playlist),

    #[serde(rename = "search")]
    Search(Vec<Track>),

    #[serde(rename = "empty")]
    Empty(EmptyObject),

    #[serde(rename = "error")]
    Error(Exception),
}

#[derive(serde::Deserialize)]
struct EmptyObject {}
```

Use a struct for `EmptyObject` so it deserializes `{}`.

```rust
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerState {
    time: i64,
    position: i64,
    connected: bool,
    ping: i64,
}
```

For outgoing PATCH requests:

```rust
#[derive(serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct TrackUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    encoded: Option<Option<String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    identifier: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    user_data: Option<serde_json::Map<String, serde_json::Value>>,
}
```

| Rust `encoded` value | Serialized JSON |
|---|---|
| `None` | Field omitted |
| `Some(None)` | `"encoded": null` |
| `Some(Some(value))` | `"encoded": "<value>"` |

Enforce `encoded`/`identifier` exclusivity before serialization. For incoming JSON, ordinary nested `Option` deserialization collapses missing and null values. Use a custom deserializer or `serde_with::rust::double_option` when the distinction matters.
