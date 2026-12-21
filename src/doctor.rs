//! Runtime diagnostics for cinder doctor.
use crate::config::Config;
use std::{fmt, time::Duration};
use tokio::{net::lookup_host, process::Command, time::timeout};

const LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Pass,
    Warn,
    Fail,
}
use Status::*;

struct Check {
    name: &'static str,
    status: Status,
    detail: String,
}

impl Check {
    fn new(name: &'static str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name,
            status,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self.status {
            Pass => "PASS",
            Warn => "WARN",
            Fail => "FAIL",
        };
        write!(f, "{label:4}  {:16}  {}", self.name, self.detail)
    }
}

#[derive(Default)]
struct Summary {
    passed: usize,
    warnings: usize,
    failed: usize,
}

impl Summary {
    fn from_checks(checks: &[Check]) -> Self {
        let mut counts = Self::default();
        for check in checks {
            match check.status {
                Pass => counts.passed += 1,
                Warn => counts.warnings += 1,
                Fail => counts.failed += 1,
            }
        }
        counts
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} passed, {} warning{}, {} failed",
            self.passed,
            self.warnings,
            if self.warnings == 1 { "" } else { "s" },
            self.failed
        )
    }
}

fn config_checks(cfg: &Config) -> [Check; 4] {
    [
        if cfg.server.password.trim().is_empty() {
            Check::new("Password", Fail, "Set a non-empty server.password")
        } else {
            Check::new("Password", Pass, "Configured")
        },
        if cfg.server.port == 0 {
            Check::new("Port", Fail, "Set server.port to 1–65535")
        } else {
            Check::new("Port", Pass, cfg.server.port.to_string())
        },
        if cfg.voice.dave_enabled {
            Check::new("DAVE", Pass, "Enabled in config")
        } else {
            Check::new("DAVE", Warn, "Disabled — set voice.dave_enabled = true")
        },
        if cfg.sources.allow_private_http {
            Check::new(
                "SSRF guard",
                Warn,
                "Private HTTP allowed — set sources.allow_private_http = false",
            )
        } else {
            Check::new("SSRF guard", Pass, "Private HTTP blocked by config")
        },
    ]
}

async fn version(
    name: &'static str,
    binary: &str,
    args: &[&str],
    severity: Status,
    hint: &str,
) -> Check {
    let mut command = Command::new(binary);
    command.args(args).kill_on_drop(true);
    let reason = match timeout(LIMIT, command.output()).await {
        Err(_) => "timed out".to_owned(),
        Ok(Err(e)) => format!("cannot run {binary} ({e})"),
        Ok(Ok(out)) if !out.status.success() => format!("{binary} returned {}", out.status),
        Ok(Ok(out)) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(line) = stdout.lines().map(str::trim).find(|s| !s.is_empty()) {
                return Check::new(name, Pass, line);
            }
            "no version reported".to_owned()
        }
    };
    Check::new(name, severity, format!("{reason} — {hint}"))
}

async fn dns() -> Check {
    const HOST: &str = "discord.com:443";
    let reason = match timeout(LIMIT, lookup_host(HOST)).await {
        Ok(Ok(mut addresses)) => match addresses.next() {
            Some(addr) => return Check::new("Discord DNS", Pass, format!("{HOST} → {addr}")),
            None => "no addresses".to_owned(),
        },
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    Check::new(
        "Discord DNS",
        Fail,
        format!("{HOST} ({reason}) — check network and DNS settings"),
    )
}

/// Run every check before returning an error for any required dependency.
pub async fn run(cfg: &Config) -> anyhow::Result<()> {
    let (ffmpeg, yt_dlp, opus, discord) = tokio::join!(
        version(
            "ffmpeg",
            "ffmpeg",
            &["-version"],
            Fail,
            "Install ffmpeg on PATH"
        ),
        version(
            "yt-dlp",
            &cfg.sources.yt_dlp_path,
            &["--version"],
            Warn,
            "Install yt-dlp or set sources.yt_dlp_path"
        ),
        version(
            "libopus",
            "pkg-config",
            &["--modversion", "opus"],
            Fail,
            "Install pkg-config and libopus development files"
        ),
        dns(),
    );
    let [password, port, dave, guard] = config_checks(cfg);
    let checks = [password, port, ffmpeg, yt_dlp, opus, discord, dave, guard];
    for check in &checks {
        println!("{check}");
    }
    let summary = Summary::from_checks(&checks);
    println!("\n{summary}");
    anyhow::ensure!(summary.failed == 0, "Required diagnostics failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_align_and_include_fix() {
        assert_eq!(
            Check::new("Port", Fail, "Set port").to_string(),
            "FAIL  Port              Set port"
        );
        for status in [Pass, Warn, Fail] {
            assert_eq!(
                Check::new("Discord DNS", status, "detail")
                    .to_string()
                    .find("detail"),
                Some(24)
            );
        }
    }

    #[test]
    fn warnings_are_separate_from_failures() {
        let mut cfg = Config::default();
        cfg.voice.dave_enabled = false;
        cfg.sources.allow_private_http = true;
        assert_eq!(
            Summary::from_checks(&config_checks(&cfg)).to_string(),
            "2 passed, 2 warnings, 0 failed"
        );
        cfg.server.password = "  ".into();
        cfg.server.port = 0;
        assert_eq!(
            Summary::from_checks(&config_checks(&cfg)).to_string(),
            "0 passed, 2 warnings, 2 failed"
        );
    }

    #[tokio::test]
    async fn missing_optional_tool_gives_fix() {
        let check = version("yt-dlp", "", &[], Warn, "Install yt-dlp").await;
        assert_eq!(check.status, Warn);
        assert!(check.detail.contains("Install yt-dlp"));
    }
}
