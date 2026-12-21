//! Bounded, standalone Tokio benchmark for [`cinder::audio::OpusEncoder`].
//!
//! Synthetic 20 ms stereo 48 kHz sine PCM is fed to one encoder per stream at
//! 1, 10, 25 and 50 concurrent streams (configurable), each stream paced with
//! absolute `sleep_until` deadlines exactly like a voice loop. Per level it
//! reports:
//!
//! * paced throughput (frames/s, audio-seconds per wall second),
//! * measured wake latency percentiles (how late `sleep_until` actually fired),
//! * missed deadlines (wake + encode did not fit the frame budget),
//! * per-frame encode cost and the share of the frame budget it consumes,
//! * unpaced burst throughput at the same concurrency, to show raw capacity.
//!
//! Everything is bounded: fixed frame counts, a fixed pre-generated PCM pool,
//! no channels, no unbounded queues, no networking, no subprocesses. The only
//! dependencies are `tokio` and the crate itself.
//!
//! ```text
//! cargo run --release --example quality_bench -- --seconds 5 --concurrency 1,10,25,50
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use cinder::audio::{OpusEncoder, OPUS_CHANNELS, OPUS_FRAME_SAMPLES, OPUS_SAMPLE_RATE};
use tokio::sync::Barrier;
use tokio::time::{sleep_until, Instant as TokioInstant};

/// Samples per channel in one Opus frame (960 for 20 ms at 48 kHz).
const FRAME_SAMPLES_PER_CHANNEL: usize = OPUS_FRAME_SAMPLES;
/// Interleaved `i16` samples per frame (1920 for stereo).
const FRAME_SAMPLES: usize = FRAME_SAMPLES_PER_CHANNEL * OPUS_CHANNELS as usize;
/// Frame duration in microseconds, derived from the encoder constants.
const FRAME_PERIOD_MICROS: u64 = OPUS_FRAME_SAMPLES as u64 * 1_000_000 / OPUS_SAMPLE_RATE as u64;
/// Frames per second of audio (50).
const FRAMES_PER_SECOND: u64 = OPUS_SAMPLE_RATE as u64 / OPUS_FRAME_SAMPLES as u64;

/// Unique PCM frames generated once and cycled by every stream (1 s of audio).
const PCM_POOL_FRAMES: usize = 50;
/// Upper bound on retained latency/encode samples per stream.
const MAX_SAMPLES_PER_STREAM: u64 = 8_000;
/// Hard caps so a typo cannot turn the bench into an OOM.
const MAX_CONCURRENCY: usize = 256;
const MAX_SECONDS: f64 = 600.0;
const MAX_BURST_FRAMES: usize = 20_000;
const DEFAULT_LEVELS: [usize; 4] = [1, 10, 25, 50];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = match parse_args() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("quality_bench: {err}");
            eprintln!("try --help");
            std::process::exit(2);
        }
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("cinder-bench")
        .build()?;
    let workers = runtime.metrics().num_workers();
    let result = runtime.block_on(run(&config, workers));
    runtime.shutdown_timeout(Duration::from_millis(100));
    result
}

async fn run(config: &Config, workers: usize) -> Result<(), Box<dyn std::error::Error>> {
    print_header(config, workers);

    let pool = Arc::new(build_pcm_pool());
    let mut reports = Vec::with_capacity(config.levels.len());
    for &streams in &config.levels {
        let report = run_level(streams, config, &pool).await?;
        print_level(&report, config);
        reports.push(report);
    }
    print_summary(&reports, config);

    let errors: u64 = reports
        .iter()
        .map(|r| r.paced.errors + r.burst.as_ref().map_or(0, |b| b.errors))
        .sum();
    if errors > 0 {
        return Err(format!("{errors} opus encode error(s); see warnings above").into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// configuration
// ---------------------------------------------------------------------------

struct Config {
    seconds: f64,
    levels: Vec<usize>,
    warmup_ms: u64,
    deadline_ms: f64,
    burst_frames: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            seconds: 3.0,
            levels: DEFAULT_LEVELS.to_vec(),
            warmup_ms: 250,
            deadline_ms: FRAME_PERIOD_MICROS as f64 / 1000.0,
            burst_frames: 500,
        }
    }
}

fn parse_args() -> Result<Config, String> {
    let mut config = Config::default();
    let mut levels: Option<Vec<usize>> = None;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        let mut next_value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| args.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };

        match flag.as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "--seconds" => {
                let value: f64 = next_value("--seconds")?
                    .parse()
                    .map_err(|_| "--seconds must be a number".to_string())?;
                if !(value.is_finite() && value > 0.0 && value <= MAX_SECONDS) {
                    return Err(format!("--seconds must be in (0, {MAX_SECONDS}]"));
                }
                config.seconds = value;
            }
            "--concurrency" | "--streams" => {
                let raw = next_value("--concurrency")?;
                let mut list = Vec::new();
                for part in raw.split(',') {
                    let n: usize = part
                        .trim()
                        .parse()
                        .map_err(|_| format!("bad concurrency value {part:?}"))?;
                    if n == 0 || n > MAX_CONCURRENCY {
                        return Err(format!("concurrency must be in 1..={MAX_CONCURRENCY}"));
                    }
                    if !list.contains(&n) {
                        list.push(n);
                    }
                }
                if list.is_empty() {
                    return Err("--concurrency needs at least one value".to_string());
                }
                levels = Some(list);
            }
            "--warmup-ms" => {
                let value: u64 = next_value("--warmup-ms")?
                    .parse()
                    .map_err(|_| "--warmup-ms must be an integer".to_string())?;
                if value > 10_000 {
                    return Err("--warmup-ms must be <= 10000".to_string());
                }
                config.warmup_ms = value;
            }
            "--deadline-ms" => {
                let value: f64 = next_value("--deadline-ms")?
                    .parse()
                    .map_err(|_| "--deadline-ms must be a number".to_string())?;
                if !(value.is_finite() && value > 0.0 && value <= 1000.0) {
                    return Err("--deadline-ms must be in (0, 1000]".to_string());
                }
                config.deadline_ms = value;
            }
            "--burst-frames" => {
                let value: usize = next_value("--burst-frames")?
                    .parse()
                    .map_err(|_| "--burst-frames must be an integer".to_string())?;
                if value > MAX_BURST_FRAMES {
                    return Err(format!("--burst-frames must be <= {MAX_BURST_FRAMES}"));
                }
                config.burst_frames = value;
            }
            other => return Err(format!("unknown flag {other:?}")),
        }
    }

    if let Some(list) = levels {
        config.levels = list;
    }
    Ok(config)
}

fn print_usage() {
    println!(
        "quality_bench - bounded Opus encode benchmark for cinder\n\
         \n\
         Encodes synthetic 20 ms stereo 48 kHz sine PCM through one\n\
         cinder::audio::OpusEncoder per stream and reports paced throughput,\n\
         wake latency percentiles and missed deadlines.\n\
         \n\
         Usage: cargo run --release --example quality_bench -- [options]\n\
         \n\
         Options:\n\
           --seconds <f64>         paced seconds per level       [default 3.0]\n\
           --concurrency <list>    comma separated stream counts [default 1,10,25,50]\n\
           --warmup-ms <u64>       excluded warmup per level     [default 250]\n\
           --deadline-ms <f64>     wake+encode budget per frame  [default 20.0]\n\
           --burst-frames <usize>  unpaced frames per stream     [default 500, 0 disables]\n\
           -h, --help              show this help\n\
         \n\
         Environment:\n\
           TOKIO_WORKER_THREADS    tokio runtime workers (default: core count)"
    );
}

// ---------------------------------------------------------------------------
// PCM generation
// ---------------------------------------------------------------------------

/// One second of phase-continuous stereo sine, as 50 complete 20 ms frames.
///
/// A small three-tone mix plus a slow amplitude sweep keeps consecutive frames
/// distinct, so the encoder sees varying content instead of a looped buffer.
fn build_pcm_pool() -> Vec<Vec<i16>> {
    let two_pi = std::f32::consts::TAU;
    let mut pool = Vec::with_capacity(PCM_POOL_FRAMES);

    for frame_index in 0..PCM_POOL_FRAMES {
        let gain = 0.42 + 0.16 * (two_pi * frame_index as f32 / PCM_POOL_FRAMES as f32).sin();
        let mut frame = Vec::with_capacity(FRAME_SAMPLES);
        for sample in 0..FRAME_SAMPLES_PER_CHANNEL {
            let n = frame_index * FRAME_SAMPLES_PER_CHANNEL + sample;
            let t = n as f32 / OPUS_SAMPLE_RATE as f32;
            let mixed = gain * (two_pi * 440.0 * t).sin()
                + 0.22 * (two_pi * 660.0 * t).sin()
                + 0.08 * (two_pi * 1200.0 * t).sin();
            let value = (mixed.clamp(-1.0, 1.0) * 32_000.0) as i16;
            for _ in 0..OPUS_CHANNELS {
                frame.push(value);
            }
        }
        pool.push(frame);
    }
    pool
}

// ---------------------------------------------------------------------------
// per-stream workers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Plan {
    stream: usize,
    streams: usize,
    paced_frames: u64,
    warmup_frames: u64,
    sample_stride: u64,
    budget: Duration,
}

struct PacedRun {
    stats: Stats,
    /// Scheduled deadline of the first measured frame (warmup excluded).
    measured_start: Option<TokioInstant>,
    end: TokioInstant,
}

/// Paced voice loop: wake on an absolute deadline, encode exactly one frame.
async fn paced_stream(
    mut encoder: OpusEncoder,
    plan: Plan,
    pool: Arc<Vec<Vec<i16>>>,
    barrier: Arc<Barrier>,
) -> PacedRun {
    barrier.wait().await;

    let started = TokioInstant::now();
    // Spread stream phases across one frame period so streams do not wake in
    // lockstep, while still measuring each stream against its own deadline.
    let offset = Duration::from_micros(FRAME_PERIOD_MICROS)
        .mul_f64(plan.stream as f64 / plan.streams as f64);
    let frame_period = Duration::from_micros(FRAME_PERIOD_MICROS);
    let mut deadline = started + offset;
    let mut cursor = plan.stream % pool.len();
    let mut stats = Stats::default();
    let mut measured_start = None;

    for frame_index in 0..plan.paced_frames {
        sleep_until(deadline).await;
        let woke = TokioInstant::now();
        let wake_late = woke.saturating_duration_since(deadline);

        let frame = &pool[cursor];
        cursor += 1;
        if cursor == pool.len() {
            cursor = 0;
        }

        let encode_start = Instant::now();
        let encoded = encoder.encode(frame);
        let encode_ns = encode_start.elapsed().as_nanos() as u64;

        match encoded {
            Ok(packet) => stats.bytes += packet.len() as u64,
            Err(err) => {
                stats.errors += 1;
                if stats.first_error.is_none() {
                    stats.first_error = Some(err.to_string());
                }
            }
        }

        if frame_index == plan.warmup_frames {
            // The audio of this frame occupies the period ending at `deadline`,
            // so the measured wall window starts one period earlier.
            measured_start = Some(deadline.checked_sub(frame_period).unwrap_or(deadline));
        }
        if frame_index >= plan.warmup_frames {
            stats.frames += 1;
            let wake_ns = wake_late.as_nanos() as u64;
            stats.wake_max = stats.wake_max.max(wake_ns);
            stats.encode_max = stats.encode_max.max(encode_ns);
            if plan.sample_stride <= 1 || frame_index.is_multiple_of(plan.sample_stride) {
                stats.wake.push(wake_ns);
                stats.encode.push(encode_ns);
            }
            if wake_late + Duration::from_nanos(encode_ns) >= plan.budget {
                stats.missed += 1;
            }
        }

        deadline += frame_period;
    }

    PacedRun {
        stats,
        measured_start,
        end: TokioInstant::now(),
    }
}

struct BurstRun {
    frames: u64,
    bytes: u64,
    errors: u64,
    first_error: Option<String>,
    start: TokioInstant,
    end: TokioInstant,
}

/// Unpaced loop: encode as fast as possible to expose raw capacity.
async fn burst_stream(
    mut encoder: OpusEncoder,
    frames: usize,
    pool: Arc<Vec<Vec<i16>>>,
    barrier: Arc<Barrier>,
) -> BurstRun {
    barrier.wait().await;
    let start = TokioInstant::now();
    let mut bytes = 0u64;
    let mut errors = 0u64;
    let mut first_error = None;
    let mut cursor = 0usize;

    for _ in 0..frames {
        let frame = &pool[cursor];
        cursor += 1;
        if cursor == pool.len() {
            cursor = 0;
        }
        match encoder.encode(frame) {
            Ok(packet) => bytes += packet.len() as u64,
            Err(err) => {
                errors += 1;
                if first_error.is_none() {
                    first_error = Some(err.to_string());
                }
            }
        }
    }

    BurstRun {
        frames: frames as u64,
        bytes,
        errors,
        first_error,
        start,
        end: TokioInstant::now(),
    }
}

// ---------------------------------------------------------------------------
// statistics
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Stats {
    frames: u64,
    bytes: u64,
    errors: u64,
    missed: u64,
    wake: Vec<u64>,
    encode: Vec<u64>,
    wake_max: u64,
    encode_max: u64,
    first_error: Option<String>,
}

impl Stats {
    fn merge(&mut self, mut other: Stats) {
        self.frames += other.frames;
        self.bytes += other.bytes;
        self.errors += other.errors;
        self.missed += other.missed;
        self.wake.append(&mut other.wake);
        self.encode.append(&mut other.encode);
        self.wake_max = self.wake_max.max(other.wake_max);
        self.encode_max = self.encode_max.max(other.encode_max);
        if self.first_error.is_none() {
            self.first_error = other.first_error;
        }
    }

    fn summarize(mut self) -> Summary {
        self.wake.sort_unstable();
        self.encode.sort_unstable();
        let encode_mean_ns = if self.encode.is_empty() {
            0.0
        } else {
            self.encode.iter().sum::<u64>() as f64 / self.encode.len() as f64
        };
        Summary {
            frames: self.frames,
            bytes: self.bytes,
            errors: self.errors,
            missed: self.missed,
            samples: self.wake.len(),
            first_error: self.first_error,
            wake_p50_ms: ns_to_ms(percentile(&self.wake, 50.0)),
            wake_p99_ms: ns_to_ms(percentile(&self.wake, 99.0)),
            wake_max_ms: ns_to_ms(self.wake_max),
            enc_mean_ms: encode_mean_ns / 1_000_000.0,
            enc_p99_ms: ns_to_ms(percentile(&self.encode, 99.0)),
            enc_max_ms: ns_to_ms(self.encode_max),
        }
    }
}

struct Summary {
    frames: u64,
    bytes: u64,
    errors: u64,
    missed: u64,
    samples: usize,
    first_error: Option<String>,
    wake_p50_ms: f64,
    wake_p99_ms: f64,
    wake_max_ms: f64,
    enc_mean_ms: f64,
    enc_p99_ms: f64,
    enc_max_ms: f64,
}

struct BurstReport {
    frames: u64,
    bytes: u64,
    errors: u64,
    first_error: Option<String>,
    wall: Duration,
}

struct LevelReport {
    streams: usize,
    stride: u64,
    paced_wall: Duration,
    paced: Summary,
    burst: Option<BurstReport>,
}

/// Nearest-rank percentile over an ascending slice.
fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

fn ns_to_ms(ns: u64) -> f64 {
    ns as f64 / 1_000_000.0
}

// ---------------------------------------------------------------------------
// level execution
// ---------------------------------------------------------------------------

async fn run_level(
    streams: usize,
    config: &Config,
    pool: &Arc<Vec<Vec<i16>>>,
) -> Result<LevelReport, Box<dyn std::error::Error>> {
    let frames_total = ((config.seconds * FRAMES_PER_SECOND as f64).round() as u64).max(1);
    let warmup_frames = (((config.warmup_ms as f64 / 1000.0) * FRAMES_PER_SECOND as f64).round()
        as u64)
        .min(frames_total / 2);
    let paced_frames = frames_total + warmup_frames;
    let sample_stride = paced_frames.div_ceil(MAX_SAMPLES_PER_STREAM).max(1);
    let budget = Duration::from_secs_f64(config.deadline_ms / 1000.0);

    let mut encoders = Vec::with_capacity(streams);
    for _ in 0..streams {
        encoders.push(OpusEncoder::new()?);
    }

    let barrier = Arc::new(Barrier::new(streams));
    let mut handles = Vec::with_capacity(streams);
    for (stream, encoder) in encoders.into_iter().enumerate() {
        let plan = Plan {
            stream,
            streams,
            paced_frames,
            warmup_frames,
            sample_stride,
            budget,
        };
        handles.push(tokio::spawn(paced_stream(
            encoder,
            plan,
            Arc::clone(pool),
            Arc::clone(&barrier),
        )));
    }

    let mut stats = Stats::default();
    let mut measured_start: Option<TokioInstant> = None;
    let mut paced_end: Option<TokioInstant> = None;
    for handle in handles {
        let run = handle.await?;
        stats.merge(run.stats);
        if let Some(start) = run.measured_start {
            measured_start = Some(measured_start.map_or(start, |cur| cur.min(start)));
        }
        paced_end = Some(paced_end.map_or(run.end, |cur| cur.max(run.end)));
    }

    let paced_wall = match (measured_start, paced_end) {
        (Some(start), Some(end)) => end.saturating_duration_since(start),
        _ => Duration::ZERO,
    };

    let burst = if config.burst_frames > 0 {
        Some(run_burst(streams, config.burst_frames, pool).await?)
    } else {
        None
    };

    Ok(LevelReport {
        streams,
        stride: sample_stride,
        paced_wall,
        paced: stats.summarize(),
        burst,
    })
}

async fn run_burst(
    streams: usize,
    frames: usize,
    pool: &Arc<Vec<Vec<i16>>>,
) -> Result<BurstReport, Box<dyn std::error::Error>> {
    let mut encoders = Vec::with_capacity(streams);
    for _ in 0..streams {
        encoders.push(OpusEncoder::new()?);
    }

    let barrier = Arc::new(Barrier::new(streams));
    let mut handles = Vec::with_capacity(streams);
    for encoder in encoders {
        handles.push(tokio::spawn(burst_stream(
            encoder,
            frames,
            Arc::clone(pool),
            Arc::clone(&barrier),
        )));
    }

    let mut total_frames = 0u64;
    let mut bytes = 0u64;
    let mut errors = 0u64;
    let mut first_error = None;
    let mut start: Option<TokioInstant> = None;
    let mut end: Option<TokioInstant> = None;

    for handle in handles {
        let run = handle.await?;
        total_frames += run.frames;
        bytes += run.bytes;
        errors += run.errors;
        if first_error.is_none() {
            first_error = run.first_error;
        }
        start = Some(start.map_or(run.start, |cur| cur.min(run.start)));
        end = Some(end.map_or(run.end, |cur| cur.max(run.end)));
    }

    let wall = match (start, end) {
        (Some(start), Some(end)) => end.saturating_duration_since(start),
        _ => Duration::ZERO,
    };

    Ok(BurstReport {
        frames: total_frames,
        bytes,
        errors,
        first_error,
        wall,
    })
}

// ---------------------------------------------------------------------------
// reporting
// ---------------------------------------------------------------------------

fn print_header(config: &Config, workers: usize) {
    let cores = std::thread::available_parallelism().map_or(0, |n| n.get());
    let levels = config
        .levels
        .iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(", ");

    println!("cinder / Opus encoder quality bench");
    println!(
        "  build            : {}{}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        if cfg!(debug_assertions) {
            "  !! debug build, numbers are far worse than release"
        } else {
            ""
        }
    );
    println!("  tokio workers    : {workers} (cores: {cores})");
    println!(
        "  frame            : {:.3} ms, {} samples/ch, {} ch, {} Hz",
        FRAME_PERIOD_MICROS as f64 / 1000.0,
        FRAME_SAMPLES_PER_CHANNEL,
        OPUS_CHANNELS,
        OPUS_SAMPLE_RATE
    );
    println!("  concurrency      : {levels}");
    println!(
        "  duration / level : {:.2} s paced, {} ms warmup excluded",
        config.seconds, config.warmup_ms
    );
    println!(
        "  deadline budget  : {:.2} ms (wake + encode must fit)",
        config.deadline_ms
    );
    println!(
        "  burst            : {}",
        if config.burst_frames == 0 {
            "disabled".to_string()
        } else {
            format!("{} frames/stream unpaced", config.burst_frames)
        }
    );
    println!(
        "  pcm pool         : {PCM_POOL_FRAMES} sine frames ({:.2} s), cycled",
        PCM_POOL_FRAMES as f64 * FRAME_PERIOD_MICROS as f64 / 1_000_000.0
    );
    println!("  notes            : wake latency includes tokio timer granularity;");
    println!("                     missed = wake overshoot + encode time over budget");
}

fn print_level(report: &LevelReport, config: &Config) {
    let paced = &report.paced;
    let wall_s = report.paced_wall.as_secs_f64().max(1e-9);
    let fps = paced.frames as f64 / wall_s;
    let audio_s = paced.frames as f64 * FRAME_PERIOD_MICROS as f64 / 1_000_000.0;
    let realtime = audio_s / wall_s;
    let budget_ms = config.deadline_ms;
    let missed_pct = if paced.frames == 0 {
        0.0
    } else {
        paced.missed as f64 / paced.frames as f64 * 100.0
    };
    let load_pct = paced.enc_mean_ms / budget_ms * 100.0;
    let cores = paced.enc_mean_ms / 1000.0 * paced.frames as f64 / wall_s;
    let packet_bytes = if paced.frames == 0 {
        0.0
    } else {
        paced.bytes as f64 / paced.frames as f64
    };

    println!();
    println!(
        "--- {} concurrent stream{} ---",
        report.streams,
        if report.streams == 1 { "" } else { "s" }
    );
    println!(
        "  paced window     : {:.3} s, {} frames measured ({} latency samples, stride {})",
        wall_s,
        thousands(paced.frames),
        thousands(paced.samples as u64),
        report.stride
    );
    println!(
        "  throughput       : {:.1} frames/s   ({:.2}x realtime, {:.2} audio-s/s)",
        fps, realtime, realtime
    );
    println!(
        "  wake latency     : p50 {:.3} ms   p99 {:.3} ms   max {:.3} ms",
        paced.wake_p50_ms, paced.wake_p99_ms, paced.wake_max_ms
    );
    println!(
        "  missed deadlines : {} / {} ({:.3}%)   budget {:.2} ms",
        thousands(paced.missed),
        thousands(paced.frames),
        missed_pct,
        budget_ms
    );
    println!(
        "  encode time      : mean {:.3} ms   p99 {:.3} ms   max {:.3} ms",
        paced.enc_mean_ms, paced.enc_p99_ms, paced.enc_max_ms
    );
    println!(
        "  encode load      : {:.2}% of frame budget   ~{:.3} cores",
        load_pct, cores
    );
    println!("  packet size      : {packet_bytes:.0} bytes/frame (mean)");

    if let Some(burst) = &report.burst {
        let burst_wall = burst.wall.as_secs_f64().max(1e-9);
        let burst_fps = burst.frames as f64 / burst_wall;
        let burst_audio = burst.frames as f64 * FRAME_PERIOD_MICROS as f64 / 1_000_000.0;
        let per_stream = burst_fps / report.streams as f64;
        let burst_packet = if burst.frames == 0 {
            0.0
        } else {
            burst.bytes as f64 / burst.frames as f64
        };
        println!(
            "  burst throughput : {:.1} frames/s   ({:.1}x realtime, {} frames in {:.3} s)",
            burst_fps,
            burst_audio / burst_wall,
            thousands(burst.frames),
            burst_wall
        );
        println!(
            "                     {per_stream:.1} frames/s per stream, {burst_packet:.0} bytes/frame, unpaced"
        );
    }

    if paced.errors > 0 {
        println!(
            "  !! encode errors : {}{}",
            paced.errors,
            paced
                .first_error
                .as_deref()
                .map(|e| format!(" (first: {e})"))
                .unwrap_or_default()
        );
    }
    if let Some(burst) = &report.burst {
        if burst.errors > 0 {
            println!(
                "  !! burst errors  : {}{}",
                burst.errors,
                burst
                    .first_error
                    .as_deref()
                    .map(|e| format!(" (first: {e})"))
                    .unwrap_or_default()
            );
        }
    }
}

fn print_summary(reports: &[LevelReport], config: &Config) {
    println!();
    println!("summary");
    println!(
        "  {:>5}  {:>10}  {:>9}  {:>10}  {:>13}  {:>10}",
        "conc", "paced fps", "realtime", "wake p99", "missed", "burst fps"
    );

    for report in reports {
        let wall_s = report.paced_wall.as_secs_f64().max(1e-9);
        let fps = report.paced.frames as f64 / wall_s;
        let realtime = report.paced.frames as f64 * FRAME_PERIOD_MICROS as f64 / 1e6 / wall_s;
        let burst_fps = report.burst.as_ref().map_or(f64::NAN, |b| {
            b.frames as f64 / b.wall.as_secs_f64().max(1e-9)
        });
        println!(
            "  {:>5}  {:>10.1}  {:>8.2}x  {:>8.3}ms  {:>13}  {:>10}",
            report.streams,
            fps,
            realtime,
            report.paced.wake_p99_ms,
            format!(
                "{}/{}",
                thousands(report.paced.missed),
                thousands(report.paced.frames)
            ),
            if burst_fps.is_nan() {
                "n/a".to_string()
            } else {
                format!("{burst_fps:.0}")
            }
        );
    }

    let total_frames: u64 = reports.iter().map(|r| r.paced.frames).sum();
    let total_missed: u64 = reports.iter().map(|r| r.paced.missed).sum();
    let total_errors: u64 = reports
        .iter()
        .map(|r| r.paced.errors + r.burst.as_ref().map_or(0, |b| b.errors))
        .sum();
    let worst_wake_p99 = reports
        .iter()
        .map(|r| r.paced.wake_p99_ms)
        .fold(0.0_f64, f64::max);
    let worst_enc_p99 = reports
        .iter()
        .map(|r| r.paced.enc_p99_ms)
        .fold(0.0_f64, f64::max);
    let best_burst = reports
        .iter()
        .filter_map(|r| r.burst.as_ref())
        .map(|b| b.frames as f64 / b.wall.as_secs_f64().max(1e-9))
        .fold(0.0_f64, f64::max);

    println!();
    if total_missed == 0 && total_errors == 0 {
        println!(
            "verdict: PASS - 0 missed deadlines and 0 encode errors over {} paced frames",
            thousands(total_frames)
        );
        println!(
            "         worst wake p99 {:.3} ms ({:.1}% of the {:.2} ms frame), worst encode p99 {:.3} ms",
            worst_wake_p99,
            worst_wake_p99 / config.deadline_ms * 100.0,
            config.deadline_ms,
            worst_enc_p99
        );
        if best_burst > 0.0 {
            println!(
                "         best unpaced throughput {:.0} frames/s ({:.0}x realtime)",
                best_burst,
                best_burst / FRAMES_PER_SECOND as f64
            );
        }
    } else {
        println!(
            "verdict: FAIL - {} of {} paced frames missed the {:.2} ms deadline ({:.3}%), {} encode errors",
            thousands(total_missed),
            thousands(total_frames),
            config.deadline_ms,
            total_missed as f64 / total_frames.max(1) as f64 * 100.0,
            total_errors
        );
        println!(
            "         worst wake p99 {:.3} ms, worst encode p99 {:.3} ms",
            worst_wake_p99, worst_enc_p99
        );
    }
}

fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
