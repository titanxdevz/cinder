# Cinder Independent Code Audit

> **Audit tools:** `codex exec -s read-only` (completed, `gpt-6.3-astra`, 39,600 tokens) + direct spot-check of `src/sources/mod.rs`, `src/config.rs`, and `src/protocol/rest.rs`.
> **Note on OpenCode:** `/root/.bun/bin/opencode run` (`deepseek-v4.1-flash-free`) read the codebase (871 lines of tool output) but stalled before producing its final summary after 180s+, so it was terminated. All findings below are from the completed Codex audit and direct source verification.
> **Scope:** Static read-only review of `/root/cinder/src/` (~7,004 LOC). No source files were modified.

**Headline architectural finding:** The REST player simulates playback state (wall-clock position advancement + synthetic `connected = true` from non-empty strings) without wiring `src/audio/` (FFmpeg/DSP/pacer) or `src/voice/` (Gateway v8/UDP/crypto/DAVE) into live player workers.

---

## Critical

### C1. Unicode identifiers can abort the entire release server (VERIFIED)
- **Locations:** `src/sources/mod.rs:101-117`, `src/sources/mod.rs:192-195`, `src/sources/mod.rs:253-257`, `Cargo.toml:29-34`
- **Detail:** `strip_prefix_ignore_ascii_case` slices `s[..prefix.len()]` and `is_host_or_sub` slices `host[host.len() - domain.len()..]` without checking UTF-8 char boundaries. A multibyte UTF-8 character straddling the byte index panics. With `panic = "abort"` in `[profile.release]`, an authenticated request terminates the entire process (e.g., `"aaaaaaaaaé"` against `"ytmsearch:"`).
- **Fix:** Use `s.get(..prefix.len())`, `as_bytes()` comparisons (ASCII case-insensitive), or a proper URL parser.

### C2. Playback and Discord Voice are disconnected from the server
- **Locations:** `src/session/player.rs:47-70,134-155,178-193`, `src/session/manager.rs:271-284`, `src/api/mod.rs:148-168`
- **Detail:** `PATCH /v4/sessions/{sessionId}/players/{guildId}` stores track metadata, emits `TrackStartEvent`, advances position from `Instant::elapsed()`, and marks `connected = true` solely from three non-empty voice strings. No worker starts FFmpeg, processes PCM, encodes Opus, connects to Discord Voice Gateway v8, runs UDP IP discovery, or sends encrypted RTP.
- **Fix:** Wire a per-player async worker with explicit lifecycle management. Derive `connected`, `position`, `ping`, and events from actual transport and decoder state.

---

## High

### H1. HTTP source permits unrestricted SSRF
- **Locations:** `src/sources/mod.rs:78-83,126-139`, `src/sources/http.rs:14-30`, `src/api/mod.rs:125-128`
- **Detail:** Arbitrary `http://`/`https://` identifiers go directly to `reqwest::Client::head()` with redirects enabled and no destination IP filtering. Authenticated callers can probe loopback, RFC1918, or metadata endpoints; response headers/errors leak metadata.
- **Fix:** Validate resolved IP addresses (IPv4 + IPv6, private/loopback/link-local/metadata) on initial request and every redirect, or restrict via explicit outbound allowlist.

### H2. Missing config silently falls back to default password; empty password bypasses auth (VERIFIED)
- **Locations:** `src/config.rs:75-77,151-175`, `src/api/mod.rs:50-56`
- **Detail:** Passing an explicit `--config` path that does not exist silently returns `Config::default()` (`0.0.0.0`, password `youshallnotpass`). If `server.password` is empty (`""`), a missing `Authorization` header (which defaults to `""`) matches it.
- **Fix:** Return an error when an explicitly specified config file is missing, and reject empty passwords at startup.

### H3. Unbounded `yt-dlp` subprocess concurrency and output buffering
- **Locations:** `src/sources/youtube.rs:49-61,70-86`
- **Detail:** Each request can spawn a separate `yt-dlp` process with `cmd.output()` buffering full stdout/stderr into memory and no playlist entry limit.
- **Fix:** Add a shared `tokio::sync::Semaphore`, bounded streaming output reader, and max playlist cap.

### H4. Unbounded global sessions/players and arbitrary resume timeout
- **Locations:** `src/session/manager.rs:121-132,169-183,223-235`, `src/api/ws.rs:75-85`
- **Detail:** `max_players_per_session` is enforced, but total sessions and total players are unbounded. Clients can set arbitrary `u64` resume timeouts via `PATCH /v4/sessions/{sessionId}`.
- **Fix:** Add global session/player limits and cap `timeout` server-side.

### H5. Resuming an active session can disconnect its replacement
- **Locations:** `src/session/manager.rs:62-65,148-164,188-200`, `src/api/ws.rs:107,130-131`
- **Detail:** An already-connected session can be resumed, replacing its `mpsc::Sender`. When the displaced old socket exits, it calls `disconnect(session_id)`, clearing the *new* socket's sender and marking the session disconnected.
- **Fix:** Tag each connection with a monotonic generation ID and only clear/disconnect if the exiting connection still owns the current generation.

### H6. Tracks never finish or emit `TrackEndEvent` at duration/`endTime`
- **Locations:** `src/session/player.rs:47-70,147-165`, `src/session/manager.rs:313-325`
- **Detail:** Position clamps at `end_time` or `length`, but the track stays assigned, `is_playing()` stays `true`, and `TrackEndEvent { reason: finished }` is never emitted. An `endTime` greater than track length also overrides the natural track end.
- **Fix:** Track completion in the player loop/sweeper, use `min(end_time, length)` when non-stream, clear finished tracks, and emit exactly one `TrackEndEvent`.

### H7. DAVE E2EE is a state machine without an MLS/media encryption provider
- **Locations:** `src/voice/dave.rs:36-52,135-150,205-230`, `src/voice/gateway.rs:69-77`
- **Detail:** Defaults to DAVE version 0; `confirm_mls_epoch()` flips state to `Ready` without installing/verifying MLS keys; close code `4017` has no gateway handler wiring.
- **Fix:** Integrate a real DAVE/MLS provider (e.g., `davey` once added) and gate `is_e2ee_ready()` on actual installed key material.

---

## Medium

| ID | Issue | Location | Fix |
|---|---|---|---|
| **M1** | `LoadResult::Empty` serializes as `{"loadType":"empty"}` without `"data": {}` (verified in `src/protocol/rest.rs:84`; Lavalink v4 docs expect `data: {}` or `null` depending on client — note `SPEC_NOTES.md` §2 specifies `{}`). | `src/protocol/rest.rs:79-90,391-392` | Custom `Serialize`/`Deserialize` or `Empty(EmptyObject {})` so `data: {}` is emitted and `{}`/`null` accepted. |
| **M2** | WebSocket handshake makes `Client-Name` optional and does not validate `NAME/VERSION` or numeric `User-Id`. | `src/api/ws.rs:42-72` | Require `Client-Name` and validate snowflake `User-Id`. |
| **M3** | No periodic `playerUpdate` broadcast (only emitted during `PATCH`). | `src/session/player.rs:190-193`, `src/api/mod.rs:150-168` | Add configurable `playerUpdate` tick in the background task. |
| **M4** | WS `stats` omits `frameStats` (required in WS, `null` when no players); `lavalinkLoad` duplicates `systemLoad`. | `src/api/metrics.rs:49-64`, `src/protocol/rest.rs:184-193` | Separate REST vs WS `Stats` serialization and track real process CPU load. |
| **M5** | Deprecated v4 top-level PATCH `encodedTrack` / `identifier` silently ignored (incl. `encodedTrack: null` stop). | `src/protocol/rest.rs:282-302`, `src/api/routes.rs:251-324` | Optionally deserialize with double-option and normalize into `track`. |
| **M6** | Player `volume` > 1000 is silently clamped; filter ranges (EQ band/gain, timescale <= 0) unvalidated. | `src/session/player.rs:169-180`, `src/protocol/filters.rs:5-60` | Validate ranges and return 400 `ErrorResponse`. |
| **M7** | `/v4/info` advertises 10 filters, but DSP implements only volume, 15-band EQ, and combined linear timescale resampling. | `src/api/routes.rs:73-87`, `src/audio/dsp.rs:42-46,245-290` | Advertise only implemented filters or implement remaining DSP stages. |
| **M8** | Decoded binary track `position` is discarded on `PATCH` when `req.position` is omitted (resets to 0). | `src/protocol/track.rs:158-175`, `src/session/player.rs:147-149` | Default to `new_track.info.position` when `req.position` is `None`. |
| **M9** | Truncated binary tracks with `< 8` bytes after `sourceName` silently substitute `position = 0`. | `src/protocol/track.rs:156-168` | Return `UnexpectedEof` when fewer than 8 bytes remain. |
| **M10** | `build_track()` logs encoding error (>65,535 modified UTF-8 bytes) and returns a successful `Track` with `encoded: ""`. | `src/sources/mod.rs:170-184` | Return `LoadResult::Error` instead of an empty encoded string. |
| **M11** | `VoiceCipher` increments 32-bit nonce counter with `wrapping_add(1)` (risk of nonce reuse under same key). | `src/voice/crypto.rs:119-123,145-148,207-210` | Use checked increment and refuse sealing before wrapping. |
| **M12** | `VoiceCipher` seal always writes/authenticates fixed 12-byte RTP header, while open handles variable CSRC/extension header length. | `src/voice/crypto.rs:69-80,139-164,179-193` | Serialize/authenticate full variable header or reject CSRC/ext on seal. |
| **M13** | UDP IP discovery has no timeout/retry and does not verify returned SSRC matches request. | `src/voice/udp.rs:80-86,111-113` | Wrap in `tokio::time::timeout` with retry and validate SSRC. |
| **M14** | DAVE `execute_transition()` accepts mismatched transition IDs and grows `ready_transitions` without draining. | `src/voice/dave.rs:182-201` | Reject unknown IDs without mutating state and remove consumed entries. |

---

## Low

| ID | Issue | Location | Fix |
|---|---|---|---|
| **L1** | `ytmsearch:` ignores `_music` flag and uses standard YouTube search. | `src/sources/mod.rs:101-111`, `src/sources/youtube.rs:49-56` | Use YTM-specific search or document fallback explicitly. |
| **L2** | `FramePacer` jitter compares scheduled tick instant instead of `Instant::now()` after wake-up. | `src/audio/pacer.rs:185-207` | Sample `Instant::now()` right after awaiting `tick()`. |
| **L3** | Axum `Json`/`Query` extractor rejections bypass `json_error()` envelope. | `src/api/routes.rs:122-125,138,168,240-245` | Use custom rejection mapping to Lavalink `ErrorResponse`. |

---

## Verified Solid

- **Auth middleware coverage:** All `/v4` routes sit behind constant-time `Authorization` check (`src/api/mod.rs:34-42,81-114`).
- **Decode endpoints:** `GET /v4/decodetrack?encodedTrack=...` and `POST /v4/decodetracks` bare string array match spec (`src/api/routes.rs:131-187`).
- **Explicit null clearing & exclusivity:** Nested `track.encoded` / `endTime` distinguish omit vs `null`; simultaneous `encoded` + `identifier` rejected (`src/protocol/rest.rs:254-302,416-428`, `src/api/routes.rs:251-258`).
- **`noReplace` semantics:** Existing playing tracks preserved when `noReplace=true` (`src/session/player.rs:134-148`).
- **WS envelopes:** `ready`, `playerUpdate`, `event`, `sessionId`, `guildId`, and event names match Lavalink v4 (`src/protocol/ws.rs:7-69`).
- **Modified UTF-8 & position:** Correct `U+0000` (`C0 80`) and CESU-8 surrogate pair handling; valid tracks read `position` from the final 8 payload bytes (`src/protocol/track.rs:158-165,229-315`).
- **Subprocess safety:** `yt-dlp` and `ffmpeg` use argument arrays (no shell interpolation) and `kill_on_drop(true)` (`src/sources/youtube.rs:79-86`, `src/audio/pipeline.rs:124-132`).
- **WS queue bounds:** Bounded `mpsc` (256) and bounded disconnect event buffer (128) (`src/session/manager.rs:15-16,75-108`).
- **Core RTP crypto & UDP discovery:** 12-byte header AAD, 4-byte BE nonce prefix zero-padded to 24 bytes, appended counter, and 74-byte discovery packet layout are correct (`src/voice/crypto.rs:145-164,207-210`, `src/voice/udp.rs:39-76`).

*Note: Full Discord Voice v8 live compliance (heartbeat `seq_ack`, RTP seq/timestamp wrapping, Opus framing, DAVE MLS wire interoperability) cannot be verified until the live player worker integrates `src/voice/`.*
