#![doc = "Workflow composition root for application operations."]
#![allow(unused_crate_dependencies)]

use std::any::TypeId;
use std::path::Path;

use lecturejet_analysis::{AnalysisError, AnalysisResult, Detector, PcmSpan};
use lecturejet_core::{EditPlan, SampleIndex48k, SampleSpan, SilencePolicy};
use lecturejet_media::{AudioMode, CancelToken, MediaError, PcmConsumer, Runtime};

pub fn owner_boundary_marker() -> usize {
    let _ = TypeId::of::<lecturejet_media::Discovery>();
    let _ = TypeId::of::<lecturejet_publication::InputIdentity>();
    0
}

#[derive(Debug)]
pub struct AnalysisJob {
    detector: Detector,
}

#[derive(Debug)]
pub enum AnalyzeError {
    Media(MediaError),
    Analysis(AnalysisError),
    Plan(lecturejet_core::PlanError),
}

impl From<MediaError> for AnalyzeError {
    fn from(value: MediaError) -> Self {
        Self::Media(value)
    }
}
impl From<AnalysisError> for AnalyzeError {
    fn from(value: AnalysisError) -> Self {
        Self::Analysis(value)
    }
}
impl From<lecturejet_core::PlanError> for AnalyzeError {
    fn from(value: lecturejet_core::PlanError) -> Self {
        Self::Plan(value)
    }
}

#[derive(Debug)]
pub struct AnalysisOutput {
    pub discovery: lecturejet_media::Discovery,
    pub result: AnalysisResult,
    pub plan: EditPlan,
}

impl AnalysisJob {
    pub fn new(policy: SilencePolicy) -> Self {
        Self {
            detector: Detector::new(policy),
        }
    }

    /// Runs one selected audio pass and binds its immutable result to one plan.
    pub fn analyze(
        mut self,
        path: &Path,
        mode: AudioMode,
        cancel: &CancelToken,
    ) -> Result<AnalysisOutput, AnalyzeError> {
        let runtime = Runtime::initialize()?;
        let discovery = runtime.discover(path)?;
        let mut consumer = DetectorConsumer {
            detector: &mut self.detector,
        };
        runtime.scan_audio(&discovery, mode, cancel, &mut consumer)?;
        let result = self.detector.finish()?;
        let observed = result.observed().ok_or(AnalysisError::NoSamples)?;
        let cuts = if result.all_silent() {
            Vec::new()
        } else {
            result
                .silences()
                .iter()
                .filter_map(|silence| {
                    let span = silence.span();
                    let start = span.start().max(observed.start());
                    let end = span.end().min(observed.end());
                    SampleSpan::new(start, end)
                })
                .collect()
        };
        let plan = EditPlan::from_detected_cuts(observed.end(), &cuts)?;
        Ok(AnalysisOutput {
            discovery,
            result,
            plan,
        })
    }
}

struct DetectorConsumer<'a> {
    detector: &'a mut Detector,
}
impl PcmConsumer for DetectorConsumer<'_> {
    fn consume(&mut self, chunk: lecturejet_media::AudioChunk) -> Result<(), MediaError> {
        self.detector
            .consume(PcmSpan {
                start: chunk.start(),
                samples: chunk.samples(),
            })
            .map_err(|error| match error {
                AnalysisError::NonFiniteSample => MediaError::NonFiniteSample,
                AnalysisError::DiscontinuousInput => MediaError::TimestampDiscontinuity,
                AnalysisError::ArithmeticOverflow => MediaError::ArithmeticOverflow,
                AnalysisError::NoSamples => MediaError::EndOfStream,
            })
    }
}

#[allow(dead_code)]
fn _sample_type_is_domain_only(_: SampleIndex48k) {}
