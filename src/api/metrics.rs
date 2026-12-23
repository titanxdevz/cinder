use std::fmt::Write;
use std::sync::Mutex;
use std::time::Instant;

use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

use crate::protocol::{CpuStats, MemoryStats, StatsResponse};

/// Tracks host CPU/memory telemetry via a persistent `sysinfo::System` instance.
pub struct SystemMonitor {
    sys: Mutex<System>,
    started_at: Instant,
}

impl SystemMonitor {
    pub fn new(started_at: Instant) -> Self {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::everything())
                .with_memory(MemoryRefreshKind::everything()),
        );
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        Self {
            sys: Mutex::new(sys),
            started_at,
        }
    }

    pub fn collect_stats(&self, players: usize, playing_players: usize) -> StatsResponse {
        let (free_mem, used_mem, total_mem, cores, system_load) = {
            let mut sys = self.sys.lock().unwrap_or_else(|e| e.into_inner());
            sys.refresh_cpu_usage();
            sys.refresh_memory();

            let total = sys.total_memory();
            let used = sys.used_memory();
            let free = sys.available_memory();
            let cores = sys.cpus().len().max(1);
            let load = (sys.global_cpu_usage() as f64 / 100.0).clamp(0.0, 1.0);
            (free, used, total, cores, load)
        };

        let uptime_ms = self.started_at.elapsed().as_millis() as u64;

        StatsResponse {
            players: players as u64,
            playing_players: playing_players as u64,
            uptime: uptime_ms,
            memory: MemoryStats {
                free: free_mem,
                used: used_mem,
                allocated: total_mem,
                reservable: total_mem,
            },
            cpu: CpuStats {
                cores,
                system_load,
                lavalink_load: system_load,
            },
            frame_stats: None,
        }
    }

    pub fn render_prometheus(
        &self,
        sessions: usize,
        players: usize,
        playing_players: usize,
    ) -> String {
        let (used_mem, total_mem, cpu_pct) = {
            let mut sys = self.sys.lock().unwrap_or_else(|e| e.into_inner());
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            (
                sys.used_memory(),
                sys.total_memory(),
                sys.global_cpu_usage() as f64,
            )
        };

        let uptime_secs = self.started_at.elapsed().as_secs_f64();

        let mut out = String::with_capacity(768);
        let _ = writeln!(
            out,
            "# HELP cinder_players_total Total number of active player actors."
        );
        let _ = writeln!(out, "# TYPE cinder_players_total gauge");
        let _ = writeln!(out, "cinder_players_total {}", players);

        let _ = writeln!(
            out,
            "# HELP cinder_playing_players_total Total number of currently playing players."
        );
        let _ = writeln!(out, "# TYPE cinder_playing_players_total gauge");
        let _ = writeln!(out, "cinder_playing_players_total {}", playing_players);

        let _ = writeln!(
            out,
            "# HELP cinder_sessions_total Total number of active sessions."
        );
        let _ = writeln!(out, "# TYPE cinder_sessions_total gauge");
        let _ = writeln!(out, "cinder_sessions_total {}", sessions);

        let _ = writeln!(
            out,
            "# HELP cinder_uptime_seconds Server uptime in seconds."
        );
        let _ = writeln!(out, "# TYPE cinder_uptime_seconds gauge");
        let _ = writeln!(out, "cinder_uptime_seconds {:.3}", uptime_secs);

        let _ = writeln!(
            out,
            "# HELP cinder_memory_used_bytes Host memory used in bytes."
        );
        let _ = writeln!(out, "# TYPE cinder_memory_used_bytes gauge");
        let _ = writeln!(out, "cinder_memory_used_bytes {}", used_mem);

        let _ = writeln!(
            out,
            "# HELP cinder_memory_total_bytes Host total memory in bytes."
        );
        let _ = writeln!(out, "# TYPE cinder_memory_total_bytes gauge");
        let _ = writeln!(out, "cinder_memory_total_bytes {}", total_mem);

        let _ = writeln!(
            out,
            "# HELP cinder_cpu_usage_percent Global CPU usage percentage."
        );
        let _ = writeln!(out, "# TYPE cinder_cpu_usage_percent gauge");
        let _ = writeln!(out, "cinder_cpu_usage_percent {:.2}", cpu_pct);

        for (metric, count) in ["opens", "profile_failures", "url_refreshes"]
            .into_iter()
            .zip(crate::sources::youtube::counters())
        {
            let _=writeln!(out,"# TYPE cinder_youtube_{metric}_total counter\ncinder_youtube_{metric}_total {count}");
        }
        out
    }
}
