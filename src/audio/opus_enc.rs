use thiserror::Error;
pub const OPUS_SAMPLE_RATE: i32 = 48000;
pub const OPUS_CHANNELS: i32 = 2;
pub const OPUS_FRAME_SAMPLES: usize = 960;
#[derive(Debug, Error)]
pub enum OpusError {
    #[error(transparent)]
    Codec(#[from] opus::Error),
    #[error("invalid stereo frame length {0}")]
    InvalidFrameLength(usize),
}

pub struct OpusEncoder {
    encoder: opus::Encoder,
}
impl OpusEncoder {
    pub fn new() -> Result<Self, OpusError> {
        Self::configured(10, 96000)
    }
    pub fn configured(complexity: u8, bitrate: u32) -> Result<Self, OpusError> {
        let mut encoder =
            opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::Audio)?;
        encoder.set_complexity(complexity.min(10) as i32)?;
        encoder.set_vbr(true)?;
        encoder.set_bitrate(opus::Bitrate::Bits(bitrate.clamp(32000, 256000) as i32))?;
        Ok(Self { encoder })
    }
    pub fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, OpusError> {
        if pcm.len() != 1920 {
            return Err(OpusError::InvalidFrameLength(pcm.len()));
        }
        let mut out = vec![0u8; 1200];
        let len = self.encoder.encode(pcm, &mut out)?;
        out.truncate(len);
        Ok(out)
    }
    pub fn encode_float(&mut self, pcm: &[f32]) -> Result<Vec<u8>, OpusError> {
        if pcm.len() != 1920 {
            return Err(OpusError::InvalidFrameLength(pcm.len()));
        }
        let mut out = vec![0u8; 1200];
        let len = self.encoder.encode_float(pcm, &mut out)?;
        out.truncate(len);
        Ok(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_silence_and_sine_frame() {
        let mut enc = OpusEncoder::new().expect("libopus encoder should init");
        let silence = vec![0i16; OPUS_FRAME_SAMPLES * OPUS_CHANNELS as usize];
        let pkt = enc.encode(&silence).expect("silence should encode");
        assert!(!pkt.is_empty());

        let mut sine = Vec::with_capacity(OPUS_FRAME_SAMPLES * 2);
        for i in 0..OPUS_FRAME_SAMPLES {
            let s = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / 48_000.0).sin() * 12_000.0)
                as i16;
            sine.push(s);
            sine.push(s);
        }
        let pkt2 = enc.encode(&sine).expect("sine should encode");
        assert!(pkt2.len() > 10);
    }

    #[test]
    fn rejects_wrong_frame_length() {
        let mut enc = OpusEncoder::new().expect("libopus encoder should init");
        let err = enc.encode(&[0i16; 10]).unwrap_err();
        assert!(matches!(err, OpusError::InvalidFrameLength(10)));
    }
}
