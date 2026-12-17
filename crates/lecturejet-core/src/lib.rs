//! Streaming silence analysis and immutable edits in audio-relative coordinates.
mod detector;
mod plan;
#[cfg(test)]
mod tests;
mod time;

pub use detector::{Analysis, AnalysisError, Detector, SilencePolicy};
pub use plan::{EditInterval, EditPlan, PlanError};
pub use time::{
    MAX_SOURCE_NANOS, MAX_SOURCE_SAMPLES, NANOS_PER_SECOND, SAMPLE_RATE, SampleIndex48k,
    SampleSpan, SourceTime, TimeBase,
};

pub const RATE: u32 = 48_000;
