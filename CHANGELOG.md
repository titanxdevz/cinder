# Changelog

All notable changes to **Cinder** are documented in this file.

## [0.1.0] - 2026-12-21

### Added
- **Lavalink v4 protocol layer** (`src/protocol/`): binary track codec (v1/v2/v3, Java modified UTF-8), REST DTOs, WebSocket events, and filter definitions.
- **Axum server & session manager** (`src/api/`, `src/session/`): constant-time multi-tenant `Authorization`, hot-reload (`POST /v4/config/reload`), WebSocket resuming, serialized player mutations, Prometheus `/metrics`, `GET /v4/health`, `GET /v4/presets`, and `GET /v4/lyrics`.
- **Native audio pipeline** (`src/audio/`): Symphonia decoding, Rubato resampling, Opus passthrough + `libopus` encoding, float PCM DSP (volume, 15-band EQ), stereo-linked limiter, 20 ms crossfade, bounded prefill/buffering, and drift-compensated 20 ms pacing.
- **Live Discord Voice v8 & DAVE E2EE** (`src/voice/`): `davey` MLS handshake/transitions, UDP IP discovery, `aead_xchacha20_poly1305_rtpsize` RTP sealing, heartbeat RTT & ACK watchdog, and loopback playback integration test.
- **Built-in sources** (`src/sources/`): native YouTube InnerTube (search, video, playlists, Radio mix), JioSaavn, Deezer, Spotify, SoundCloud, direct HTTP (with SSRF guard), SponsorBlock, and LRCLIB synced lyrics.
- **Tooling & QA**: `cinder doctor`, `cinder bench`, `examples/quality_bench.rs`, `scripts/smoke-test.sh`, multi-stage `Dockerfile`, and full GitHub Actions CI/Security/Release/PR-Format-Guard workflows.
