pub mod dsp;
pub mod pacer;
pub mod pipeline;

pub use dsp::{
    f32_to_i16, i16_to_f32, DspConfig, DspProcessor, TimescaleParams, CHANNELS, EQ_BANDS,
    EQ_FREQUENCIES, FRAME_BYTES, FRAME_SAMPLES, FRAME_SAMPLES_PER_CHANNEL, SAMPLE_RATE,
};
pub use pacer::{FrameJitterStats, FramePacer, JitterTracker, FRAME_DURATION};
pub use pipeline::{AudioPipeline, PipelineConfig, PipelineError};
