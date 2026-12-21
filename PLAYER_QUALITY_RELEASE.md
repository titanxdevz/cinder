# Cinder and Flixo Canary • release verification

21 December 2026 · Cinder release deployed at 08:41 UTC · Flixo resumed the session at 08:43 UTC

The code changes apply to Cinder and Flixo Canary. No other bot was restarted. The current build is online. The tests below do not establish listener-side quality or long-run capacity.

## Autoplay incident

The Radio query for xtJcd3xPJn4 returned no candidates before this release. Flixo then searched for the exact title. The first five matches were different uploads of Chaap Tilak. The original exclusion set only compared IDs.

Cinder now requests a YouTube Radio mix using the next endpoint, reads playlist panel entries and excludes the seed and duplicate IDs. Flixo additionally checks normalized titles, compact titles, ISRC when available, the last track, queue, history and other picks in the batch. Its fallback searches for artist material. A per-player guard prevents overlapping searches, and the result is discarded if autoplay was disabled or a user queued a track. Confirmation buttons acknowledge before changing state and handle expired responses.

The deployed endpoint returned 24 candidates. The deployed selection function was exercised with those results in a test player. It chose Ishq Sufiyana, Ye Tune Kya Kiya, Ishq De Fanniyar, Barbaad and Mann Mera. This was a selection test, with no songs added to a real guild. Titles and ISRC are heuristics. Alternate spellings may escape matching, and unrelated songs with identical titles may be excluded.

## Audit closure record

IDs follow PLAYER_QUALITY_AUDIT.md. Verification describes the tests actually performed.

| IDs | Changes | Remaining limits |
|---|---|---|
| 01–02 | Count 20 ms on successful media sends, freeze on startup and buffering, complete on worker EOF or endTime. | Local test delivered ten packets for a 200 ms endTime, then five silence frames and one finished event. Position follows local sends, not listener receipt. |
| 03–05 | Report startup and read failure, stuck, gateway close and actual connection state. Measure heartbeat RTT. | Flixo handles reconnect. Forced remote gateway failures and every upstream failure mode have not been tested live. |
| 06–07 | Serialize player REST mutations, reject stale worker and playback generations, and delegate Cinder queue advancement to lavalink-client. | A slow identifier lookup can delay a subsequent stop. Actual queue recovery under simultaneous node failure remains to be observed. |
| 08–10 | Float PCM through mix and EQ, stereo-linked sample limiter at 0.89, 20 ms control crossfade, effective volume and EQ validation. | Sample ceiling is before lossy encoding, not a true-peak guarantee. Other Lavalink effects are explicitly unsupported. |
| 11–14 | Bounded configurable buffering, timed prefill, refill after underrun, 16 s source deadline, one seekable retry, range consistency and ETag checks. Catalog sources use a matching YouTube result when available. | Default prefill 140 ms, queue 800 ms. Metadata matching can fail or select a different recording. No dedicated HLS/DASH support. |
| 15–18 | Clear speaking and emit a silence tail on idle transitions, stage and write timeouts, ACK watchdog, mode and channel validation, fair scheduling and repeated UDP error handling. | Local gateway simulation tested endTime and silence. Real DAVE room transitions require live validation. |
| 19–20 | Actual wake times, send-gap and UDP error counters, WebSocket frame stats, immediate state transitions and periodic five-second updates. | Counters are sender-side. Frame deficit is based on missed ticks. |
| 21–22 | Coalesce redundant traffic, retain blocked lifecycle events, retry flush, force resync on backlog exhaustion and conditionally remove expired sessions. | Bounded queues cannot guarantee delivery through arbitrary outages. |
| 23–24 | Limit blocking decoders to 128, release seekable readers after a minute paused, and apply buffer, quality and watchdog settings. | Admission cap is a resource guard, not a measured safe concurrent player count. |
| 25–26 | Configurable stereo Opus VBR, default 96 kb/s and complexity 10. Explicitly reject unsupported multichannel inputs. | No blind FEC or bitrate increase. Multichannel downmix is unavailable. |
| 27–28 | Validate seek and endTime, clear inherited pause on replacement, prime the Opus decoder when switching to processing, crossfade changed mixes. | Exact sub-frame gapless transitions and subjective clicks need listening tests. |
| 29–30 | Prefer passthrough when eligible, otherwise rank direct audio by rate. Added an OpenCode-assisted synthetic encoder benchmark. | First successful provider profile still wins. A 24-hour soak and full multi-guild media load test have not been run. |

## Tests and deployment

- 107 Rust tests passed. One network test was run separately and passed. It decoded five seconds from the beginning and another five seconds from a 30-second seek.
- Local voice integration used synthetic WAV over HTTP, WebSocket signaling, loopback UDP discovery, RTP transport and Opus decoding. DAVE handshake behavior was tested separately.
- 1,000 create/play/destroy/disconnect cycles passed in the session manager. These cycles did not connect to Discord.
- Flixo TypeScript check, autoplay regression tests, live Radio candidate selection and simulated confirm/cancel/expired interactions passed.
- OpenCode generated the benchmark before its free quota was exhausted. The benchmark was compiled and rerun locally against the updated release code. At 1, 10, 25 and 50 streams for three seconds each, there were zero missed deadlines and zero encoding errors over 12,900 paced frames. Worst wake latency p99 was 3.579 ms. This measures synthetic PCM encoding only.
- Cinder and Flixo Canary were restarted through PM2. The running Cinder executable matched the release binary. Flixo reconnected and resumed its session. No listener playback was observed during the final check.

## Reproduction

Run in the Cinder repository.

```sh
cargo test --locked
cargo test --locked --lib youtube_pcm_to_opus -- --ignored --nocapture
cargo run --release --example quality_bench -- --seconds 3 --concurrency 1,10,25,50 --burst-frames 30
```

Run in the Flixo Canary repository after building the updated modules.

```sh
node scripts/test-autoplay.cjs
node_modules/.bin/tsc --noEmit --skipLibCheck
```
