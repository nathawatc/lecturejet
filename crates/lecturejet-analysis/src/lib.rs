#![doc = "Bounded, partition-independent streaming PCM analysis."]

mod detector;
#[cfg(test)]
mod tests;

pub use detector::{
    AnalysisError, AnalysisResult, DetectedSilence, Detector, PcmSpan, WINDOW_SAMPLES,
};
