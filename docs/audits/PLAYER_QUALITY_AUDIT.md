# Cinder and Flixo Canary • player quality and stability audit

21 December 2026 · Live observation 08:22–08:25 UTC · Native Rust playback

## Decision

Fix the player clock and terminal events first. Preserve the current 0.75 Flixo volume multiplier while adding headroom before integer conversion. Keep the current packet cadence until receiver measurements justify changing it. Test recovery with a separate canary before expanding traffic.

This audit used the current working tree, live read-only REST queries, outbound packet timestamps and lengths, and separate native decoder tests. No service was restarted or reconfigured. One node, one guild and a short sample cannot establish multi-guild reliability, audible quality at the listener, or absence of bugs.

## Evidence

| Measurement | Result | Interpretation |
|---|---|---|
| Discord voice ready to first packet | 08:22:48.807950 to 08:22:49.948694, 1.141 s | Includes discovery, negotiation and source startup. |
| DAVE ready to first send | 1.031 s | Decoder reported ready 22 ms before the first send. |
| Outbound gateway media traffic | 1,500 datagrams in 30.014 s | Approximately 50 packets/s. Mean UDP payload 293.27 B, maximum 441 B. |
| 1,499 send intervals | Median 19.959 ms, p95 21.175 ms, p99 22.435 ms, maximum 29.036 ms | Six intervals over 25 ms, none over 40 ms. These are intervals, not receiver jitter. Zero capture drops does not measure network loss. |
| First track finish | REST already idle at 08:25:28.289, decoder EOF logged at 08:25:28.773 | The session cleared the track at least 484 ms early. No proof that the listener missed the tail. |
| Next track startup | REST reported 875 ms played at 08:25:30.513. First packet at 08:25:30.927 | Counter led the first send by roughly 1.29 s. Previous EOF to new first packet was 2.154 s, including search and load. |
| Voice health | Heartbeat ACKs approximately every 13.75 s, REST ping -1 | ACK interval is not network RTT. |
| First 30 seconds of Chaap Tilak | 1,500 PCM frames, 2,880,000 stereo channel samples. Native Opus output at 75% used 371,359 bytes, approximately 99.0 kb/s | Independent local encode. The encoder payload and encrypted UDP byte counts measure different stages. |

### Gain experiment

A separate local run decoded the same YouTube ID xtJcd3xPJn4. Each row used the same input. Counts reflect samples that would exceed ±1 after gain and before the DSP hard clamp. RMS is the combined channel sample level after the mix, not LUFS or true peak. A separate source pass found 2,217 samples at either i16 rail before volume processing. That alone cannot locate the original cause of saturation.

| Cinder gain | Approximate Flixo setting with 0.75 multiplier | Over-range samples | Fraction | RMS dBFS |
|---|---:|---:|---:|---:|
| 0.75 | 100 | 0 | 0% | -13.32 |
| 1.00 | 133 | 0 | 0% | -10.82 |
| 1.25 | 167 | 33,789 | 1.17% | -8.99 |
| 1.50 | 200 | 89,010 | 3.09% | -7.62 |

Flixo sets volumeDecrementer to 0.75 in src/structures/Audio.ts:176. The live Cinder value was 75 with empty filters. The 150% Cinder scenario is a stress test, not the observed live level. Reducing volume after conversion cannot recover clipped peaks. Unity gain is required for byte-preserving Opus forwarding. At the current default, Opus sources are decoded and encoded again. The working YouTube source for this song is AAC, so it needs conversion at any volume.

## Findings and proposed fixes

P0 means playback correctness, P1 means reliability or audible quality, and P2 means operational hardening. Observed findings have runtime evidence. Code findings describe the implementation. Risks require targeted reproduction.

| ID | Priority / evidence | Finding and source | Fix and verification |
|---|---|---|---|
| 01 | P0 observed | src/session/player.rs:63–89, 155–175 starts the clock on PATCH and advances by wall time during loading or starvation. | Keep requested, buffering, playing and paused state separate. Derive position from media timestamps or sent samples plus seek base. Verify frozen position before first send and during stalls. |
| 02 | P0 observed | src/session/manager.rs:355–374 and src/voice/worker.rs:508–518 finish independently. A timer can clear a live track. EOF can leave a stream active indefinitely. | Let the worker own EOF, explicit endTime and cancellation. Emit one terminal result per play generation. Keep metadata duration as a watchdog hint. |
| 03 | P0 code | src/voice/worker.rs:310–321, 460–518 logs startup, decoder and send failures without propagating a definitive result. | Report exhausted load with TrackExceptionEvent and one loadFailed end. Distinguish normal EOF, stopped, replaced and cleanup. Inject 403, truncated input and empty audio. |
| 04 | P0 code | src/config.rs:57–58, src/audio/pipeline.rs:180–201 and worker tick lack a no-progress watchdog. An empty queue can repeatedly skip ticks. | Track time since last usable frame while unpaused. Honor configured stuck threshold, report TrackStuckEvent once and bound recovery. |
| 05 | P0 code | src/session/player.rs:198–205 derives connected from credentials. Gateway close and errors in worker.rs:440–455 exit without a WebSocketClosedEvent. | Feed actual readiness, close code and reason to the session. Invalidate stale state and test Flixo PlayerSocketClosed recovery. |
| 06 | P0 risk | src/api/routes.rs:326–466 resolves identifiers before mutation. Lookup, worker replacement and command dispatch are separate. Concurrent late results can overwrite skip, stop or delete. | Serialize per session and guild. Assign generation IDs before slow work, reject stale completions and test races with a delayed resolver. |
| 07 | P0 risk | Flixo src/structures/Audio.ts:176–181 enables autoSkip. TrackError.ts and TrackStuck.ts also play or skip. lavalink-client/dist/index.js:3156–3207 can advance the queue itself. | Pick one queue owner. Protect retry callbacks with generation and current track checks. Inject exception plus end and verify exactly one queue advance. |
| 08 | P1 observed | src/audio/pipeline.rs Framer::emit converts to i16 before gain. src/audio/dsp.rs:290–295 hard clips after boost. | Keep float PCM through mixing, allow EQ headroom, add a stereo-linked limiter immediately before encoding, and meter peaks before and after. Compare matched loudness at 75/100/125/150%. |
| 09 | P1 code | worker.rs:145–178 rebuilds DSP on mix updates. Sudden gain jumps and reset EQ history can click. | Ramp gain over 10–30 ms, interpolate or crossfade EQ changes and reset only on intentional discontinuities. Test mid-tone volume sweeps. |
| 10 | P1 code | worker.rs:51–62 only maps volume and EQ. src/api/routes.rs advertises additional effects. DSP gain caps at 5× while API accepts 10×. | Advertise only effective controls, reject unsupported settings or implement and test them. Align displayed gain with applied gain. |
| 11 | P1 code | src/audio/pipeline.rs:49 and worker.rs:310–320 start on one frame with a 12-frame queue. 240 ms queue capacity is not guaranteed initial buffering. | Start experiments at 100–160 ms prefill, buffered capacity 500–1,000 ms. Adapt to underruns, cap memory and drain short tracks without waiting forever. Measure startup and continuity together. |
| 12 | P1 code | src/sources/youtube.rs:208–238 allows four serial 7 s attempts. One candidate per profile, then no fallback after first frame. | Set a total startup deadline. Try viable alternate formats. On transient mid-stream failure refresh once and resume from the last confirmed media position, avoiding duplicate frames. |
| 13 | P1 code | src/audio/pipeline.rs HttpSource checks range start but does not fully validate range end, total size or object identity across reopens. | Validate range consistency, length and validators when available. Reject changed media. Test short reads, partial replies and ignored seek ranges. |
| 14 | P1 code | worker.rs:254–275 sends non-YouTube track URIs directly to the demuxer. Provider pages and adaptive manifests may not contain audio. | Resolve each supported provider into a tested media stream. Treat metadata-only results separately and return explicit errors for unsupported inputs. |
| 15 | P1 code | worker.rs:241–305 only explicit stop clears speaking and sends silence. Pause, EOF, replacement gaps and failures can leave speaking set. | Centralize the transition to idle and send the Discord silence tail when appropriate. Resume speaking before new media. Test repeated pause and natural EOF. |
| 16 | P1 code | worker.rs:189, 324–361 lacks an explicit handshake deadline and missed-ACK recovery. ACKs are logged generically. | Track nonce and monotonic RTT, set stage deadlines, detect missed ACKs, reconnect with bounded backoff and stop stale workers. |
| 17 | P1 code | worker.rs:122–129 selects the same transport mode even when absent. Missing voice channel ID can fall back to guild ID. | Require valid channel metadata and a mutually offered supported mode. Surface actionable connection errors. The observed join negotiated successfully. |
| 18 | P1 code | worker.rs:250–253, 460–501 uses biased selection. Slow control sends and frequent messages can delay ticks. Failed UDP sends only increment a local count. | Measure actual send time, bound control waits, separate error counters and recover sustained send failure. Stress command bursts under CPU load. |
| 19 | P1 code | src/audio/pacer.rs:185–208 uses the tick's scheduled instant. This can hide actual wake-up and encode delay. src/api/metrics.rs:61 reports no frame stats. | Measure actual monotonic timestamps near UDP send. Publish per-node sent, missed, late, source-empty, encode and send failures through WebSocket stats. Compare against packet timestamps. |
| 20 | P1 code | src/api/mod.rs:215–236 checks completion and broadcasts node stats but provides no regular active player progress updates. Flixo estimates position locally every 250 ms. | Emit periodic authoritative playerUpdate plus immediate transitions. Reconcile position after seek, stall and resume. |
| 21 | P1 code | src/session/manager.rs:79–114 drops outbound events on a full queue. Replay pops a message before checking send success. | Preserve terminal and lifecycle events, coalesce superseded progress, requeue failed sends, and test slow consumers and resume. |
| 22 | P1 risk | src/session/manager.rs:199–241 checks state then removes by key separately. Resume or disconnect can race. | Recheck expiry and connection generation atomically on removal. Exercise simultaneous resume and sweep. |
| 23 | P1 risk | src/audio/pipeline.rs:49–57 holds a blocking task per source, including while paused with a full queue. Server default permits 500 players per session. | Measure real concurrent decode, bound admission and release idle readers after a pause grace period. A configured cap is not a capacity guarantee. |
| 24 | P1 code | src/config.rs:50–58 declares buffer duration, frame buffer, Opus quality, resampling quality and stuck threshold. No playback code consumes those fields. | Wire validated settings through to the worker and publish effective values. Confirm changing one setting produces the intended measurable result. |
| 25 | P2 code | src/audio/opus_enc.rs:54–92 uses libopus defaults. No explicit bitrate, complexity or loss policy. | Benchmark default versus 96 and 128 kb/s stereo VBR at matched loudness and CPU. Use measured loss to evaluate FEC. Raising bitrate cannot restore source detail. |
| 26 | P2 code | src/audio/pipeline.rs:312–342 duplicates mono and selects the first two channels for larger layouts. Track-level channel mapping is not checked in the mixer. | Apply a layout-aware stereo downmix or explicitly reject unsupported multichannel inputs. Verify center dialogue with channel-identification fixtures. |
| 27 | P2 code | src/session/player.rs:151–193 can carry pause into a new track. Seek and endTime changes have incomplete validation. | Define new-track pause defaults, validate seekability and bounds, and verify noReplace, paused replacement and seek-past-end. |
| 28 | P2 risk | src/audio/pipeline.rs:249–288 and worker.rs:145–178 switch between passthrough and decoding without priming codec state. Seek result and packet trimming need boundary tests. | Measure clicks, padding and first audible timestamp after seek or switching EQ. Add impulse and short-packet tests before enabling seamless transitions. |
| 29 | P2 code | src/sources/youtube.rs:241–263 ranks codec before bitrate and selects the first working profile. Default Flixo gain forces processing anyway. | Rank by verified usability and source quality. Give passthrough preference only when the current mix permits it. Compare identical recordings before changing defaults. |
| 30 | P2 code | src/bench.rs measures simulated actors. The native player reads a network stream, decodes, mixes and encodes under different load. | Add a repeatable native playback benchmark and a soak test with bounded synthetic media. Include CPU, RSS, thread count, open sockets and dropped frames. |

## Rollout and test gates

1. **Correctness.** Build a deterministic fake source and sink. Test delayed initial audio, no PCM, early EOF, endTime, stuck, skip during lookup, rapid seek, stop, pause, delete and reconnect. Require zero duplicate terminal events and no audio from an old generation after replacement. Compare the public position with sent audio at each transition.
2. **Continuity.** Inject 100, 250 and 750 ms source stalls, connection resets, missing ACKs and forced worker exit. Confirm one recovery owner, bounded retries, correct failure notification and no stuck speaking state. Verify a listener hears the start and end in Discord.
3. **Quality.** Test quiet speech, loud masters, transient percussion and stereo imaging. Compare source, pre-encoder PCM and decoded receiver output at matched loudness. Measure sample peaks, true peaks, limiter gain reduction and listening feedback. Target no additional hard clipping, with a provisional −1 dBTP output ceiling validated after codec round-trip.
4. **Capacity.** Use isolated synthetic sinks for 1, 10, 25 and 50 concurrent players, then increase only while there is headroom. Test AAC, Opus passthrough and mixed Opus separately. Initial targets are p99 send interval under 25 ms and no unexplained 40 ms gaps on healthy local input. Run a 24-hour soak and 1,000 join/play/stop cycles. Require resources to return to baseline after cleanup.
5. **Canary.** Roll out one change group at a time. Record time to first audio, full track completions, unexpected stops, listener reports, CPU per stream and p99 interval. Roll back on repeated silence, duplicate skips or new clipping. Keep the previous binary and its matching config.

### Reference checks

Discord documents heartbeat acknowledgements and the five-frame silence tail in [Voice Connections](https://docs.discord.com/developers/topics/voice-connections). Lavalink defines [WebSocket events and frame statistics](https://lavalink.dev/api/websocket.html) and [player update fields](https://lavalink.dev/api/rest.html). The [libopus encoder controls](https://opus-codec.org/docs/opus_api-1.5/group__opus__encoderctls.html) cover bitrate, VBR, complexity, loss expectations and FEC. Suggested thresholds above are engineering targets for this deployment.
