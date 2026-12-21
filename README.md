# Cinder

<p>
  <a href="https://github.com/titanxdevz/cinder/actions/workflows/ci.yml"><img src="https://github.com/titanxdevz/cinder/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/titanxdevz/cinder/actions/workflows/security.yml"><img src="https://github.com/titanxdevz/cinder/actions/workflows/security.yml/badge.svg" alt="Security" /></a>
  <a href="https://github.com/titanxdevz/cinder/releases"><img src="https://img.shields.io/badge/Lavalink%20API-v4.0.8-FF6B1A?style=flat-square" alt="Lavalink API v4.0.8" /></a>
  <img src="https://img.shields.io/badge/Rust-2021-E8E2D6?style=flat-square&logo=rust&logoColor=FF6B1A&labelColor=161311" alt="Rust" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-7CC4B8?style=flat-square&labelColor=161311" alt="MIT License" /></a>
</p>

Standalone Lavalink v4-compatible audio node written in Rust. Works with existing Lavalink v4 clients (`lavalink-client`, `shoukaku`, `kazagumo`, `riffy`, `wavelink`, `pomice`, `lavalink-rs`) without a JVM or `yt-dlp`.

---

## Features

- **Drop-in Lavalink v4 API** — REST endpoints, WebSocket ops (`ready`, `stats`, `playerUpdate`, `event`), session resuming, and byte-compatible binary track encoding (v1/v2/v3).
- **Native audio engine** — Symphonia demuxing/decoding, Rubato resampling, Opus passthrough, `libopus` encoding (configurable bitrate/complexity), float PCM mix & 15-band EQ, stereo-linked limiter, and 20 ms crossfade.
- **Discord Voice v8 + DAVE E2EE** — Voice Gateway v8 handshake, UDP IP discovery, `aead_xchacha20_poly1305_rtpsize` transport sealing, and MLS encryption via `davey`.
- **Built-in sources & extras** — YouTube InnerTube (search, videos, playlists, Radio mix), JioSaavn, Deezer, Spotify, SoundCloud, HTTP streams (SSRF-guarded), SponsorBlock, and LRCLIB synced lyrics.
- **Operator tooling** — Multi-tenant API keys (`[[tenants]]`), admin hot-reload (`POST /v4/config/reload`), Prometheus `/metrics`, `cinder doctor`, and `cinder bench`.

## Quick start

### Requirements

- **Build:** Rust toolchain (edition 2021), `pkg-config`, and `libopus` development headers (`libopus-dev` on Debian/Ubuntu).
- **Runtime:** `libopus0` and `ca-certificates` (`ffmpeg` is optional).

### From source

```bash
git clone https://github.com/titanxdevz/cinder.git
cd cinder
cp cinder.example.toml cinder.toml
cargo build --locked --release

./target/release/cinder doctor
./target/release/cinder serve --config cinder.toml
```

### Docker

```bash
docker build -t cinder:local .
docker run --rm -p 2333:2333 \
  -e CINDER_PASSWORD="change-me" \
  cinder:local
```

### CLI

```text
cinder [--config <path>] [COMMAND]

Commands:
  serve                 Start the Lavalink v4 server (default)
  doctor                Check config, libopus, DNS, DAVE, and SSRF guard
  bench [-p N] [-d MS]  Run simulated player memory & frame-pacing benchmark
  version               Print version information
```

## Sources

| Source | Search prefix | URL support | Notes |
| :--- | :--- | :--- | :--- |
| YouTube / Music | `ytsearch:`, `ytmsearch:` | `youtube.com`, `youtu.be`, `list=` | Built-in InnerTube client + Radio mix (`next`) |
| JioSaavn | `jssearch:` | `jiosaavn.com`, `saavn.com` | Public JSON API, no key required |
| Deezer | `dzsearch:` | `deezer.com` (track/album/playlist) | Public API with ISRC, no key required |
| Spotify | `spsearch:` | `open.spotify.com`, `spotify:` URIs | Client credentials optional; oEmbed fallback |
| SoundCloud | `scsearch:` | `soundcloud.com` | Public oEmbed resolution |
| Direct HTTP | — | `http://`, `https://` | SSRF-guarded (`allow_private_http = false`) |
| Lyrics | — | `GET /v4/lyrics?track=...&artist=...` | LRCLIB plain & synced LRC lines |

## Configuration

All options live in `cinder.toml` (see [`cinder.example.toml`](cinder.example.toml)). Environment variables override file values:

- `CINDER_HOST` — bind address (default `0.0.0.0`)
- `CINDER_PORT` — listen port (default `2333`)
- `CINDER_PASSWORD` — admin password (must be non-empty)
- `CINDER_ALLOW_PRIVATE_HTTP=1` — disable the HTTP SSRF guard (local dev only)

Multi-tenant keys can be declared under `[[tenants]]` with per-key `max_players` and `allowed_sources`. Reload changes live without restarting via `POST /v4/config/reload` (admin key required).

## API overview

| Method | Path | Auth | Purpose |
| :--- | :--- | :--- | :--- |
| `GET` | `/version` | Public | Server version (`4.0.8`) |
| `GET` | `/v4/health` | Public | Liveness check & uptime |
| `GET` | `/metrics` | Public* | Prometheus metrics (`server.metrics_enabled`) |
| `GET` | `/v4/websocket` | Required | Lavalink v4 WebSocket (`User-Id`, optional `Session-Id`) |
| `GET` | `/v4/info` | Required | Source managers, filters, and runtime info |
| `GET` | `/v4/stats` | Required | Players, CPU, memory, uptime, frame stats |
| `GET` | `/v4/loadtracks?identifier=...` | Required | Resolve tracks, playlists, or searches |
| `GET` | `/v4/decodetrack?encodedTrack=...` | Required | Decode a base64 track |
| `POST` | `/v4/decodetracks` | Required | Batch decode tracks |
| `GET` | `/v4/presets` | Required | Built-in filter presets |
| `GET` | `/v4/lyrics?track=...&artist=...` | Required | Plain & synced lyrics (LRCLIB) |
| `PATCH` | `/v4/sessions/{sessionId}` | Required | Configure resuming & timeout |
| `GET` | `/v4/sessions/{sessionId}/players` | Required | List active players |
| `GET` | `/v4/sessions/{sessionId}/players/{guildId}` | Required | Get player state |
| `PATCH` | `/v4/sessions/{sessionId}/players/{guildId}` | Required | Update track, seek, volume, pause, filters, voice |
| `DELETE` | `/v4/sessions/{sessionId}/players/{guildId}` | Required | Destroy player |
| `GET` | `/v4/routeplanner/status` | Required | Route planner status |
| `POST` | `/v4/config/reload` | Admin | Hot-reload `cinder.toml` |

## Project layout

```text
.
├── src/
│   ├── api/            # Axum server, auth middleware, REST routes, WebSocket, /metrics
│   ├── audio/          # Symphonia/Rubato pipeline, DSP, limiter, Opus encoder, 20 ms pacer
│   ├── protocol/       # Lavalink v4 REST/WS types, filters, binary track codec
│   ├── session/        # SessionManager, resuming, serialized player state
│   ├── sources/        # YouTube InnerTube, JioSaavn, Deezer, Spotify, SoundCloud, HTTP, LRCLIB
│   ├── voice/          # Voice Gateway v8, UDP discovery, RTP/AEAD crypto, DAVE E2EE worker
│   ├── bench.rs        # Built-in simulated player benchmark
│   ├── config.rs       # TOML + env config loader
│   ├── doctor.rs       # Environment & readiness diagnostics
│   ├── presets.rs      # Built-in filter presets
│   └── resilience.rs   # Per-source circuit breakers
├── examples/           # Synthetic Opus encoder quality benchmark
├── scripts/            # End-to-end smoke test script
├── docs/               # Protocol notes, review findings, and playback audits
├── .github/            # CI, PR format guard, security audit, release workflows & templates
├── cinder.example.toml
└── Dockerfile
```

## Benchmarks

Run locally with the release binary:

```bash
./target/release/cinder bench --players 500 --duration-ms 1000
cargo run --release --example quality_bench -- --seconds 3 --concurrency 1,10,25,50 --burst-frames 30
```

Measured on Linux x86_64 (`rustc 1.100.1`, stripped thin-LTO):

| Metric | Value |
| :--- | :--- |
| Release binary size | `5.42 MB` (5,681,864 bytes) |
| Idle RSS (before spawn) | `5.04 MB` |
| RSS @ 500 simulated player actors | `7.82 MB` (`5.70 KB` delta / player) |
| Spawn time (500 actors) | `1.70 ms` |
| 20 ms frame jitter (25,000 ticks) | avg `350.4 us` · p50 `253 us` · p95 `1036 us` · p99 `1339 us` |

*This measures simulated player-actor scheduling overhead, not live multi-guild decoding or listener-side network jitter. See [`docs/audits/PLAYER_QUALITY_RELEASE.md`](docs/audits/PLAYER_QUALITY_RELEASE.md) for the full verification notes and current limitations.*

## Testing

```bash
cargo test --locked
./scripts/smoke-test.sh
```

## Documentation

- [Release verification & known limits](docs/audits/PLAYER_QUALITY_RELEASE.md)
- [Player quality audit](docs/audits/PLAYER_QUALITY_AUDIT.md)
- [Lavalink playback audit](docs/audits/LAVALINK_PLAYBACK_AUDIT.md)
- [Voice recovery plan](docs/audits/VOICE_RECOVERY_PLAN.md)
- [Lavalink v4 spec notes](docs/SPEC_NOTES.md)
- [Contributing](CONTRIBUTING.md) · [Security Policy](SECURITY.md) · [Changelog](CHANGELOG.md)

## License

[MIT](LICENSE)
