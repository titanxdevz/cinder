use crate::audio::{
    AudioFrame, AudioPipeline, DspConfig, DspProcessor, FramePacer, OpusEncoder, PipelineConfig,
    FRAME_SAMPLES_PER_CHANNEL,
};
use crate::config::Config;
use crate::session::manager::{Feedback, PlaybackEnd};
use crate::voice::crypto::{RtpHeader, VoiceCipher, AEAD_XCHACHA20_POLY1305_RTPSIZE};
use crate::voice::gateway::{
    Heartbeat, Hello, Identify, Ready, SelectProtocol, SelectProtocolData, SessionDescription,
    Speaking, VoiceGatewayPayload, OP_HEARTBEAT, OP_HELLO, OP_IDENTIFY, OP_READY,
    OP_SELECT_PROTOCOL, OP_SESSION_DESCRIPTION, OP_SPEAKING,
};
use crate::voice::udp::{discover_ip, VoiceUdpClient};
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::Value;
use std::time::Instant;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, error, info, warn};

const OPUS_SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];
const SPEAKING_MICROPHONE: u32 = 1;
const SPEAKING_NONE: u32 = 0;

/// Connection parameters delivered by Lavalink v4 `PATCH .../players/{guildId}` `voice` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceConnectParams {
    pub channel_id: Option<String>,
    pub guild_id: String,
    pub user_id: String,
    pub session_id: String,
    pub token: String,
    pub endpoint: String,
}

#[derive(Debug, Clone)]
pub enum VoiceCommand {
    Play {
        http: reqwest::Client,
        track: crate::protocol::TrackInfo,
        generation: u64,
        start_ms: u64,
        paused: bool,
    },
    Queue(u64, Option<Box<crate::protocol::Track>>),
    Pause(bool),
    Mix(DspConfig),
    Stop,
    Shutdown,
}

impl VoiceCommand {
    pub(crate) fn mix(player: &crate::protocol::PlayerResponse) -> Self {
        let mut config = DspConfig {
            volume: player.volume as f32 / 100.0 * player.filters.volume.unwrap_or(1.0),
            ..Default::default()
        };
        for band in player.filters.equalizer.iter().flatten() {
            if let Some(gain) = config.eq_gains.get_mut(band.band as usize) {
                *gain = band.gain;
            }
        }
        Self::Mix(config)
    }

    pub(crate) fn for_update(
        http: &reqwest::Client,
        player: &crate::protocol::PlayerResponse,
        start: bool,
        stop: bool,
        pause: Option<bool>,
    ) -> Option<Self> {
        if stop {
            Some(VoiceCommand::Stop)
        } else if start {
            player.track.as_ref().map(|track| VoiceCommand::Play {
                http: http.clone(),
                track: track.info.clone(),
                generation: 0,
                start_ms: player.state.position,
                paused: player.paused,
            })
        } else {
            pause.map(VoiceCommand::Pause)
        }
    }
}

/// Handle to a running per-guild Discord Voice Gateway v8 + UDP audio worker.
#[derive(Clone)]
pub struct VoiceWorkerHandle {
    pub tx: mpsc::Sender<VoiceCommand>,
    pub params: VoiceConnectParams,
}

impl VoiceWorkerHandle {
    pub fn spawn(params: VoiceConnectParams, fb: Feedback, cfg: Config) -> Self {
        let (tx, rx) = mpsc::channel(32);
        let worker_params = params.clone();
        tokio::spawn(async move {
            if let Err(err) = run_voice_worker(worker_params.clone(), rx, fb.clone(), cfg).await {
                fb.closed(1006, "Voice transport interrupted".into(), false);
                warn!(
                    guild_id = %worker_params.guild_id,
                    endpoint = %worker_params.endpoint,
                    error = %err,
                    "voice worker exited with error"
                );
            }
        });
        Self { tx, params }
    }
}

fn normalize_ws_url(endpoint: &str) -> String {
    let cleaned = endpoint
        .trim()
        .trim_start_matches("wss://")
        .trim_start_matches("ws://")
        .trim_end_matches('/');
    format!("wss://{cleaned}/?v=8")
}

fn select_encryption_mode(modes: &[String]) -> anyhow::Result<&'static str> {
    if modes.iter().any(|m| m == AEAD_XCHACHA20_POLY1305_RTPSIZE) {
        Ok(AEAD_XCHACHA20_POLY1305_RTPSIZE)
    } else {
        anyhow::bail!("unsupported voice transport mode")
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Default)]
struct Output {
    encoder: Option<OpusEncoder>,
    decoder: Option<opus::Decoder>,
    mix: Option<DspProcessor>,
    previous: Option<DspProcessor>,
    transitioning: bool,
    gain: Option<f32>,
    level: Option<f32>,
    settings: crate::config::LavalinkConfig,
    last_packet: Option<Vec<u8>>,
}
impl Output {
    fn set_mix(&mut self, config: DspConfig) {
        if self
            .mix
            .as_ref()
            .map(|m| m.config().clone())
            .unwrap_or_default()
            == config
        {
            return;
        }
        self.previous = self.mix.take();
        self.transitioning = self.encoder.is_some() || self.last_packet.is_some();
        self.mix = (config != DspConfig::default()).then(|| DspProcessor::new(config));
    }
    fn reset(&mut self) {
        self.previous = None;
        self.encoder = None;
        self.decoder = None;
        self.transitioning = false;
        self.gain = None;
        self.level = None;
        self.last_packet = None;
        if let Some(m) = self.mix.as_mut() {
            m.reset()
        }
    }
    fn limit(&mut self, pcm: &mut [f32]) {
        // One linked gain for both channels. Fast attack, ~200ms release.
        let peak = pcm.iter().fold(0f32, |p, v| p.max(v.abs()));
        let target = 0.89 / peak.max(0.89);
        let prev = self.gain.unwrap_or(1.);
        let next = target.min(prev + (1. - prev) * 0.095);
        let start = prev.min(next);
        let len = pcm.len() / 2;
        for (i, lr) in pcm.chunks_exact_mut(2).enumerate() {
            let g = start + (next - start) * (i + 1) as f32 / len as f32;
            for x in lr {
                *x = if x.is_finite() { *x * g } else { 0. };
            }
        }
        self.gain = Some(next);
    }
    fn packet(&mut self, frame: AudioFrame) -> anyhow::Result<Vec<u8>> {
        let mut pcm = match frame {
            AudioFrame::Opus(bytes)
                if self.mix.is_none() && !self.settings.normalize_volume && !self.transitioning =>
            {
                self.decoder = None;
                self.last_packet = Some(bytes.clone());
                return Ok(bytes);
            }
            AudioFrame::Opus(bytes) => {
                let mut samples = vec![0f32; 1920];
                if self.decoder.is_none() {
                    let mut decoder = opus::Decoder::new(48000, opus::Channels::Stereo)?;
                    if let Some(prev) = self.last_packet.take() {
                        let _ = decoder.decode_float(&prev, &mut samples, false);
                    }
                    self.decoder = Some(decoder);
                }
                anyhow::ensure!(
                    self.decoder
                        .as_mut()
                        .unwrap()
                        .decode_float(&bytes, &mut samples, false)?
                        == 960,
                    "invalid Opus frame length"
                );
                samples
            }
            AudioFrame::Pcm(pcm) => pcm,
        };
        if self.settings.normalize_volume && !pcm.is_empty() {
            let rms = (pcm.iter().map(|x| x * x).sum::<f32>() / pcm.len() as f32).sqrt();
            let prev = self.level.unwrap_or(1.);
            let target = if rms.is_finite() && rms > 0.005 {
                (0.14 / rms).clamp(0.25, 2.)
            } else {
                prev
            };
            let next = prev + (target - prev) * if target < prev { 0.18 } else { 0.02 };
            let frames = (pcm.len() / 2) as f32;
            for (i, pair) in pcm.chunks_exact_mut(2).enumerate() {
                let g = prev + (next - prev) * (i + 1) as f32 / frames;
                pair[0] *= g;
                pair[1] *= g;
            }
            self.level = Some(next);
        }
        let old = self.transitioning.then(|| {
            self.previous
                .take()
                .map_or_else(|| pcm.clone(), |mut m| m.mix_unclipped(pcm.clone()))
        });
        if let Some(m) = self.mix.as_mut() {
            pcm = m.mix_unclipped(pcm)
        }
        if let Some(old) = old {
            for (i, (dst, src)) in pcm.iter_mut().zip(old).enumerate() {
                *dst = src + (*dst - src) * ((i / 2 + 1) as f32 / 960.);
            }
            self.transitioning = false;
        }
        self.limit(&mut pcm);
        if self.encoder.is_none() {
            self.encoder = Some(OpusEncoder::configured(
                self.settings.opus_encoding_quality,
                self.settings.opus_bitrate,
            )?);
        }
        Ok(self.encoder.as_mut().unwrap().encode_float(&pcm)?)
    }
}

type Resolution = futures_util::future::BoxFuture<'static, (anyhow::Result<AudioPipeline>, u64)>;
#[derive(Clone)]
struct Source {
    http: reqwest::Client,
    track: crate::protocol::TrackInfo,
    config: std::sync::Arc<Config>,
    direct: bool,
}
impl Source {
    fn open(&self, start: u64) -> Resolution {
        let source = self.clone();
        Box::pin(async move {
            let result = tokio::time::timeout(Duration::from_secs(16), source.resolve(start))
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("audio startup deadline")));
            (result, start)
        })
    }
    async fn resolve(&self, start: u64) -> anyhow::Result<AudioPipeline> {
        let info = &self.track;
        let cfg = &self.config;
        let id = match info.source_name.as_str() {
            "youtube" | "youtubemusic" => info.identifier.clone(),
            "spotify" | "deezer" | "jiosaavn" | "soundcloud" => {
                crate::sources::matching::resolve(&self.http, cfg, info).await?
            }
            #[cfg(test)]
            "test-fixture" => {
                return AudioPipeline::open(PipelineConfig::new(info.uri.clone().unwrap())).await
            }
            "http" | "https" => {
                anyhow::ensure!(cfg.sources.http, "HTTP source disabled");
                let url = info
                    .uri
                    .clone()
                    .ok_or_else(|| anyhow::anyhow!("missing media URI"))?;
                crate::sources::http::check_ssrf_target(&url)
                    .await
                    .map_err(|_| anyhow::anyhow!("invalid media target"))?;
                let mut input = PipelineConfig::new(url).with_start_position_ms(start);
                input.settings = cfg.lavalink.clone();
                return AudioPipeline::open(input).await;
            }
            _ => anyhow::bail!("unsupported audio source"),
        };
        anyhow::ensure!(cfg.sources.youtube, "YouTube disabled");
        crate::sources::youtube::open_with(&self.http, &id, start, &cfg.lavalink, self.direct).await
    }
}

async fn run_voice_worker(
    params: VoiceConnectParams,
    cmd_rx: mpsc::Receiver<VoiceCommand>,
    fb: Feedback,
    cfg: Config,
) -> anyhow::Result<()> {
    let ws_url = normalize_ws_url(&params.endpoint);
    info!(
        guild_id = %params.guild_id,
        url = %ws_url,
        "connecting to Discord Voice Gateway v8"
    );

    let connect = || {
        tokio::time::timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(&ws_url),
        )
    };
    let (ws_stream, _) = match connect().await {
        Ok(Ok(socket)) => socket,
        Ok(Err(tokio_tungstenite::tungstenite::Error::Io(_))) | Err(_) if !cmd_rx.is_closed() => {
            tokio::time::sleep(Duration::from_millis(500)).await;
            connect().await??
        }
        Ok(Err(e)) => return Err(e.into()),
        Err(e) => return Err(e.into()),
    };
    drive_gateway(params, cmd_rx, fb, cfg, ws_stream).await
}

async fn drive_gateway<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    params: VoiceConnectParams,
    mut cmd_rx: mpsc::Receiver<VoiceCommand>,
    mut fb: Feedback,
    cfg: Config,
    ws_stream: tokio_tungstenite::WebSocketStream<S>,
) -> anyhow::Result<()> {
    let (mut ws_write, mut ws_read) = ws_stream.split();
    macro_rules! gateway_send {
        ($message:expr) => {
            tokio::time::timeout(Duration::from_secs(3), ws_write.send($message)).await??
        };
    }

    let mut dave = DaveGateway::default();
    let identify = VoiceGatewayPayload {
        op: OP_IDENTIFY,
        d: Identify {
            server_id: params.guild_id.clone(),
            user_id: params.user_id.clone(),
            session_id: params.session_id.clone(),
            token: params.token.clone(),
            max_dave_protocol_version: Some(davey::DAVE_PROTOCOL_VERSION),
        },
        seq: None,
    };
    gateway_send!(Message::Text(serde_json::to_string(&identify)?.into()));

    let mut heartbeat_interval = tokio::time::interval(Duration::from_secs(41));
    heartbeat_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    heartbeat_interval.tick().await; // skip immediate tick until Hello sets interval

    let mut heartbeat_ready = false;
    let mut seq_ack: Option<i64> = None;

    let mut udp_client: Option<VoiceUdpClient> = None;
    let mut cipher: Option<VoiceCipher> = None;
    let mut ssrc: u32 = 0;
    let mut rtp_seq: u16 = 0;
    let mut rtp_ts: u32 = 0;
    let mut speaking = false;

    let mut pipeline: Option<AudioPipeline> = None;
    // Keep resolution inside select so stop/skip cancel stale requests.
    let cfg = std::sync::Arc::new(cfg);
    let mut source: Option<Source> = None;
    let mut queued: Option<Box<crate::protocol::Track>> = None;
    let mut preload: Resolution = Box::pin(std::future::pending());
    let mut prepared: Option<AudioPipeline> = None;
    let mut loading = false;
    let mut retried = false;
    let mut ready = false;
    let handshake = Instant::now();
    let mut heartbeat: Option<(u64, Instant)> = None;
    let mut maintenance = tokio::time::interval(Duration::from_millis(100));
    let mut last_progress = Instant::now();
    let mut rebuffer = 0;
    let mut starvation = 0usize;
    let mut send_errors = 0u32;
    let mut last_send: Option<Instant> = None;
    let mut suspended = false;
    let mut pause_since = Instant::now();
    let stuck = cfg.lavalink.track_stuck_threshold_ms.clamp(1000, 120000);
    let mut resolution: Resolution = Box::pin(std::future::pending());
    let mut paused = false;
    let mut first_packet = true;
    let mut output = Output {
        settings: cfg.lavalink.clone(),
        ..Default::default()
    };
    let mut pacer = FramePacer::new();

    loop {
        if source.is_none() && (queued.is_some() || loading) {
            queued = None;
            prepared = None;
            loading = false;
            preload = Box::pin(std::future::pending());
        }
        if let (Some(next), Some(current), Some(pipe)) = (&queued, &source, &pipeline) {
            if let Some((pos, end)) = fb.position() {
                let boundary = end.unwrap_or(current.track.length);
                let done = (pipe.closed() && pipe.buffered() == 0) || end.is_some_and(|e| pos >= e);
                if !paused && !loading && boundary > 0 && boundary.saturating_sub(pos) <= 8000 {
                    let mut src = current.clone();
                    src.track = next.info.clone();
                    preload = src.open(0);
                    loading = true;
                }
                if done && !paused && prepared.is_some() {
                    let mut src = current.clone();
                    src.track = next.info.clone();
                    if fb.advance(*queued.take().unwrap()) {
                        source = Some(src);
                        pipeline = prepared.take();
                        output.reset();
                        retried = false;
                        rebuffer = 0;
                        starvation = 0;
                        first_packet = true;
                        last_progress = Instant::now();
                    }
                    loading = false;
                }
            }
        }
        if !ready && cipher.is_some() && dave.can_send() {
            ready = true;
            fb.ready();
        }
        if let Some(pipe) = pipeline.as_ref() {
            if rebuffer > 0 && (pipe.buffered() >= rebuffer || pipe.closed()) {
                rebuffer = 0;
            }
        }
        let has_active_audio = pipeline.is_some()
            && rebuffer == 0
            && !paused
            && udp_client.is_some()
            && cipher.is_some()
            && dave.can_send();

        if !has_active_audio && speaking {
            last_send = None;
            if let (Some(udp), Some(c)) = (udp_client.as_ref(), cipher.as_mut()) {
                for _ in 0..5 {
                    let hdr = RtpHeader::new(rtp_seq, rtp_ts, ssrc);
                    if let Ok(pkt) = c.seal_rtpsize(&hdr, &OPUS_SILENCE) {
                        let _ = udp.send_packet(&pkt).await;
                    }
                    rtp_seq = rtp_seq.wrapping_add(1);
                    rtp_ts = rtp_ts.wrapping_add(FRAME_SAMPLES_PER_CHANNEL as u32);
                }
            }
            if speaking {
                let sp = VoiceGatewayPayload {
                    op: OP_SPEAKING,
                    d: Speaking {
                        speaking: SPEAKING_NONE,
                        delay: 0,
                        ssrc,
                    },
                    seq: None,
                };
                gateway_send!(Message::Text(serde_json::to_string(&sp)?.into()));
                speaking = false;
            }
        }
        if has_active_audio && !speaking {
            let sp = VoiceGatewayPayload::speaking(SPEAKING_MICROPHONE, 0, ssrc);
            gateway_send!(Message::Text(serde_json::to_string(&sp)?.into()));
            speaking = true;
        }

        tokio::select! {
            _=maintenance.tick()=>{
                if !ready && handshake.elapsed()>Duration::from_secs(20){anyhow::bail!("voice handshake timeout")}
                if paused && pause_since.elapsed()>Duration::from_secs(60) && pipeline.is_some() && source.as_ref().is_some_and(|s|s.track.is_seekable){
                    pipeline=None;suspended=true;
                }
                if !paused && ready && pipeline.is_some() && last_progress.elapsed()>=Duration::from_millis(stuck){
                    if let (Some(src),Some((pos,_)))=(source.as_ref().filter(|s| !retried && s.track.is_seekable),fb.position()){
                        retried=true;pipeline=None;fb.buffering();resolution=src.open(pos);continue;
                    }
                    pipeline=None;source=None;fb.finish(PlaybackEnd::Stuck(stuck));rebuffer=0;
                }
            }

            (result,_) = &mut preload => {
                preload=Box::pin(std::future::pending());
                match result{
                    Ok(p)=>prepared=Some(p),
                    Err(_)=>{queued=None;loading=false;warn!("queued track preload failed");}
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(VoiceCommand::Queue(generation,next))=>{
                        if generation==fb.generation{
                            queued=next;prepared=None;loading=false;preload=Box::pin(std::future::pending());
                        }
                    }
                    Some(VoiceCommand::Play { http, track, generation,start_ms, paused: initial_pause }) => {
                        queued=None;prepared=None;loading=false;preload=Box::pin(std::future::pending());
                        pipeline=None;output.reset();fb.generation=generation;
                        paused=initial_pause;pause_since=Instant::now();suspended=false;retried=false;rebuffer=0;first_packet=true;starvation=0;last_send=None;
                        let next=Source{http,track,config:cfg.clone(),direct:output.mix.is_none() && !cfg.lavalink.normalize_volume};
                        resolution=next.open(start_ms);source=Some(next);
                    }
                    Some(VoiceCommand::Mix(config)) => output.set_mix(config),
                    Some(VoiceCommand::Pause(p)) => {
                        paused=p;last_send=None;last_progress=Instant::now();pause_since=last_progress;
                        if !p && suspended{
                            if let (Some(src),Some((pos,_)))=(&source,fb.position()){resolution=src.open(pos);}
                            suspended=false;
                        }
                        debug!(guild_id = %params.guild_id, paused, "updated pause state");
                    }
                    Some(VoiceCommand::Stop) => {
                        resolution = Box::pin(std::future::pending());
                        pipeline = None;
                        source=None;suspended=false;rebuffer=0;
                    }
                    Some(VoiceCommand::Shutdown) | None => {
                        info!(guild_id = %params.guild_id, "shutting down voice worker");
                        drop(pipeline.take());
                        let _ = tokio::time::timeout(Duration::from_secs(2),ws_write.close()).await;
                        return Ok(());
                    }
                }
            }

            (result, start_ms) = &mut resolution => {
                resolution = Box::pin(std::future::pending());
                match result {
                    Ok(p) => {
                        info!(guild_id = %params.guild_id, start_ms, paused, "starting audio pipeline");
                        pipeline = Some(p);last_progress=Instant::now();rebuffer=0;
                    }
                    Err(err)=>{error!(guild_id=%params.guild_id,error=%err,"audio startup failed");source=None;
                        let reason=match err.to_string().as_str(){
                            "audio startup deadline"=>"Audio startup timed out",
                            "no YouTube client produced audio"=>"YouTube audio unavailable",
                            "no matching media for provider"=>"No matching provider track",
                            "provider lookup failed"=>"Provider search failed",
                            _=>"No playable audio from source"
                        };
                        fb.finish(PlaybackEnd::Failed(reason));},
                }
            }

            _ = heartbeat_interval.tick(), if heartbeat_ready => {
                if heartbeat.is_some(){anyhow::bail!("voice heartbeat not acknowledged")}
                let nonce=now_millis();heartbeat=Some((nonce,Instant::now()));
                let hb = VoiceGatewayPayload {
                    op: OP_HEARTBEAT,
                    d: Heartbeat { t: nonce, seq_ack },
                    seq: None,
                };
                gateway_send!(Message::Text(serde_json::to_string(&hb)?.into()));
            }

            ws_msg = ws_read.next() => {
                let Some(msg) = ws_msg else {
                    info!(guild_id = %params.guild_id, "voice gateway stream ended");
                    break;
                };
                match msg {
                    Ok(Message::Text(txt)) => {
                        let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let op = val.get("op").and_then(Value::as_u64).unwrap_or(999) as u8;
                        if let Some(s) = val.get("seq").and_then(Value::as_i64) {
                            seq_ack = Some(s);
                        }
                        match op {
                            6=>{
                                if let Some((nonce,at))=heartbeat{
                                    if val["d"]["t"].as_u64().or_else(||val["d"].as_u64())==Some(nonce){
                                        fb.ping(at.elapsed().as_millis() as i64);heartbeat=None;
                                    }
                                }
                            }
                            OP_HELLO => {
                                if let Some(d) = val.get("d") {
                                    if let Ok(hello) = serde_json::from_value::<Hello>(d.clone()) {
                                        let ms = (hello.heartbeat_interval.max(1000.0)) as u64;
                                        heartbeat_interval = tokio::time::interval(Duration::from_millis(ms));
                                        heartbeat_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                                        heartbeat_interval.tick().await;
                                        heartbeat_ready = true;
                                        info!(guild_id = %params.guild_id, interval_ms = ms, "voice gateway Hello");
                                    }
                                }
                            }
                            OP_READY => {
                                if let Some(d) = val.get("d") {
                                    if let Ok(ready) = serde_json::from_value::<Ready>(d.clone()) {
                                        ssrc = ready.ssrc;
                                        let mode = select_encryption_mode(&ready.modes)?;
                                        info!(
                                            guild_id = %params.guild_id,
                                            ip = %ready.ip,
                                            port = ready.port,
                                            ssrc,
                                            mode,
                                            "voice gateway Ready — running UDP IP discovery"
                                        );
                                        let remote: std::net::SocketAddr = format!("{}:{}", ready.ip, ready.port).parse()?;
                                        let client = VoiceUdpClient::connect(remote).await?;
                                        let discovered = discover_ip(client.socket(), ssrc).await?;
                                        info!(
                                            guild_id = %params.guild_id,
                                            external_ip = %discovered.address,
                                            external_port = discovered.port,
                                            "UDP IP discovery succeeded"
                                        );
                                        let sel = VoiceGatewayPayload {
                                            op: OP_SELECT_PROTOCOL,
                                            d: SelectProtocol {
                                                protocol: "udp".to_string(),
                                                data: SelectProtocolData {
                                                    address: discovered.address,
                                                    port: discovered.port,
                                                    mode: mode.to_string(),
                                                },
                                            },
                                            seq: None,
                                        };
                                        gateway_send!(Message::Text(serde_json::to_string(&sel)?.into()));
                                        udp_client = Some(client);
                                    }
                                }
                            }
                            OP_SESSION_DESCRIPTION => {
                                if let Some(d) = val.get("d") {
                                    if let Ok(desc) = serde_json::from_value::<SessionDescription>(d.clone()) {
                                        anyhow::ensure!(desc.mode==AEAD_XCHACHA20_POLY1305_RTPSIZE,"unexpected voice transport mode");
                                        if let Some(key) = desc.secret_key_array() {
                                            if let Some(version) = std::num::NonZeroU16::new(desc.dave_protocol_version.unwrap_or_default()) {
                                                gateway_send!(dave.start(&params, version)?);
                                            } else {
                                                dave = DaveGateway::default();
                                            }
                                            cipher = Some(VoiceCipher::new(key));
                                            info!(
                                                guild_id = %params.guild_id,
                                                mode = %desc.mode,
                                                dave_protocol_version = ?desc.dave_protocol_version,
                                                "voice SessionDescription received — UDP cipher ready"
                                            );
                                        }
                                    }
                                }
                            }
                            21 | 22 | 24 | 31 => {
                                for reply in dave.control(op, &val["d"], &params)? {
                                    gateway_send!(reply);
                                }
                            }
                            other => {
                                debug!(guild_id = %params.guild_id, op = other, "voice gateway event");
                            }
                        }
                    }
                    Ok(Message::Binary(bytes)) => {
                        // Gateway v8 prefixes inbound binary opcodes with a big-endian sequence.
                        if let [hi, lo, op, data @ ..] = bytes.as_ref() {
                            seq_ack = Some(u16::from_be_bytes([*hi, *lo]).into());
                            for reply in dave.binary(*op, data)? {
                                gateway_send!(reply);
                            }
                        }
                    }
                    Ok(Message::Close(frame)) => {
                        let code = frame.as_ref().map(|f| u16::from(f.code));
                        let reason = frame.as_ref().map(|f| f.reason.to_string()).unwrap_or_default();
                        warn!(
                            guild_id = %params.guild_id,
                            close_code = ?code,
                            reason = %reason,
                            "voice gateway closed"
                        );
                        fb.closed(code.unwrap_or(1006),reason,true);return Ok(());
                    }
                    Err(err) => {
                        warn!(guild_id = %params.guild_id, error = %err, "voice gateway ws error");
                        break;
                    }
                    _ => {}
                }
            }

            jitter = pacer.tick(), if has_active_audio => {
                if let (Some(pipe), Some(udp), Some(c)) = (pipeline.as_mut(), udp_client.as_ref(), cipher.as_mut()) {
                    let Some((position,end))=fb.position() else {pipeline=None;continue};
                    if end.is_some_and(|t|position>=t){pipeline=None;source=None;fb.finish(PlaybackEnd::Finished);continue}
                    // Do not wait for network I/O inside the heartbeat loop.
                    let Some(frame) = pipe.next_frame().now_or_never() else {
                        pacer.mark_nulled();fb.missed();fb.buffering();starvation=(starvation+2).min(7);rebuffer=(3+starvation).min((cfg.lavalink.buffer_duration_ms/20).clamp(3,10) as usize);last_send=None;
                        continue;
                    };
                    match frame {
                        Ok(Some(audio)) => {
                            let opus_pkt = match output.packet(audio) {
                                Ok(packet) => packet,
                                Err(err) => {
                                    warn!(%err, "audio encoding failed");
                                    pacer.mark_nulled();fb.missed();
                                    continue;
                                }
                            };
                            let hdr = RtpHeader::new(rtp_seq, rtp_ts, ssrc);
                            let payload = match dave.session.as_mut() {
                                Some(session) => match session.encrypt_opus(&opus_pkt) {
                                    Ok(frame) => frame,
                                    Err(err) => {
                                        warn!(%err, "DAVE encryption failed, dropping frame");
                                        pacer.mark_nulled();fb.missed();
                                        continue;
                                    }
                                },
                                None => std::borrow::Cow::Borrowed(&opus_pkt[..]),
                            };
                            match c.seal_rtpsize(&hdr, &payload) {
                                Ok(pkt) => {
                                    if udp.send_packet(&pkt).await.is_ok() {
                                        if first_packet {
                                            info!(guild_id = %params.guild_id, "first audio packet sent to Discord UDP");
                                            first_packet = false;
                                        }
                                        let now=Instant::now();
                                        if let Some(prev)=last_send{fb.sessions.record_gap(now.duration_since(prev));}
                                        if now.duration_since(last_progress)<Duration::from_millis(40) && rtp_seq%100==0 {starvation=starvation.saturating_sub(1);}last_send=Some(now);send_errors=0;
                                        pacer.mark_sent(jitter);fb.sent();last_progress=now;
                                    } else {
                                        send_errors+=1;fb.sessions.send_error();
                                        anyhow::ensure!(send_errors<5,"repeated UDP send failures");
                                        pacer.mark_nulled();fb.missed();
                                    }
                                }
                                Err(err) => {
                                    error!(guild_id = %params.guild_id, error = %err, "cipher seal failed");
                                    break;
                                }
                            }
                            rtp_seq = rtp_seq.wrapping_add(1);
                            rtp_ts = rtp_ts.wrapping_add(FRAME_SAMPLES_PER_CHANNEL as u32);
                        }
                        Ok(None) => {
                            info!(guild_id = %params.guild_id, "audio pipeline EOF");
                            pipeline=None;source=None;fb.finish(PlaybackEnd::Finished);
                        }
                        Err(err) => {
                            warn!(guild_id = %params.guild_id, error = %err, "audio pipeline error");
                            pipeline=None;fb.buffering();
                            if let Some(src)=source.as_ref().filter(|s|!retried && s.track.is_seekable){
                                retried=true;resolution=src.open(position);
                            }else{source=None;fb.finish(PlaybackEnd::Failed("Media read failed"));}

                        }
                    }
                }
            }
        }
    }

    anyhow::bail!("voice gateway disconnected")
}

#[derive(Default)]
struct DaveGateway {
    session: Option<davey::DaveSession>,
    downgrades: std::collections::HashSet<u16>,
    early_sender: Option<Vec<u8>>,
}

fn binary_message(op: u8, data: &[u8]) -> Message {
    let mut bytes = Vec::with_capacity(1 + data.len());
    bytes.push(op);
    bytes.extend_from_slice(data);
    Message::Binary(bytes.into())
}

fn transition_message(op: u8, id: u16) -> Message {
    Message::Text(
        serde_json::json!({"op":op,"d":{"transition_id":id}})
            .to_string()
            .into(),
    )
}

impl DaveGateway {
    fn can_send(&self) -> bool {
        self.session
            .as_ref()
            .is_none_or(|s| s.is_ready() && s.can_encrypt())
    }

    fn start(
        &mut self,
        params: &VoiceConnectParams,
        version: std::num::NonZeroU16,
    ) -> anyhow::Result<Message> {
        let guild_id = params.guild_id.parse::<u64>()?;
        let user_id = params.user_id.parse::<u64>()?;
        let channel_id = params
            .channel_id
            .as_deref()
            .map(str::parse)
            .transpose()?
            .ok_or_else(|| anyhow::anyhow!("missing voice channel ID"))?;
        let mut session = if let Some(mut existing) = self.session.take() {
            // Reinitialization retains the gateway's external sender.
            existing.reinit(version, user_id, channel_id, None)?;
            existing
        } else {
            davey::DaveSession::new(version, user_id, channel_id, None)?
        };
        if let Some(sender) = self.early_sender.take() {
            session.set_external_sender(&sender)?;
        }
        let package = session.create_key_package()?;
        self.session = Some(session);
        self.downgrades.clear();
        info!(guild_id, channel_id, %version, "DAVE sending MLS key package");
        Ok(binary_message(26, &package))
    }

    fn recover(&mut self) -> anyhow::Result<Message> {
        let s = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("DAVE reset without session"))?;
        warn!("DAVE resetting MLS session and sending fresh key package");
        s.reinit(s.protocol_version(), s.user_id(), s.channel_id(), None)?;
        self.downgrades.clear();
        Ok(binary_message(26, &s.create_key_package()?))
    }

    fn prepare(&mut self, id: u16, version: u16) -> anyhow::Result<Vec<Message>> {
        let s = self
            .session
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("DAVE transition without session"))?;
        s.prepare_transition(id, version)?;
        info!(
            id,
            version,
            ready = s.can_encrypt(),
            "DAVE transition prepared"
        );
        // Transition zero is applied immediately by davey.
        if id == 0 {
            if version == 0 {
                *self = Self::default();
            }
            return Ok(vec![]);
        }
        if version == 0 {
            self.downgrades.insert(id);
        }
        Ok(vec![transition_message(23, id)])
    }

    fn control(
        &mut self,
        op: u8,
        data: &Value,
        params: &VoiceConnectParams,
    ) -> anyhow::Result<Vec<Message>> {
        match op {
            21 => self.prepare(
                serde_json::from_value(data["transition_id"].clone())?,
                serde_json::from_value(data["protocol_version"].clone())?,
            ),
            22 => {
                let id: u16 = serde_json::from_value(data["transition_id"].clone())?;
                if let Some(s) = self.session.as_mut() {
                    if s.execute_transition(id)? {
                        info!(id, ready = s.can_encrypt(), "DAVE transition executed");
                        if self.downgrades.remove(&id) {
                            *self = Self::default();
                        }
                    }
                }
                Ok(vec![])
            }
            24 if data["epoch"] == 1 => {
                let version = serde_json::from_value(data["protocol_version"].clone())?;
                Ok(vec![self.start(params, version)?])
            }
            31 => Ok(vec![self.recover()?]),
            _ => Ok(vec![]),
        }
    }

    fn binary(&mut self, op: u8, data: &[u8]) -> anyhow::Result<Vec<Message>> {
        let Some(s) = self.session.as_mut() else {
            if op == 25 {
                self.early_sender = Some(data.to_vec());
            }
            return Ok(vec![]);
        };
        match op {
            25 => s.set_external_sender(data)?,
            27 => {
                use davey::ProposalsOperationType;
                let (kind, proposals) = match data {
                    [0, rest @ ..] => (ProposalsOperationType::APPEND, rest),
                    [1, rest @ ..] => (ProposalsOperationType::REVOKE, rest),
                    _ => anyhow::bail!("invalid DAVE proposal operation"),
                };
                if let Some(mut result) = s.process_proposals(kind, proposals, None)? {
                    if let Some(welcome) = result.welcome {
                        result.commit.extend(welcome);
                    }
                    return Ok(vec![binary_message(28, &result.commit)]);
                }
            }
            29 | 30 => {
                let [hi, lo, payload @ ..] = data else {
                    anyhow::bail!("missing DAVE transition ID")
                };
                let id = u16::from_be_bytes([*hi, *lo]);
                let version = s.protocol_version().get();
                let result: anyhow::Result<bool> = if op == 29 {
                    s.process_commit(payload).map_err(Into::into)
                } else {
                    s.process_welcome(payload, None)
                        .map(|_| true)
                        .map_err(Into::into)
                };
                match result {
                    Ok(true) => return self.prepare(id, version),
                    Ok(false) => debug!(id, "DAVE ignored commit while awaiting welcome"),
                    Err(err) => {
                        warn!(op, id, %err, "DAVE invalid commit or welcome");
                        return Ok(vec![transition_message(31, id), self.recover()?]);
                    }
                }
            }
            31 => return Ok(vec![self.recover()?]),
            _ => {}
        }
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dave_handshake_blocks_audio_and_refreshes_key_package() {
        let params = VoiceConnectParams {
            channel_id: Some("42".into()),
            guild_id: "17".into(),
            user_id: "23".into(),
            session_id: String::new(),
            token: String::new(),
            endpoint: String::new(),
        };
        let mut gateway = DaveGateway::default();
        assert!(gateway.can_send());
        let epoch = serde_json::json!({"epoch":1, "protocol_version":1});
        let first = gateway.control(24, &epoch, &params).unwrap();
        assert!(
            matches!(&first[..], [Message::Binary(bytes)] if bytes.len() > 1 && bytes[0] == 26)
        );
        assert_eq!(gateway.session.as_ref().unwrap().channel_id(), 42);
        assert!(!gateway.can_send());
        let fresh = gateway.binary(31, &[]).unwrap();
        assert!(matches!(&fresh[..], [Message::Binary(bytes)] if bytes[0] == 26));
        assert_ne!(first, fresh);
        assert!(!gateway.can_send());

        let transition = serde_json::json!({"transition_id":7, "protocol_version":0});
        assert_eq!(
            gateway.control(21, &transition, &params).unwrap(),
            vec![transition_message(23, 7)]
        );
        assert!(!gateway.can_send());
        gateway.control(22, &transition, &params).unwrap();
        assert!(gateway.session.is_none());
    }

    #[test]
    fn opus_passthrough_avoids_codec_allocation_until_mixed() {
        let mut output = Output::default();
        let bytes = OpusEncoder::new()
            .unwrap()
            .encode(&vec![1000; crate::audio::FRAME_SAMPLES])
            .unwrap();
        assert_eq!(
            output.packet(AudioFrame::Opus(bytes.clone())).unwrap(),
            bytes
        );
        assert!(output.encoder.is_none() && output.decoder.is_none());
        output.set_mix(DspConfig {
            volume: 0.5,
            ..Default::default()
        });
        let mixed = output.packet(AudioFrame::Opus(bytes)).unwrap();
        assert_eq!(opus::packet::get_nb_samples(&mixed, 48000).unwrap(), 960);
        assert!(output.encoder.is_some() && output.decoder.is_some());
    }

    #[test]
    fn normalization_preserves_silence_and_resets_gain() {
        let mut out = Output::default();
        out.settings.normalize_volume = true;
        out.packet(AudioFrame::Pcm(vec![0.; 1920])).unwrap();
        assert_eq!(out.level, Some(1.));
        out.packet(AudioFrame::Pcm(vec![0.7; 1920])).unwrap();
        assert!(out.level.unwrap() < 1.);
        out.reset();
        assert_eq!(out.level, None);
    }
    #[test]
    fn boosted_stereo_is_limited_before_opus() {
        let mut out = Output::default();
        for boost in [1.0, 1.25, 1.5, 5.0] {
            let mut x = [1.14 * boost, -0.57 * boost, 0.1, 0.];
            out.limit(&mut x);
            assert!(x.iter().all(|v| v.abs() <= 0.89001));
            assert!((x[0] + 2. * x[1]).abs() < 1e-5);
        }
        assert!(select_encryption_mode(&[]).is_err());
    }

    #[test]
    fn normalizes_voice_endpoint() {
        assert_eq!(
            normalize_ws_url("c-dfw08-abc.discord.media:443"),
            "wss://c-dfw08-abc.discord.media:443/?v=8"
        );
        assert_eq!(
            normalize_ws_url("wss://voice.discord.media/"),
            "wss://voice.discord.media/?v=8"
        );
    }
}

#[cfg(test)]
#[path = "playback_test.rs"]
mod playback_test;
