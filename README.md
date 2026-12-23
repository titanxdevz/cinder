# Cinder

<img align="right" src="branding/cinder.svg" width="150" alt="Cinder logo">

A standalone audio sending node compatible with the Lavalink v4 API, written in Rust.

Powered by [Symphonia](https://github.com/pdeljanov/Symphonia), [Rubato](https://github.com/HEnquist/rubato), [libopus](https://opus-codec.org/), and [davey](https://crates.io/crates/davey). Sends Discord voice audio directly without requiring a JVM or `yt-dlp`.

> [!NOTE]
> Cinder is not trying to claim it replaces Lavalink — it's just an early, personal experiment to build a lighter, faster audio node in Rust. The project has just started, so things may break. If you run into any bugs or errors, please [open an issue](https://github.com/titanxdevz/cinder/issues/new/choose) with logs and I'll fix it.

## Getting started

* Copy [`cinder.example.toml`](cinder.example.toml) to `cinder.toml` and set a strong `server.password`.
* Run `./target/release/cinder doctor` to check `libopus`, DNS, DAVE, and SSRF settings.
* Connect any Lavalink v4 client (see [Client Compatibility](#client-compatibility)).
* Review [Release Verification](docs/audits/PLAYER_QUALITY_RELEASE.md) and [Quality Audit](docs/audits/PLAYER_QUALITY_AUDIT.md) for current test coverage and known limits.

<details>
<summary>Table of Contents</summary>

- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
- [Client Compatibility](#client-compatibility)
- [Sources](#sources)
- [Configuration](#configuration)
- [Hardware Support](#hardware-support)
- [Benchmarks](#benchmarks)
- [Changelog](#changelog)
- [Versioning policy](#versioning-policy)
- [License](#license)

</details>

## Features

* Support for [DAVE](https://daveprotocol.com) E2EE via `davey`
* Native Symphonia + Rubato + `libopus` audio pipeline with Opus passthrough
* Low CPU and memory footprint
* Built-in YouTube InnerTube (search, videos, playlists, Radio mix) without `yt-dlp`
* Built-in JioSaavn, Deezer, Spotify, SoundCloud, and HTTP sources
* SponsorBlock segment API helper and LRCLIB synced lyrics endpoint
* Volume, 15-band equalizer, stereo-linked limiter, and built-in filter presets
* Seeking and Lavalink v4 event system (`TrackStart`, `TrackEnd`, `TrackException`, `TrackStuck`, `WebSocketClosed`)
* Lavalink v4 REST API, WebSocket, session resuming, and binary track codec (v1/v2/v3)
* Multi-tenant API keys (`[[tenants]]`) and live config reload (`POST /v4/config/reload`)
* HTTP SSRF protection (`allow_private_http = false` by default)
* Prometheus metrics (`/metrics`)
* Docker image and `cinder doctor` diagnostics

## Requirements

* Rust toolchain (edition 2021) to build from source.
* `pkg-config` and `libopus` development headers (`libopus-dev` on Debian/Ubuntu) at build time.
* `libopus0` and `ca-certificates` at runtime.

> [!NOTE]
> `yt-dlp` is **not** required. YouTube search, playback, playlists, and Radio mix use the built-in InnerTube client.

> [!NOTE]
> `ffmpeg` is optional at runtime and only needed if you want `cinder doctor` to report it present or use legacy fallback paths.

## Installation

### From source

```shell
git clone https://github.com/titanxdevz/cinder.git
cd cinder
cp cinder.example.toml cinder.toml
cargo build --locked --release
./target/release/cinder serve --config cinder.toml
```

### Using Docker

```shell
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

## Client Compatibility

Cinder implements the Lavalink v4.0.8 REST and WebSocket protocol. Tested live with `lavalink-client` on Flixo Canary; other v4 clients are expected to work on standard endpoints.

| Client | Language | Lavalink v4 | Status |
| :--- | :--- | :--- | :--- |
| [lavalink-client](https://github.com/Tomato6966/lavalink-client) | TypeScript | Yes | Tested live |
| [Shoukaku](https://github.com/Deivu/Shoukaku) | TypeScript | Yes | Best-effort |
| [Kazagumo](https://github.com/Takiyo0/Kazagumo) | TypeScript | Yes | Best-effort |
| [Riffy](https://github.com/riffy-team/riffy) | TypeScript | Yes | Best-effort |
| [Wavelink](https://github.com/PythonistaGuild/Wavelink) | Python | Yes | Best-effort |
| [Pomice](https://github.com/cloudwithax/pomice) | Python | Yes | Best-effort |
| [Lavalink.py](https://github.com/devoxin/lavalink.py) | Python | Yes | Best-effort |
| [DisGoLink](https://github.com/disgoorg/disgolink) | Go | Yes | Best-effort |
| [lavalink-rs](https://gitlab.com/vicky5124/lavalink-rs) | Rust | Yes | Best-effort |

## Sources

| Source | Prefix | URL support | Notes |
| :--- | :--- | :--- | :--- |
| YouTube / Music | `ytsearch:`, `ytmsearch:` | `youtube.com`, `youtu.be`, `list=` | Built-in InnerTube + Radio mix |
| JioSaavn | `jssearch:` | `jiosaavn.com`, `saavn.com` | Public JSON API, no key |
| Deezer | `dzsearch:` | `deezer.com` | Public API with ISRC, no key |
| Spotify | `spsearch:` | `open.spotify.com`, `spotify:` | Optional client credentials; oEmbed fallback |
| SoundCloud | `scsearch:` | `soundcloud.com` | Public oEmbed resolution |
| HTTP | — | `http://`, `https://` | SSRF-guarded by default |
| Lyrics | — | `GET /v4/lyrics?track=...&artist=...` | LRCLIB plain and synced LRC |

## Configuration

See [`cinder.example.toml`](cinder.example.toml) for all options. Environment variables override file values:

* `CINDER_HOST` — bind address (default `0.0.0.0`)
* `CINDER_PORT` — listen port (default `2333`)
* `CINDER_PASSWORD` — admin password (required, non-empty)
* `CINDER_ALLOW_PRIVATE_HTTP=1` — disable the HTTP SSRF guard (local testing only)

Reload configuration without restarting using `POST /v4/config/reload` with the admin password.

## Hardware Support

| Operating System | Architecture | Status |
| :--- | :--- | :--- |
| linux | x86-64 | Officially tested & CI built |
| linux | aarch64 | Best-effort |
| macOS | x86-64 / arm64 | Best-effort |
| Windows | x86-64 | Best-effort (requires `libopus`) |

## Benchmarks

```shell
./target/release/cinder bench --players 500 --duration-ms 1000
cargo run --release --example quality_bench -- --seconds 3 --concurrency 1,10,25,50 --burst-frames 30
```

Measured on Linux x86-64 (`rustc 1.100.1`, stripped thin-LTO release build):

* **Binary size:** `5.42 MB` (5,681,864 bytes)
* **Idle RSS:** `5.04 MB`
* **RSS @ 500 simulated player actors:** `7.82 MB` (`5.70 KB` delta / player)
* **Spawn time (500 actors):** `1.70 ms`
* **20 ms frame jitter (25,000 ticks):** avg `350.4 us` · p50 `253 us` · p95 `1036 us` · p99 `1339 us`

> [!NOTE]
> `cinder bench` measures simulated player-actor scheduling overhead, not live multi-guild decoding or listener-side network jitter. See [`docs/audits/PLAYER_QUALITY_RELEASE.md`](docs/audits/PLAYER_QUALITY_RELEASE.md) for details.

## Changelog

Please see [here](CHANGELOG.md).

## Versioning policy

Cinder follows [Semantic Versioning](https://semver.org/):

```text
MAJOR  breaking API or config changes
MINOR  backwards-compatible features
PATCH  bug fixes
```

The implemented Lavalink wire version is reported via `GET /version` (`4.0.8`).

## Contributing & Security

* Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request. PRs must follow Conventional Commits and the PR template.
* Report security issues privately via [GitHub Security Advisories](https://github.com/titanxdevz/cinder/security/advisories/new) — see [SECURITY.md](SECURITY.md).

## License

MIT — see [LICENSE](LICENSE).

## Playback options in 0.2.0

- Set `normalize_volume = true` under `[lavalink]` for gradual RMS gain adjustment before user volume and EQ. This costs an Opus decode/encode when passthrough would otherwise apply. The default is off.
- To request a handoff, POST a JSON string containing the next encoded track to `/v4/sessions/{sessionId}/players/{guildId}/next` with admin authorization. POST JSON `null` to cancel. One slot per worker accepts non-live YouTube and supported metadata tracks. Use a current track of known length. A seek, stop or replacement clears the slot.
- HTTP 202 means queued for processing. Preparation begins in the final eight seconds. The worker can continue on the next frame if preparation finishes in time. Watch track events and keep a fallback for late requests or provider failures. Avoid issuing a second play on the previous track's end event. The existing effects crossfade applies to mix changes only.
- For regular YouTube playlist URLs, append `&offset=0&limit=25` to the loadtracks query with a URL-encoded identifier. This limits track encoding within the returned provider page. Subsequent provider continuation pages are outside this window.
- Library users can implement `cinder::sources::matching::MatchPlugin` and call `matching::register` once before serving. Custom scoring skips the built-in cache.
- With metrics enabled, `/dashboard` and `/metrics` are public on the server listener. Restrict access at the reverse proxy. YouTube opens include preloads. Profile failures count individual attempts.
- The optional [systemd unit](deploy/cinder.service) uses `/usr/local/bin/cinder` and reads credentials from `/etc/cinder/cinder.toml`. Configure a private listener and a strong password. Use a single process manager. A process restart requires clients to re-establish sessions.
