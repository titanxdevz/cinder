use anyhow::{Context, Result};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sysinfo::{ProcessesToUpdate, System};
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;

const FRAME_PERIOD: Duration = Duration::from_millis(20);
const FRAME_PERIOD_US: u64 = 20_000;
const MAX_SAMPLES_PER_PLAYER: usize = 4_096;

/// Lightweight player-state representation used for memory and pacing benchmarks.
#[allow(dead_code)]
struct BenchPlayerState {
    guild_id: u64,
    track_encoded: Vec<u8>,
    position_ms: u64,
    volume: u16,
    paused: bool,
    eq_bands: [f32; 15],
    pcm_scratch: Vec<f32>,
}

impl BenchPlayerState {
    fn new(guild_id: u64) -> Self {
        Self {
            guild_id,
            track_encoded: Vec::with_capacity(128),
            position_ms: 0,
            volume: 100,
            paused: false,
            eq_bands: [0.0; 15],
            // 960 stereo samples (20 ms @ 48 kHz)
            pcm_scratch: Vec::with_capacity(960 * 2),
        }
    }
}

fn read_process_rss_bytes(sys: &mut System, pid: sysinfo::Pid) -> u64 {
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).map(|p| p.memory()).unwrap_or(0)
}

fn percentile_us(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn format_binary_size() -> String {
    match std::env::current_exe().and_then(std::fs::metadata) {
        Ok(meta) => {
            let bytes = meta.len();
            format!(
                "{:.2} MB ({} bytes)",
                bytes as f64 / (1024.0 * 1024.0),
                bytes
            )
        }
        Err(_) => "unavailable".to_string(),
    }
}

pub async fn run(players: usize, duration_ms: u64) -> Result<()> {
    let pid = sysinfo::get_current_pid()
        .map_err(|e| anyhow::anyhow!("failed to get current pid: {e}"))?;
    let mut sys = System::new();

    let ticks_per_player = ((duration_ms as f64) / (FRAME_PERIOD.as_millis() as f64))
        .ceil()
        .max(1.0) as usize;
    let ticks_per_player = ticks_per_player.min(MAX_SAMPLES_PER_PLAYER);

    let rss_before_bytes = read_process_rss_bytes(&mut sys, pid);

    let ready_count = Arc::new(AtomicUsize::new(0));
    let ready_notify = Arc::new(Notify::new());
    let start_notify = Arc::new(Notify::new());

    let spawn_start = Instant::now();
    let mut handles = Vec::with_capacity(players);

    for i in 0..players {
        let ready_count = Arc::clone(&ready_count);
        let ready_notify = Arc::clone(&ready_notify);
        let start_notify = Arc::clone(&start_notify);

        handles.push(tokio::spawn(async move {
            let mut state = BenchPlayerState::new(1_000_000_000_000 + i as u64);
            let mut samples = Vec::with_capacity(ticks_per_player);

            // Register waiter before signaling ready so notify_waiters() cannot be missed.
            let started = start_notify.notified();
            let done = ready_count.fetch_add(1, Ordering::AcqRel) + 1;
            if done == players {
                ready_notify.notify_one();
            }

            started.await;

            let mut interval = tokio::time::interval(FRAME_PERIOD);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);

            // First tick completes immediately; anchor timing from it.
            interval.tick().await;
            let mut prev = Instant::now();

            for _ in 0..ticks_per_player {
                interval.tick().await;
                let now = Instant::now();
                let elapsed_us = now.duration_since(prev).as_micros() as u64;
                prev = now;

                let jitter_us = elapsed_us.abs_diff(FRAME_PERIOD_US);
                samples.push(jitter_us);
                state.position_ms = state.position_ms.saturating_add(20);
            }

            // Keep state alive until the end of the pacing window.
            std::hint::black_box(&state);
            samples
        }));
    }

    if players > 0 {
        while ready_count.load(Ordering::Acquire) < players {
            ready_notify.notified().await;
        }
    }

    let spawn_elapsed = spawn_start.elapsed();
    let rss_after_bytes = read_process_rss_bytes(&mut sys, pid);

    let mut all_samples: Vec<u64> = if players == 0 {
        // Still sample the 20 ms pacer loop when running with 0 players.
        let mut samples = Vec::with_capacity(ticks_per_player);
        let mut interval = tokio::time::interval(FRAME_PERIOD);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        interval.tick().await;
        let mut prev = Instant::now();
        for _ in 0..ticks_per_player {
            interval.tick().await;
            let now = Instant::now();
            let elapsed_us = now.duration_since(prev).as_micros() as u64;
            prev = now;
            samples.push(elapsed_us.abs_diff(FRAME_PERIOD_US));
        }
        samples
    } else {
        start_notify.notify_waiters();
        let mut collected = Vec::with_capacity(players.saturating_mul(ticks_per_player));
        for handle in handles {
            let task_samples = handle.await.context("benchmark player task panicked")?;
            collected.extend(task_samples);
        }
        collected
    };

    all_samples.sort_unstable();

    let total_ticks = all_samples.len();
    let avg_us = if total_ticks > 0 {
        all_samples.iter().map(|&v| v as u128).sum::<u128>() as f64 / total_ticks as f64
    } else {
        0.0
    };
    let p50_us = percentile_us(&all_samples, 50.0);
    let p95_us = percentile_us(&all_samples, 95.0);
    let p99_us = percentile_us(&all_samples, 99.0);
    let max_us = all_samples.last().copied().unwrap_or(0);

    let rss_before_mb = rss_before_bytes as f64 / (1024.0 * 1024.0);
    let rss_after_mb = rss_after_bytes as f64 / (1024.0 * 1024.0);
    let rss_delta_bytes = rss_after_bytes.saturating_sub(rss_before_bytes);
    let rss_delta_mb = rss_delta_bytes as f64 / (1024.0 * 1024.0);
    let kb_per_player = if players > 0 {
        (rss_delta_bytes as f64 / 1024.0) / players as f64
    } else {
        0.0
    };
    let total_kb_per_player = if players > 0 {
        (rss_after_bytes as f64 / 1024.0) / players as f64
    } else {
        0.0
    };

    let binary_size = format_binary_size();
    let spawn_ms = spawn_elapsed.as_secs_f64() * 1000.0;

    println!("cinder bench results");
    println!("+-------------------------+--------------------------------+");
    println!("| {:<23} | {:>30} |", "Metric", "Value");
    println!("+-------------------------+--------------------------------+");
    println!("| {:<23} | {:>30} |", "Players", players);
    println!("| {:<23} | {:>27} ms |", "Duration (target)", duration_ms);
    println!("| {:<23} | {:>26} /pl |", "Ticks sampled", ticks_per_player);
    println!("| {:<23} | {:>30} |", "Total frame ticks", total_ticks);
    println!("| {:<23} | {:>27.2} ms |", "Spawn time", spawn_ms);
    println!(
        "| {:<23} | {:>27.2} MB |",
        "RSS before spawn", rss_before_mb
    );
    println!("| {:<23} | {:>27.2} MB |", "RSS after spawn", rss_after_mb);
    println!("| {:<23} | {:>27.2} MB |", "RSS delta", rss_delta_mb);
    println!(
        "| {:<23} | {:>27.2} KB |",
        "RSS delta / player", kb_per_player
    );
    println!(
        "| {:<23} | {:>27.2} KB |",
        "RSS total / player", total_kb_per_player
    );
    println!("| {:<23} | {:>27.1} us |", "Jitter avg (20 ms)", avg_us);
    println!("| {:<23} | {:>27} us |", "Jitter p50", p50_us);
    println!("| {:<23} | {:>27} us |", "Jitter p95", p95_us);
    println!("| {:<23} | {:>27} us |", "Jitter p99", p99_us);
    println!("| {:<23} | {:>27} us |", "Jitter max", max_us);
    println!("| {:<23} | {:>30} |", "Binary size", binary_size);
    println!("+-------------------------+--------------------------------+");

    Ok(())
}
