# cinder

<p align="left">
  <a href="https://github.com/titanxdevz/cinder/actions/workflows/ci.yml"><img src="https://github.com/titanxdevz/cinder/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/titanxdevz/cinder/actions/workflows/security.yml"><img src="https://github.com/titanxdevz/cinder/actions/workflows/security.yml/badge.svg" alt="Security" /></a>
  <img src="https://img.shields.io/badge/Lavalink%20API-v4.0.8-FF6B1A?style=flat-square" alt="Lavalink API v4.0.8" />
  <img src="https://img.shields.io/badge/Rust-edition%202021-E8E2D6?style=flat-square&logo=rust&logoColor=FF6B1A&labelColor=161311" alt="Rust" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-7CC4B8?style=flat-square&labelColor=161311" alt="MIT License" /></a>
</p>

Fast, low-memory Lavalink v4-compatible audio server written in Rust — native **Symphonia + Rubato + libopus** audio pipeline, **DAVE E2EE** (`davey`), built-in **YouTube InnerTube**, **JioSaavn**, **Deezer**, **Spotify**, **SoundCloud**, **SponsorBlock**, and **LRCLIB** lyrics with zero `yt-dlp` dependency.

[Contributing](CONTRIBUTING.md) · [Security Policy](SECURITY.md) · [Changelog](CHANGELOG.md) · [Release Verification](PLAYER_QUALITY_RELEASE.md) · [Quality Audit](PLAYER_QUALITY_AUDIT.md)

## Status & Scope

- Implements the Lavalink v4 REST and WebSocket protocol, binary track codec (v1/v2/v3), session resuming, multi-tenant auth, hot-reload config, Prometheus metrics, and serialized player state management.
- Native audio uses **Symphonia** for demuxing/decoding, **Rubato** for rate conversion, and **libopus** for Discord audio (with 20 ms Opus passthrough when eligible, float PCM mix/EQ, stereo-linked limiter, and 20 ms crossfade).
- Voice networking runs **Discord Voice Gateway v8**, UDP IP discovery, RFC 3550 RTP, `aead_xchacha20_poly1305_rtpsize` transport sealing, and **DAVE E2EE** MLS integration via `davey`.
- Built-in sources: HTTP (with SSRF guard), YouTube InnerTube (search, video, playlists, Radio mix), JioSaavn, Deezer, Spotify, SoundCloud, SponsorBlock, and LRCLIB synced lyrics.
- Honest limits and exact test evidence are documented in [PLAYER_QUALITY_RELEASE.md](PLAYER_QUALITY_RELEASE.md).

## Build & Run

Requires a current Rust toolchain, `pkg-config`, and `libopus` development headers (`libopus0` at runtime on Debian/Ubuntu).

```bash
cargo build --locked --release
./target/release/cinder doctor
./target/release/cinder serve
```

CLI options:

```text
cinder [--config <path>] [COMMAND]

Commands:
  serve                         Start the Lavalink v4 server (default)
  doctor                        Check config, binaries, libopus, DNS, DAVE, and SSRF guard
  bench [-p N] [-d MS]          Run memory, spawn, and 20 ms frame-pacing benchmark
  version                       Print version information
```

## Configuration

Copy `cinder.example.toml` to `cinder.toml` (or pass `--config /path/to/cinder.toml`):

```toml
[server]
host = "0.0.0.0"
port = 2333
password = "youshallnotpass"
metrics_enabled = true

[lavalink]
session_timeout_secs = 60
stats_interval_secs = 60
max_players_per_session = 500
buffer_duration_ms = 400
frame_buffer_duration_ms = 5000
opus_encoding_quality = 10
resampling_quality = "HIGH"
track_stuck_threshold_ms = 10000

[sources]
http = true
soundcloud = true
youtube = true
spotify = true
allow_private_http = false
sponsorblock = true
spotify_client_id = ""
spotify_client_secret = ""

[voice]
dave_enabled = true
encryption_mode = "aead_xchacha20_poly1305_rtpsize"
```

Environment variable overrides (take precedence over file values):

| Variable | Config field |
| :--- | :--- |
| `CINDER_HOST` | `server.host` |
| `CINDER_PORT` | `server.port` |
| `CINDER_PASSWORD` | `server.password` |

## Docker

Multi-stage image (`rust:1-slim` builder -> `debian:bookworm-slim` runtime with `libopus0` and `ca-certificates`, running as non-root user `cinder`):

```bash
docker build -t cinder:local .
docker run --rm -p 2333:2333 \
  -e CINDER_PASSWORD="change-me" \
  cinder:local
```

To mount a config file:

```bash
docker run --rm -p 2333:2333 \
  -v "$(pwd)/cinder.toml:/app/cinder.toml:ro" \
  cinder:local
```

## REST & WebSocket Endpoints

Authenticated endpoints require `Authorization: <server.password>`. Missing or invalid tokens return `401`.

| Method | Path | Auth | Description |
| :--- | :--- | :--- | :--- |
| `GET` | `/version` | No | Plain-text Lavalink-compatible version string |
| `GET` | `/v4/health` | No | Health probe (`status`, `version`, `uptimeMs`) |
| `GET` | `/metrics` | No | Prometheus exposition metrics (if `metrics_enabled = true`) |
| `GET` | `/v4/info` | Yes | Server version, source managers, filters, and runtime info |
| `GET` | `/v4/stats` | Yes | Players, playing players, uptime, memory, CPU, and frame stats |
| `GET` | `/v4/presets` | Yes | List built-in audio filter presets |
| `POST` | `/v4/config/reload` | Admin | Hot-reload config from disk without restarting |
| `GET` | `/v4/loadtracks?identifier=...` | Yes | Resolve a URL or search query (`ytsearch:`, `ytmsearch:`, `scsearch:`, `spsearch:`) |
| `GET` | `/v4/decodetrack?encodedTrack=...` | Yes | Decode a single base64 Lavalink v4 track |
| `POST` | `/v4/decodetracks` | Yes | Batch-decode a JSON array of base64 tracks |
| `PATCH` | `/v4/sessions/{sessionId}` | Yes | Update session `resuming` and `timeout` |
| `GET` | `/v4/sessions/{sessionId}/players` | Yes | List players in a session |
| `GET` | `/v4/sessions/{sessionId}/players/{guildId}` | Yes | Get a single player |
| `PATCH` | `/v4/sessions/{sessionId}/players/{guildId}?noReplace=...` | Yes | Update track, position, endTime, volume, paused, filters, or voice state |
| `DELETE` | `/v4/sessions/{sessionId}/players/{guildId}` | Yes | Destroy a player (`204`) |
| `GET` | `/v4/routeplanner/status` | Yes | Route planner status |
| `POST` | `/v4/routeplanner/free/address` | Yes | Unmark a failed address (`204`) |
| `POST` | `/v4/routeplanner/free/all` | Yes | Unmark all failed addresses (`204`) |
| `GET` | `/v4/websocket` | Yes | Lavalink v4 event/stats WebSocket |

## v0.2 Features

- **`cinder doctor`**: CLI diagnostics command to check runtime environment, native audio libraries, and configuration.
- **`GET /v4/health`**: Unauthenticated liveness probe returning `{"status":"ok","version":"4.0.8","uptimeMs":...}`.
- **`GET /v4/presets`**: Authenticated endpoint returning built-in audio filter presets.
- **`POST /v4/config/reload`**: Admin-authenticated hot reload that re-reads the config file and swaps it safely via `RwLock<Config>` without restarting.
- **Multi-tenant `[[tenants]]`**: Define additional API keys in `cinder.toml` with per-tenant `name`, `password`, `max_players`, and `allowed_sources`.
- **SSRF guard**: Direct HTTP track loading resolves DNS before issuing `HEAD` requests and blocks loopback, private, link-local, multicast, unspecified, and IPv4-mapped IPv6 addresses (disable only via `CINDER_ALLOW_PRIVATE_HTTP=1` or `allow_private_http = true`).

## Lavalink v4 Drop-In Notes

- **WebSocket headers:**
  - `Authorization`: must match `server.password`
  - `User-Id`: Discord bot user ID (required)
  - `Client-Name`: optional client identifier
  - `Session-Id`: optional existing session ID to resume
- **Server -> Client WS ops:** `ready` (`resumed`, `sessionId`), `stats`, `playerUpdate`, and `event` (`TrackStartEvent`, `TrackEndEvent`, `TrackExceptionEvent`, `TrackStuckEvent`, `WebSocketClosedEvent`).
- **Track identifiers:** supports `http://`, `https://`, `ytsearch:`, `ytmsearch:`, `scsearch:`, `spsearch:`, and YouTube / SoundCloud / Spotify URLs.
- **Session resuming:** enable via `PATCH /v4/sessions/{sessionId}` with `{ "resuming": true, "timeout": 60 }`. Disconnected sessions stay alive until `timeout` expires.

## Benchmarks

Measured on this Linux VPS (`rustc 1.100.1`, release profile with thin-LTO + strip):

```bash
./target/release/cinder bench --players 500 --duration-ms 1000
```

| Metric | Measured Value |
| :--- | :--- |
| Players | `500` |
| Spawn time | `2.13 ms` |
| RSS before spawn | `4.81 MB` |
| RSS after spawn | `7.64 MB` (`+2.83 MB` delta) |
| RSS delta / player | `5.79 KB` |
| Jitter avg (20 ms, 25,000 ticks) | `429.2 us` |
| Jitter p50 / p95 / p99 / max | `255 us` / `1411 us` / `2364 us` / `2675 us` |
| Release binary size | `5.32 MB` (5,579,104 bytes) |

*Note: simulated player-actor benchmark measures runtime/task/pacing overhead, not live audio decode or Discord UDP load.*

## Smoke Test

After building `./target/release/cinder`:

```bash
./scripts/smoke-test.sh
```

Override defaults with `CINDER_BIN`, `CINDER_TEST_PORT`, and `CINDER_TEST_PASSWORD` if needed.

## License

MIT
