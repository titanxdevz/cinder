# Cinder and Flixo Canary playback audit

21 December 2026, UTC. Scope covers the reported YouTube playback failure and the surrounding player, voice and event paths. This was a read-only investigation of running services. No alternate server was deployed.

## Live evidence

- 08:04:10.753 UDP discovery completed. 08:04:10.835 DAVE reported ready. The previous 4017 was absent on this attempt.
- 08:04:11.195 the decoder started for video xtJcd3xPJn4. At 08:04:11.863 the worker saw EOF. No first-packet log appeared. Gateway heartbeat acknowledgements continued.
- Replaying the same media URL with Cinder's FFmpeg flags returned HTTP 403 twice across two probes, exit 8 and zero PCM bytes in the exact-flag probe. A one-second local sine wave produced the expected 192000 bytes of stereo 48 kHz s16le. The original decoder discarded stderr, so the HTTP status was observed on replay. The reason for upstream refusal is unknown.
- A read-only player query showed position 85907 ms, paused false, a current track, connected true and ping -1. This explains apparent progress during silence. No live end-to-end audio delivery was established.

## Findings in repair order

| Priority | Cinder code | Finding and impact |
|---|---|---|
| P0 | src/sources/youtube.rs player, resolve_stream_url, best_audio | Resolution ends at the first matching URL. An early media read failure never reaches source selection. The reference YouTube plugin handles early playback failures inside its client loop. |
| P0 | src/audio/pipeline.rs spawn_with_config, next_frame_bytes | FFmpeg stderr is discarded and its exit status is never checked at EOF. Failed startup looks like normal completion. Full signed URLs appear in debug logs. Redact them and retain bounded, sanitized diagnostics. |
| P0 | src/voice/worker.rs resolution, spawn, EOF and error branches | No result is sent back to the session. Flixo's TrackError.ts and TrackStuck.ts cannot recover. Emit one exception and loadFailed end for an exhausted load, and finished only for normal completion. Guard callbacks by playback generation so old attempts cannot end a newer track. |
| P0 | src/session/player.rs apply_update, current_position, is_playing, check_finished | Track start and progress follow PATCH and elapsed wall time. Playback can advance before any PCM or after failure. SessionManager counts that track as playing. Total players includes idle players, so the total alone does not prove a leak. |
| P1 | src/voice/worker.rs frame branch | Awaiting the full FFmpeg read inside the selected branch can stall heartbeats and stop/skip. No stuck watchdog. Use a bounded decoder task with cancellation and a progress timeout. |
| P1 | src/session/manager.rs tick_players | Duration and endTime clear session state without stopping the worker. Early EOF does the reverse. Streams without a duration can remain active indefinitely in session state. |
| P1 | src/session/player.rs voice handling and src/voice/worker.rs close branch | Connected follows submitted credentials, ping remains -1, gateway close only logs and exits. Flixo's PlayerSocketClosed.ts misses the event. Report actual connection transitions and closure. |
| P1 | src/api/mod.rs player_tick and src/api/metrics.rs | No periodic playerUpdate for ongoing playback. Frame stats always absent. Opus encode errors are silently skipped and UDP send errors only affect local counters. |
| P1 | src/voice/worker.rs VoiceCommand and src/session/player.rs | Volume and filters are stored but never applied to PCM. Pause and EOF leave speaking set. New tracks without an explicit pause can inherit the previous pause. |
| P1 | src/voice/worker.rs resolution | Non-YouTube sources pass track URI directly to FFmpeg. A Spotify or SoundCloud page is not necessarily a playable stream. Verify each provider separately. |
| P2 | src/api/routes.rs update_player and src/session/player.rs | Missing channelId can fall back to guild ID. Zero endTime is accepted. UserData-only updates are ignored. Identifier searches and playlists can select the first result instead of requiring a single track. |
| P2 | src/voice/worker.rs select_encryption_mode | Both branches choose the same mode even when absent from the offer. The observed session did negotiate that mode successfully. |

## Acceptance tests

1. Use a controlled HTTP 403 and an empty media fixture. Verify prompt failure events, no false progress, no signed URLs in logs and queue recovery exactly once.
2. Play a known-good direct audio source through Canary, confirm first packet and audible audio with a listener, then retest the reported YouTube track. Distinguish source rejection from voice transport failure.
3. Simulate a stalled decoder, skip during resolution, disconnect during playback and replace a paused track. Check heartbeat continuity, event ordering and no stale callbacks.
4. Check pause/resume, volume, seek, endTime, natural EOF, periodic updates, counts after stop/destroy and rejoin.

## Reference implementation reviewed

- [Lavalink player REST handling](https://github.com/lavalink-devs/Lavalink/blob/cb2b3b4ad3a302f2c0f511d5ec04788657e2d133/LavalinkServer/src/main/java/lavalink/server/player/PlayerRestHandler.kt)
- [Playback updates](https://github.com/lavalink-devs/Lavalink/blob/cb2b3b4ad3a302f2c0f511d5ec04788657e2d133/LavalinkServer/src/main/java/lavalink/server/player/LavalinkPlayer.kt)
- [Event emitter](https://github.com/lavalink-devs/Lavalink/blob/cb2b3b4ad3a302f2c0f511d5ec04788657e2d133/LavalinkServer/src/main/java/lavalink/server/player/EventEmitter.kt)
- [YouTube plugin playback loop](https://github.com/lavalink-devs/youtube-source/blob/aec0f81f607d3a1a74065255d8b2e5557854cbe0/common/src/main/java/dev/lavalink/youtube/track/YoutubeAudioTrack.java#L103-L138)

## Follow-up • YouTube startup

Cinder now opens a decoder inside the cancellable source lookup. It tries the iOS Producer client first, then Android VR, iOS and Web. Each candidate has seven seconds to produce PCM. FFmpeg uses the selected client agent and HTTP range reads. Cinder preserves the first frame, distinguishes failed decoder exits from clean EOF and omits the media URL from decoder startup logs.

Reference implementations reviewed include [NodeLink's Producer profile](https://github.com/PerformanC/NodeLink/blob/eadf4e87e7a9c8fb923f3909abe8aaa2739e3604/src/sources/youtube/clients/IOSProducer.ts), [SolaceAudio playback](https://github.com/Nex-Devz/SolaceAudio/blob/096ae9ef03b2600d5cc64bdcb18eee5dd6aed665/main/src/main/java/com/solaceaudio/sources/youtube/YouTubeTrack.java) and [SolaceAudio range reads](https://github.com/Nex-Devz/SolaceAudio/blob/096ae9ef03b2600d5cc64bdcb18eee5dd6aed665/main/src/main/java/com/solaceaudio/sources/youtube/RangeStream.java). Cinder delegates range transport to FFmpeg. Cross-provider matching and mid-stream recovery are outside this change.

Run the live decoder check with `cargo test --lib youtube_pcm_to_opus -- --ignored --nocapture`. It reads five seconds each at 0 and 30 seconds into xtJcd3xPJn4 and verifies non-silent PCM and Opus output. Discord receipt requires a separate voice test.

## Native playback update

The decoder subprocess has been removed. Symphonia reads the HTTP media stream through a seekable range reader. Rubato converts decoded audio to 48 kHz and libopus encodes 20 ms stereo frames. For mono or stereo Opus packets with 960 samples and at most 1200 bytes, the worker can forward the packet unchanged at unity gain and flat EQ. Nonstandard frame durations switch to decoding and reframing. The mixer applies player volume, filter volume and EQ. Other Lavalink effects and adaptive streaming manifests have no dedicated implementation here.

Verification includes a minimal WebM packet comparison, an Opus path test with and without gain, mono-to-stereo frame counting and a live AAC test with no executable search path. The reported YouTube track uses AAC on the working client. Listener confirmation is still required for end-to-end Discord audio.
