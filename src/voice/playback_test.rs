//! End-to-end local test with no Discord credentials. Deliver a WAV fixture
//! over HTTP, complete voice discovery, and check RTP plus lifecycle events.
use super::*;
use crate::protocol::{
    OutgoingMessage, PlayerEvent, Track, TrackEndReason, TrackInfo, UpdatePlayerRequest,
};
use crate::session::SessionManager;
use serde_json::json;
use std::sync::Arc;
use tokio::net::{TcpListener, UdpSocket};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::WebSocketStream;

fn sine_wav() -> Vec<u8> {
    let samples = 48000u32;
    let mut b = b"RIFF".to_vec();
    b.extend((samples * 2 + 36).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend([1, 0, 1, 0]);
    b.extend(48000u32.to_le_bytes());
    b.extend(96000u32.to_le_bytes());
    b.extend([2, 0, 16, 0]);
    b.extend(b"data");
    b.extend((samples * 2).to_le_bytes());
    for i in 0..samples {
        b.extend(((12000. * (i as f32 * 0.05).sin()) as i16).to_le_bytes())
    }
    b
}

#[tokio::test]
async fn gateway_audio_and_endtime() {
    tokio::time::timeout(Duration::from_secs(8), scenario())
        .await
        .unwrap()
        .unwrap()
}

async fn scenario() -> anyhow::Result<()> {
    let addr = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/media.wav", addr.local_addr()?);
    let app = axum::Router::new().route("/media.wav", axum::routing::get(|| async { sine_wav() }));
    let server = tokio::spawn(async move { axum::serve(addr, app).await.unwrap() });
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    let port = socket.local_addr()?.port();
    let sessions = Arc::new(SessionManager::new(60, 4));
    let (sid, _, _, mut events) = sessions.create_or_resume("1".into(), None, None);
    let info = TrackInfo {
        identifier: "test".into(),
        uri: Some(url),
        source_name: "test-fixture".into(),
        title: "Sine".into(),
        author: "local".into(),
        is_stream: false,
        is_seekable: true,
        length: 1000,
        position: 0,
        artwork_url: None,
        isrc: None,
    };
    let track = Track {
        encoded: "test".into(),
        info: info.clone(),
        plugin_info: Default::default(),
        user_data: Default::default(),
    };
    let req = UpdatePlayerRequest {
        end_time: Some(Some(200)),
        ..Default::default()
    };
    sessions.upsert_and_update_player(&sid, "2", &req, false, Some(Some(track)))?;
    let generation = sessions.generation(&sid, "2").unwrap();
    let fb = Feedback {
        worker: sessions.bind_worker(&sid, "2"),
        sessions: sessions.clone(),
        sid: sid.clone(),
        gid: "2".into(),
        generation,
    };
    let (a, b) = tokio::io::duplex(16384);
    let client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
    let mut peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
    let (tx, rx) = mpsc::channel(8);
    let params = VoiceConnectParams {
        channel_id: Some("3".into()),
        guild_id: "2".into(),
        user_id: "1".into(),
        session_id: "session".into(),
        token: "test".into(),
        endpoint: "invalid".into(),
    };
    let task = tokio::spawn(drive_gateway(params, rx, fb, Config::default(), client));
    assert!(peer.next().await.unwrap()?.is_text());
    for payload in [
        json!({"op":8,"d":{"heartbeat_interval":13000}}),
        json!({"op":2,"d":{"ssrc":42,"ip":"127.0.0.1","port":port,"modes":[AEAD_XCHACHA20_POLY1305_RTPSIZE]}}),
    ] {
        peer.send(Message::Text(payload.to_string().into())).await?;
    }
    let mut buf = [0; 1600];
    let (n, who) = socket.recv_from(&mut buf).await?;
    assert_eq!(n, 74);
    buf[1] = 2;
    buf[8..17].copy_from_slice(b"127.0.0.1");
    buf[72..74].copy_from_slice(&who.port().to_be_bytes());
    socket.send_to(&buf[..74], who).await?;
    assert!(peer.next().await.unwrap()?.is_text());
    let payload = json!({"op":4,"d":{"mode":AEAD_XCHACHA20_POLY1305_RTPSIZE,"secret_key":vec![1u8;32],"dave_protocol_version":0}});
    peer.send(Message::Text(payload.to_string().into())).await?;
    tx.send(VoiceCommand::Play {
        http: reqwest::Client::new(),
        track: info,
        generation,
        start_ms: 0,
        paused: false,
    })
    .await?;
    let cipher = VoiceCipher::new([1u8; 32]);
    let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
    let mut peak = 0i32;
    for i in 0..15 {
        let (n, _) = socket.recv_from(&mut buf).await?;
        let (_, opus) = cipher.open_rtpsize(&buf[..n])?;
        if i >= 10 {
            assert_eq!(opus, OPUS_SILENCE);
            continue;
        }
        let mut pcm = [0i16; 1920];
        assert_eq!(decoder.decode(&opus, &mut pcm, false)?, 960);
        peak = peak.max(pcm.iter().map(|v| i32::from(*v).abs()).max().unwrap());
    }
    assert!(peak > 5000);
    let mut lifecycle = vec![];
    while let Ok(msg) = events.try_recv() {
        if let OutgoingMessage::Event(e) = msg {
            lifecycle.push(e)
        }
    }
    assert!(matches!(
        &lifecycle[..],
        [
            PlayerEvent::TrackStartEvent { .. },
            PlayerEvent::TrackEndEvent {
                reason: TrackEndReason::Finished,
                ..
            }
        ]
    ));
    assert_eq!(sessions.frame_stats().sent, 10);
    assert!(sessions.get_player(&sid, "2").unwrap().track.is_none());
    tx.send(VoiceCommand::Shutdown).await?;
    task.await??;
    server.abort();
    Ok(())
}
