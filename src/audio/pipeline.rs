//! Bounded native demux and decode. The voice task never blocks on the media socket.
use super::{FRAME_SAMPLES, FRAME_SAMPLES_PER_CHANNEL};
use anyhow::{ensure, Context, Result};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use std::{
    io::{self, Read, Seek, SeekFrom},
    sync::OnceLock,
    time::Duration,
};
use symphonia::core::{
    codecs::audio::well_known::CODEC_ID_OPUS,
    formats::{probe::Hint, SeekMode, SeekTo, TrackType},
    io::{MediaSource, MediaSourceStream},
    units::Time,
};
use tokio::sync::mpsc;

pub struct PipelineConfig {
    pub input: String,
    pub user_agent: Option<String>,
    start_ms: u64,
    pub settings: crate::config::LavalinkConfig,
}
impl PipelineConfig {
    pub fn new(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            user_agent: None,
            start_ms: 0,
            settings: Default::default(),
        }
    }
    pub fn with_start_position_ms(mut self, ms: u64) -> Self {
        self.start_ms = ms;
        self
    }
}

pub enum AudioFrame {
    Opus(Vec<u8>),
    Pcm(Vec<f32>),
}
type Sender = mpsc::Sender<Result<AudioFrame>>;
pub struct AudioPipeline {
    queue: mpsc::Receiver<Result<AudioFrame>>,
    pre: std::collections::VecDeque<AudioFrame>,
}
impl AudioPipeline {
    pub async fn open(config: PipelineConfig) -> Result<Self> {
        static ADMISSION: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(128);
        let permit = ADMISSION
            .try_acquire()
            .context("native decoder capacity reached")?;
        let frames = (config.settings.frame_buffer_duration_ms.clamp(200, 2000) / 20) as usize;
        let prefill = (config.settings.buffer_duration_ms.clamp(20, 400) / 20) as usize;
        let (tx, mut queue) = mpsc::channel(frames);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            if let Err(e) = demux(config, &tx) {
                let _ = tx.blocking_send(Err(e));
            }
        });
        let mut pre = std::collections::VecDeque::new();
        pre.push_back(queue.recv().await.context("empty audio stream")??);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(350);
        while pre.len() < prefill.min(frames) {
            match tokio::time::timeout_at(deadline, queue.recv()).await {
                Ok(Some(result)) => pre.push_back(result?),
                _ => break,
            }
        }
        Ok(Self { queue, pre })
    }
    pub fn buffered(&self) -> usize {
        self.pre.len() + self.queue.len()
    }
    pub fn closed(&self) -> bool {
        self.queue.is_closed()
    }
    pub async fn next_frame(&mut self) -> Result<Option<AudioFrame>> {
        if let Some(frame) = self.pre.pop_front() {
            return Ok(Some(frame));
        }
        self.queue.recv().await.transpose()
    }
}

// Symphonia requires synchronous, seekable input. Bridge HTTP on the blocking
// decoder thread, retaining unread bytes and reopening only on actual seeks.
struct HttpSource {
    url: String,
    agent: Option<String>,
    response: Option<reqwest::Response>,
    buf: io::Cursor<Vec<u8>>,
    pos: u64,
    len: Option<u64>,
    seekable: bool,
    range_start: u64,
    validator: Option<reqwest::header::HeaderValue>,
    tx: Sender,
}
impl HttpSource {
    fn open(cfg: PipelineConfig, tx: Sender) -> io::Result<Self> {
        let mut s = Self {
            url: cfg.input,
            agent: cfg.user_agent,
            response: None,
            buf: io::Cursor::default(),
            pos: 0,
            len: None,
            seekable: false,
            range_start: 0,
            validator: None,
            tx,
        };
        s.connect()?;
        Ok(s)
    }
    fn connect(&mut self) -> io::Result<()> {
        static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
        let client = HTTP.get_or_init(|| reqwest::Client::new());
        let mut req = client
            .get(&self.url)
            .header("Range", format!("bytes={}-", self.pos));
        if let Some(a) = &self.agent {
            req = req.header("User-Agent", a);
        }
        if let Some(tag) = &self.validator {
            req = req.header("If-Range", tag)
        }
        let res = tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                _ = self.tx.closed() => Err(io::Error::other("cancelled")),
                result = tokio::time::timeout(Duration::from_secs(10), req.send()) =>
                    result.map_err(io::Error::other)?.map_err(|e| io::Error::other(e.without_url()))
            }
        })?;
        let tag = res
            .headers()
            .get("etag")
            .filter(|v| !v.as_bytes().starts_with(b"W/"))
            .cloned();
        if self.validator.is_some() && self.validator != tag {
            return Err(io::Error::other("media identity changed"));
        }
        self.validator = tag;
        if res.status() == 206 {
            let range = res
                .headers()
                .get("content-range")
                .and_then(|h| h.to_str().ok())
                .and_then(|r| r.strip_prefix("bytes "))
                .and_then(|r| r.split_once('/'))
                .ok_or_else(|| io::Error::other("missing media range"))?;
            if range
                .0
                .split_once('-')
                .and_then(|(n, _)| n.parse::<u64>().ok())
                != Some(self.pos)
            {
                return Err(io::Error::other("non-contiguous media range"));
            }
            let end = range
                .0
                .split_once('-')
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .ok_or_else(|| io::Error::other("invalid range end"))?;
            let total = range.1.parse::<u64>().ok();
            if end < self.pos
                || total.is_some_and(|len| end >= len)
                || (self.len.is_some() && self.len != total)
                || res.content_length().is_some_and(|n| {
                    end.checked_sub(self.pos).and_then(|d| d.checked_add(1)) != Some(n)
                })
            {
                return Err(io::Error::other("inconsistent media range"));
            }
            self.len = total;
            self.seekable = true;
        } else if res.status() == 200 && self.pos == 0 {
            self.len = res.content_length();
            self.seekable = false;
        } else {
            return Err(io::Error::other(format!("media HTTP {}", res.status())));
        }
        self.range_start = self.pos;
        self.response = Some(res);
        Ok(())
    }
}
impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.seekable
    }
    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}
impl Seek for HttpSource {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let pos = match from {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => self.len.and_then(|l| l.checked_add_signed(n)),
        }
        .ok_or_else(|| io::Error::other("invalid media seek"))?;
        if pos != self.pos {
            if !self.seekable {
                return Err(io::Error::other("source cannot seek"));
            }
            self.pos = pos;
            self.response = None;
            self.buf = io::Cursor::default();
        }
        Ok(pos)
    }
}
impl Read for HttpSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.len.is_some_and(|n| self.pos >= n) {
            return Ok(0);
        }
        loop {
            let n = self.buf.read(out)?;
            if n > 0 {
                self.pos += n as u64;
                return Ok(n);
            }
            if self.response.is_none() {
                self.connect()?
            }
            let res = self.response.as_mut().unwrap();
            let chunk = tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    _ = self.tx.closed() => Err(io::Error::other("cancelled")),
                    result = tokio::time::timeout(Duration::from_secs(12), res.chunk()) =>
                    result.map_err(io::Error::other)?.map_err(|e| io::Error::other(e.without_url()))
                }
            })?;
            match chunk {
                Some(data) => self.buf = io::Cursor::new(data.to_vec()),
                None if self.pos > self.range_start
                    && self.seekable
                    && self.len.is_some_and(|l| self.pos < l) =>
                {
                    self.connect()?;
                }
                None if self.len.is_some_and(|len| self.pos < len) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated media",
                    ));
                }
                None => return Ok(0),
            }
        }
    }
}

fn send(tx: &Sender, frame: AudioFrame) -> Result<()> {
    tx.blocking_send(Ok(frame))
        .map_err(|_| anyhow::anyhow!("playback stopped"))
}

fn demux(config: PipelineConfig, tx: &Sender) -> Result<()> {
    let start = config.start_ms;
    let quality = config.settings.resampling_quality.clone();
    let source = HttpSource::open(config, tx.clone())?;
    decode(Box::new(source), start, tx, &quality)
}

fn decode(source: Box<dyn MediaSource>, start: u64, tx: &Sender, quality: &str) -> Result<()> {
    let stream = MediaSourceStream::new(source, Default::default());
    let mut fmt = symphonia::default::get_probe().probe(
        &Hint::new(),
        stream,
        Default::default(),
        Default::default(),
    )?;
    let track = fmt
        .default_track(TrackType::Audio)
        .context("no audio track")?;
    let id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .context("unknown codec")?;
    let is_opus = params.codec == CODEC_ID_OPUS;
    let mut decoder = if is_opus {
        ensure!(
            params.channels.as_ref().is_none_or(|c| c.count() <= 2),
            "multichannel Opus unsupported"
        );
        None
    } else {
        Some(symphonia::default::get_codecs().make_audio_decoder(params, &Default::default())?)
    };
    if start > 0 {
        fmt.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: Time::from_millis_u64(start),
                track_id: Some(id),
            },
        )?;
    }
    let mut pcm = Vec::new();
    let mut frames = Framer {
        taps: match quality.to_ascii_uppercase().as_str() {
            "LOW" => 32,
            "MEDIUM" => 64,
            _ => 128,
        },
        ..Default::default()
    };
    let mut opus = None;
    while !tx.is_closed() {
        let Some(pkt) = fmt.next_packet()? else { break };
        if pkt.track_id != id {
            continue;
        }
        if let Some(dec) = decoder.as_mut() {
            let buf = dec.decode(&pkt)?;
            pcm.resize(buf.samples_interleaved(), 0f32);
            buf.copy_to_slice_interleaved(&mut pcm);
            frames.push(tx, &pcm, buf.spec().channels().count(), buf.spec().rate())?;
        } else {
            ensure!(!pkt.data.is_empty(), "empty Opus packet");
            let n = opus::packet::get_nb_samples(&pkt.data, 48000)?;
            if opus.is_none() && n == FRAME_SAMPLES_PER_CHANNEL && pkt.data.len() <= 1200 {
                send(tx, AudioFrame::Opus(pkt.data.into_vec()))?;
            } else {
                if opus.is_none() {
                    opus = Some(opus::Decoder::new(48000, opus::Channels::Stereo)?);
                }
                pcm.resize(5760 * 2, 0.);
                let n = opus
                    .as_mut()
                    .unwrap()
                    .decode_float(&pkt.data, &mut pcm, false)?;
                frames.push(tx, &pcm[..n * 2], 2, 48000)?;
            }
        }
    }
    frames.finish(tx)
}

#[derive(Default)]
struct Framer {
    rate: u32,
    resampler: Option<SincFixedIn<f32>>,
    input: [Vec<f32>; 2],
    pending: Vec<f32>,
    taps: usize,
    skip: usize,
    samples: u64,
    written: u64,
}
impl Framer {
    fn push(&mut self, tx: &Sender, pcm: &[f32], channels: usize, rate: u32) -> Result<()> {
        ensure!(
            (1..=2).contains(&channels) && (8000..=192000).contains(&rate),
            "expected mono or stereo audio at a supported rate"
        );
        if self.rate == 0 {
            self.rate = rate;
            if rate != 48000 {
                let ratio = 48000. / rate as f64;
                let rs = SincFixedIn::new(
                    ratio,
                    1.,
                    SincInterpolationParameters {
                        sinc_len: self.taps.max(32),
                        f_cutoff: 0.94 * ratio.min(1.) as f32,
                        interpolation: SincInterpolationType::Linear,
                        oversampling_factor: 128,
                        window: WindowFunction::BlackmanHarris2,
                    },
                    1024,
                    2,
                )?;
                self.skip = rs.output_delay();
                self.resampler = Some(rs);
            }
        }
        ensure!(rate == self.rate, "sample rate changed");
        for pair in pcm.chunks_exact(channels) {
            self.samples += 1;
            let (l, r) = (pair[0], pair[1.min(channels - 1)]);
            if self.resampler.is_some() {
                self.input[0].push(l);
                self.input[1].push(r);
                if self.input[0].len() == 1024 {
                    self.convert(tx)?
                }
            } else {
                self.emit(tx, l, r)?
            }
        }
        Ok(())
    }
    fn convert(&mut self, tx: &Sender) -> Result<()> {
        let output = self
            .resampler
            .as_mut()
            .unwrap()
            .process(&self.input, None)?;
        for v in &mut self.input {
            v.clear()
        }
        for (&l, &r) in output[0].iter().zip(&output[1]) {
            if self.skip > 0 {
                self.skip -= 1;
                continue;
            }
            if self.written < self.samples * 48000 / self.rate as u64 {
                self.emit(tx, l, r)?
            }
        }
        Ok(())
    }
    fn emit(&mut self, tx: &Sender, l: f32, r: f32) -> Result<()> {
        self.written += 1;
        self.pending.extend([l, r]);
        if self.pending.len() == FRAME_SAMPLES {
            send(tx, AudioFrame::Pcm(std::mem::take(&mut self.pending)))?;
        }
        Ok(())
    }
    fn finish(mut self, tx: &Sender) -> Result<()> {
        while self.resampler.is_some() && self.written < self.samples * 48000 / self.rate as u64 {
            for v in &mut self.input {
                v.resize(1024, 0.)
            }
            self.convert(tx)?;
        }
        if !self.pending.is_empty() {
            self.pending.resize(FRAME_SAMPLES, 0.);
            send(tx, AudioFrame::Pcm(self.pending))?
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_one_second_mono_to_exact_stereo_frames() {
        let (tx, mut rx) = mpsc::channel(64);
        let mut framer = Framer::default();
        for chunk in vec![0.25; 44100].chunks(1024) {
            framer.push(&tx, chunk, 1, 44100).unwrap();
        }
        framer.finish(&tx).unwrap();
        assert_eq!(rx.len(), 50);
        while let Ok(Ok(AudioFrame::Pcm(pcm))) = rx.try_recv() {
            assert_eq!(pcm.len(), 1920);
            assert!(pcm.chunks_exact(2).all(|s| s[0] == s[1]));
            assert!(pcm[512] > 0.23);
        }
    }

    #[test]
    fn webm_demux_preserves_opus_packet() {
        // Minimal WebM with a single Opus SimpleBlock. EBML sizes fit one byte.
        fn element(id: &[u8], data: &[u8]) -> Vec<u8> {
            assert!(data.len() < 127);
            [id, &[0x80 | data.len() as u8], data].concat()
        }
        let header = element(&[0x1a, 0x45, 0xdf, 0xa3], &element(&[0x42, 0x82], b"webm"));
        let info = element(
            &[0x15, 0x49, 0xa9, 0x66],
            &[
                element(&[0x2a, 0xd7, 0xb1], &[0x0f, 0x42, 0x40]),
                element(&[0x4d, 0x80], b"test"),
                element(&[0x57, 0x41], b"test"),
            ]
            .concat(),
        );
        let audio = element(
            &[0xe1],
            &[
                element(&[0xb5], &48000f32.to_be_bytes()),
                element(&[0x9f], &[2]),
            ]
            .concat(),
        );
        let track = element(
            &[0xae],
            &[
                element(&[0xd7], &[1]),
                element(&[0x73, 0xc5], &[1]),
                element(&[0x83], &[2]),
                element(&[0x86], b"A_OPUS"),
                element(&[0x23, 0xe3, 0x83], &20000000u32.to_be_bytes()),
                element(&[0x63, 0xa2], b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0"),
                audio,
            ]
            .concat(),
        );
        let tracks = element(&[0x16, 0x54, 0xae, 0x6b], &track);
        let packet = [0xf8, 0xff, 0xfe];
        let block = element(&[0xa3], &[&[0x81, 0, 0, 0x80][..], &packet].concat());
        let cluster = element(
            &[0x1f, 0x43, 0xb6, 0x75],
            &[element(&[0xe7], &[0]), block].concat(),
        );
        let segment = [info, tracks, cluster, element(&[0xec], &[0; 64])].concat();
        let size = (0x4000 | segment.len() as u16).to_be_bytes();
        let data = [header, vec![0x18, 0x53, 0x80, 0x67], size.to_vec(), segment].concat();
        let (tx, mut rx) = mpsc::channel(2);
        decode(Box::new(io::Cursor::new(data)), 0, &tx, "HIGH").unwrap();
        let AudioFrame::Opus(raw) = rx.try_recv().unwrap().unwrap() else {
            panic!("unexpected PCM")
        };
        assert_eq!(raw, packet);
    }
}
