//! Clean `ffmpeg`-backed decoder pipeline returning 20 ms 48 kHz stereo frames.

use crate::audio::dsp::{i16_to_f32, FRAME_BYTES, FRAME_SAMPLES};
use byteorder::{ByteOrder, LittleEndian};
use std::process::Stdio;
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};
use tracing::debug;

#[derive(Debug, Error)]
pub enum PipelineError {
    #[error("input URL or path must not be empty")]
    InvalidInput,
    #[error("failed to spawn ffmpeg ({path}): {source}")]
    Spawn {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("ffmpeg stdout pipe unavailable")]
    MissingStdout,
    #[error("I/O error reading decoded PCM stream: {0}")]
    Io(#[from] std::io::Error),
}

/// Configuration for [`AudioPipeline`].
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub ffmpeg_path: String,
    pub input: String,
    /// Optional start offset in milliseconds (`-ss`).
    pub start_position_ms: Option<u64>,
    /// Enable reconnect flags for HTTP(S) inputs.
    pub reconnect_http: bool,
}

impl PipelineConfig {
    pub fn new(input: impl Into<String>) -> Self {
        Self {
            ffmpeg_path: "ffmpeg".to_string(),
            input: input.into(),
            start_position_ms: None,
            reconnect_http: true,
        }
    }

    pub fn with_ffmpeg_path(mut self, path: impl Into<String>) -> Self {
        self.ffmpeg_path = path.into();
        self
    }

    pub fn with_start_position_ms(mut self, pos_ms: u64) -> Self {
        self.start_position_ms = Some(pos_ms);
        self
    }

    /// Builds the exact `ffmpeg` CLI argument vector.
    pub fn build_args(&self) -> Vec<String> {
        let mut args = vec![
            "-hide_banner".to_string(),
            "-loglevel".to_string(),
            "error".to_string(),
        ];

        let is_http = self.input.starts_with("http://") || self.input.starts_with("https://");
        if is_http && self.reconnect_http {
            args.extend([
                "-reconnect".to_string(),
                "1".to_string(),
                "-reconnect_streamed".to_string(),
                "1".to_string(),
                "-reconnect_delay_max".to_string(),
                "5".to_string(),
            ]);
        }

        if let Some(pos_ms) = self.start_position_ms {
            if pos_ms > 0 {
                args.push("-ss".to_string());
                args.push(format!("{:.3}", pos_ms as f64 / 1000.0));
            }
        }

        args.extend([
            "-i".to_string(),
            self.input.clone(),
            "-f".to_string(),
            "s16le".to_string(),
            "-ar".to_string(),
            "48000".to_string(),
            "-ac".to_string(),
            "2".to_string(),
            "pipe:1".to_string(),
        ]);

        args
    }
}

/// Async PCM frame decoder backed by an `ffmpeg` subprocess.
///
/// The child process is cleanly terminated when [`AudioPipeline`] is dropped.
pub struct AudioPipeline {
    child: Child,
    stdout: ChildStdout,
    eof: bool,
    scratch: Vec<u8>,
}

impl AudioPipeline {
    /// Spawns `ffmpeg` with default settings for the given URL or file path.
    pub fn spawn(url: impl Into<String>) -> Result<Self, PipelineError> {
        Self::spawn_with_config(PipelineConfig::new(url))
    }

    /// Spawns `ffmpeg` using an explicit [`PipelineConfig`].
    pub fn spawn_with_config(config: PipelineConfig) -> Result<Self, PipelineError> {
        if config.input.trim().is_empty() {
            return Err(PipelineError::InvalidInput);
        }

        let args = config.build_args();
        debug!(ffmpeg = %config.ffmpeg_path, input = %config.input, "spawning ffmpeg decoder");

        let mut child = Command::new(&config.ffmpeg_path)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| PipelineError::Spawn {
                path: config.ffmpeg_path,
                source,
            })?;

        let stdout = child.stdout.take().ok_or(PipelineError::MissingStdout)?;

        Ok(Self {
            child,
            stdout,
            eof: false,
            scratch: vec![0u8; FRAME_BYTES],
        })
    }

    /// Reads the next 20 ms stereo frame as raw `s16le` bytes (3,840 bytes).
    ///
    /// Trailing partial frames at EOF are zero-padded to a full frame.
    /// Returns `Ok(None)` once the stream has reached EOF.
    pub async fn next_frame_bytes(&mut self) -> Result<Option<[u8; FRAME_BYTES]>, PipelineError> {
        if self.eof {
            return Ok(None);
        }

        let mut filled = 0;
        while filled < FRAME_BYTES {
            let n = self.stdout.read(&mut self.scratch[filled..]).await?;
            if n == 0 {
                self.eof = true;
                if filled == 0 {
                    return Ok(None);
                }
                self.scratch[filled..].fill(0);
                break;
            }
            filled += n;
        }

        let mut out = [0u8; FRAME_BYTES];
        out.copy_from_slice(&self.scratch);
        Ok(Some(out))
    }

    /// Reads the next 20 ms stereo frame as 1,920 interleaved `i16` samples (960 per channel).
    pub async fn next_frame_i16(&mut self) -> Result<Option<Vec<i16>>, PipelineError> {
        let Some(bytes) = self.next_frame_bytes().await? else {
            return Ok(None);
        };
        Ok(Some(decode_s16le_frame(&bytes)))
    }

    /// Reads the next 20 ms stereo frame as 1,920 interleaved `f32` samples in `[-1.0, 1.0]`.
    pub async fn next_frame_f32(&mut self) -> Result<Option<Vec<f32>>, PipelineError> {
        let Some(samples) = self.next_frame_i16().await? else {
            return Ok(None);
        };
        Ok(Some(i16_to_f32(&samples)))
    }

    /// Cleanly kills and reaps the `ffmpeg` child process.
    pub async fn shutdown(mut self) -> Result<(), PipelineError> {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await?;
        Ok(())
    }
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Decodes a `FRAME_BYTES`-length `s16le` byte slice into `FRAME_SAMPLES` `i16` samples.
pub fn decode_s16le_frame(bytes: &[u8; FRAME_BYTES]) -> Vec<i16> {
    let mut out = vec![0i16; FRAME_SAMPLES];
    LittleEndian::read_i16_into(bytes, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args_for_http_with_seek() {
        let cfg = PipelineConfig::new("https://example.com/track.mp3")
            .with_start_position_ms(12_500);
        let args = cfg.build_args();
        assert!(args.contains(&"-reconnect".to_string()));
        assert!(args.contains(&"-ss".to_string()));
        assert!(args.contains(&"12.500".to_string()));
        assert!(args.ends_with(&[
            "-f".to_string(),
            "s16le".to_string(),
            "-ar".to_string(),
            "48000".to_string(),
            "-ac".to_string(),
            "2".to_string(),
            "pipe:1".to_string(),
        ]));
    }

    #[test]
    fn build_args_for_local_file_skips_reconnect() {
        let cfg = PipelineConfig::new("/tmp/audio.wav");
        let args = cfg.build_args();
        assert!(!args.contains(&"-reconnect".to_string()));
        assert!(!args.contains(&"-ss".to_string()));
    }

    #[test]
    fn decode_s16le_frame_preserves_samples() {
        let mut bytes = [0u8; FRAME_BYTES];
        LittleEndian::write_i16(&mut bytes[0..2], 12345);
        LittleEndian::write_i16(&mut bytes[2..4], -23456);
        let samples = decode_s16le_frame(&bytes);
        assert_eq!(samples.len(), FRAME_SAMPLES);
        assert_eq!(samples[0], 12345);
        assert_eq!(samples[1], -23456);
        assert_eq!(samples[2], 0);
    }

    #[tokio::test]
    async fn empty_input_returns_error() {
        let res = AudioPipeline::spawn("   ");
        assert!(matches!(res, Err(PipelineError::InvalidInput)));
    }
}
