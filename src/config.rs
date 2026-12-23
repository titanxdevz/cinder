use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub lavalink: LavalinkConfig,
    #[serde(default)]
    pub sources: SourcesConfig,
    #[serde(default)]
    pub voice: VoiceConfig,
    #[serde(default)]
    pub tenants: Vec<TenantConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantConfig {
    pub name: String,
    pub password: String,
    #[serde(default = "default_max_players")]
    pub max_players: usize,
    #[serde(default)]
    pub allowed_sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_password")]
    pub password: String,
    #[serde(default = "default_true")]
    pub metrics_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LavalinkConfig {
    #[serde(default)]
    pub normalize_volume: bool,
    #[serde(default = "default_session_timeout")]
    pub session_timeout_secs: u64,
    #[serde(default = "default_stats_interval")]
    pub stats_interval_secs: u64,
    #[serde(default = "default_max_players")]
    pub max_players_per_session: usize,
    #[serde(default = "default_buffer_ms")]
    pub buffer_duration_ms: u64,
    #[serde(default = "default_frame_buffer_ms")]
    pub frame_buffer_duration_ms: u64,
    #[serde(default = "default_opus_quality")]
    pub opus_encoding_quality: u8,
    #[serde(default = "default_bitrate")]
    pub opus_bitrate: u32,
    #[serde(default = "default_resampling")]
    pub resampling_quality: String,
    #[serde(default = "default_stuck_ms")]
    pub track_stuck_threshold_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourcesConfig {
    #[serde(default = "default_true")]
    pub http: bool,
    #[serde(default = "default_true")]
    pub soundcloud: bool,
    #[serde(default = "default_true")]
    pub youtube: bool,
    #[serde(default = "default_true")]
    pub spotify: bool,
    #[serde(default = "default_yt_dlp")]
    pub yt_dlp_path: String,
    #[serde(default)]
    pub spotify_client_id: String,
    #[serde(default)]
    pub spotify_client_secret: String,
    #[serde(default)]
    pub allow_private_http: bool,
    #[serde(default = "default_true")]
    pub sponsorblock: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceConfig {
    #[serde(default = "default_true")]
    pub dave_enabled: bool,
    #[serde(default = "default_encryption")]
    pub encryption_mode: String,
}

fn default_host() -> String {
    "0.0.0.0".into()
}
fn default_port() -> u16 {
    2333
}
fn default_password() -> String {
    "youshallnotpass".into()
}
fn default_true() -> bool {
    true
}
fn default_session_timeout() -> u64 {
    60
}
fn default_stats_interval() -> u64 {
    60
}
fn default_max_players() -> usize {
    500
}
fn default_bitrate() -> u32 {
    96000
}
fn default_buffer_ms() -> u64 {
    140
}
fn default_frame_buffer_ms() -> u64 {
    800
}
fn default_opus_quality() -> u8 {
    10
}
fn default_resampling() -> String {
    "HIGH".into()
}
fn default_stuck_ms() -> u64 {
    10000
}
fn default_yt_dlp() -> String {
    "yt-dlp".into()
}
fn default_encryption() -> String {
    "aead_xchacha20_poly1305_rtpsize".into()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            lavalink: LavalinkConfig::default(),
            sources: SourcesConfig::default(),
            voice: VoiceConfig::default(),
            tenants: Vec::new(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            password: default_password(),
            metrics_enabled: true,
        }
    }
}

impl Default for LavalinkConfig {
    fn default() -> Self {
        Self {
            session_timeout_secs: default_session_timeout(),
            stats_interval_secs: default_stats_interval(),
            max_players_per_session: default_max_players(),
            normalize_volume: false,
            buffer_duration_ms: default_buffer_ms(),
            frame_buffer_duration_ms: default_frame_buffer_ms(),
            opus_encoding_quality: default_opus_quality(),
            opus_bitrate: default_bitrate(),
            resampling_quality: default_resampling(),
            track_stuck_threshold_ms: default_stuck_ms(),
        }
    }
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            http: true,
            soundcloud: true,
            youtube: true,
            spotify: true,
            yt_dlp_path: default_yt_dlp(),
            spotify_client_id: String::new(),
            spotify_client_secret: String::new(),
            allow_private_http: false,
            sponsorblock: true,
        }
    }
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            dave_enabled: true,
            encryption_mode: default_encryption(),
        }
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut cfg = if let Some(p) = path {
            if !p.exists() {
                anyhow::bail!("config file not found: {}", p.display());
            }
            let raw = std::fs::read_to_string(p)?;
            toml::from_str::<Config>(&raw)?
        } else if Path::new("cinder.toml").exists() {
            let raw = std::fs::read_to_string("cinder.toml")?;
            toml::from_str::<Config>(&raw)?
        } else {
            Config::default()
        };

        if let Ok(host) = std::env::var("CINDER_HOST") {
            cfg.server.host = host;
        }
        if let Ok(port) = std::env::var("CINDER_PORT")
            .and_then(|v| v.parse().map_err(|_| std::env::VarError::NotPresent))
        {
            cfg.server.port = port;
        }
        if let Ok(pw) = std::env::var("CINDER_PASSWORD") {
            cfg.server.password = pw;
        }
        if cfg.server.password.trim().is_empty() {
            anyhow::bail!("server.password must not be empty");
        }
        Ok(cfg)
    }
}
