# Cinder and Flixo Canary voice recovery

Handoff from agy session `3911da17-4a32-42ed-9f5c-aacda9612e75`, December 21, 2026. Times below are UTC.

## Last verified state

Discord closed the voice gateway at 07:07:46 with 4017 (E2EE/DAVE required). After the DAVE changes, agy step 517 passed 100 tests, built the release and restarted Cinder and flixo-canary. Cinder listened on port 2333 at 07:15:18 and accepted a client WebSocket at 07:15:33. The available logs end before a new voice attempt. The earlier 4017 remains the last observed voice failure.

## Next run

1. Preserve the current working tree, including untracked Rust modules. Record the running binary path and version before changing anything. Keep the test on flixo-canary. Confirm the selected node routes to this Cinder instance.
2. Tail both PM2 logs with timestamps. In one test guild, start from disconnected and request a known playable track with a listener present. Record the guild, node, track source and first failed stage. Keep tokens, voice credentials and keys out of logs.
3. Follow the first failed stage below. Change one thing at a time and rerun the same track.

| Observation | Next check |
|---|---|
| No voice worker starts | Trace the bot's Discord voice state and server updates through the player PATCH in src/api/routes.rs and session dispatch in src/session/manager.rs. Check channel and session IDs match the current join. |
| Gateway closes with 4017 again | Confirm the running release and trace the DAVE version advertised by Identify in src/voice/worker.rs. Compare with the negotiated version. |
| Gateway opens but audio never starts | Trace UDP discovery, protocol selection, session description, MLS key package, welcome or commit and encryption readiness. Check whether a play request arriving before readiness is retained. |
| Ready but silent | Check source decoding, Opus frame production, speaking state, DAVE encryption failures and successful UDP sends. Add temporary per-stage counters if needed. Verify bot mute, channel speak permission and player volume. |
| Playback works but counts look wrong | Compare per-guild player state with node totals before play, during pause and after disconnect. Check for idle retained players and stale sessions before changing cleanup logic. |

## Completion criteria

- A listener hears at least 30 seconds of continuous audio. Verify pause/resume, skip, stop, disconnect and a fresh rejoin with a second track.
- Confirm player counts return to the expected baseline after cleanup and no duplicate worker or repeated gateway close appears.
- For any code fix, add a regression test for the observed failure, run cargo fmt --check, cargo check and cargo test, then rebuild and repeat the canary test. Record results and any remaining failures before wider rollout.

## Follow-up implementation • December 21

Local source now restores a pending track and pause state on voice join, restarts audio on seek, respects noReplace and cancels an outstanding lookup on stop or replacement. The periodic sweep removes closed workers and shuts down workers whose sessions have expired. A first-packet log records a successful local UDP send per track.

Offline cargo check passed. Of 103 tests, 101 passed, including the three new regression tests. Both UDP discovery tests failed at socket creation with PermissionDenied. Repository-wide formatting checks also report existing differences.

Next, run the unfiltered tests where loopback UDP is enabled, build the release and deploy to the canary environment. The release running at the previous handoff predates these changes. Follow the live test above and look for “first audio packet sent to Discord UDP” plus listener confirmation. The worker sweep alone does not establish whether the previously reported idle player count is correct.
