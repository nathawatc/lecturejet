use std::path::Path;

use lecturejet_analysis::{AnalysisError, AnalysisResult, Detector, PcmSpan};
use lecturejet_core::{CancelToken, EditPlan, SampleIndex48k, SampleSpan, SilencePolicy};
use lecturejet_media::{AudioMode, MediaError, PcmConsumer, ProgressSink, Runtime};
use lecturejet_publication::{OpenedInput, PublicationError};

#[derive(Debug)]
pub struct AnalysisJob {
    detector: Detector,
}

#[derive(Debug)]
pub enum AnalyzeError {
    Publication(PublicationError),
    Media(MediaError),
    Analysis(AnalysisError),
    Plan(lecturejet_core::PlanError),
}

impl From<PublicationError> for AnalyzeError {
    fn from(value: PublicationError) -> Self {
        Self::Publication(value)
    }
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
    pub(crate) opened: OpenedInput,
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

    pub fn analyze(
        self,
        path: &Path,
        mode: AudioMode,
        cancel: &CancelToken,
    ) -> Result<AnalysisOutput, AnalyzeError> {
        self.analyze_with_progress(path, mode, cancel, None)
    }

    pub fn analyze_with_progress(
        mut self,
        path: &Path,
        mode: AudioMode,
        cancel: &CancelToken,
        mut progress: Option<&mut dyn ProgressSink>,
    ) -> Result<AnalysisOutput, AnalyzeError> {
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled.into());
        }
        let opened = OpenedInput::open(path)?;
        let runtime = Runtime::initialize()?;
        if cancel.is_cancelled() {
            return Err(MediaError::Cancelled.into());
        }
        #[cfg(unix)]
        let discovery = runtime.discover_file(opened.file())?;
        #[cfg(not(unix))]
        let discovery = runtime.discover(path)?;
        if let Some(sink) = progress.as_deref_mut() {
            let total_samples = discovery
                .duration()
                .and_then(SampleIndex48k::from_source_time_ceil)
                .map(SampleIndex48k::as_u64);
            sink.discovery_duration(total_samples);
        }
        let mut consumer = DetectorConsumer {
            detector: &mut self.detector,
        };
        runtime.scan_audio_with_progress(&discovery, mode, cancel, &mut consumer, progress)?;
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
                    SampleSpan::new(
                        span.start().max(observed.start()),
                        span.end().min(observed.end()),
                    )
                })
                .collect()
        };
        let plan = EditPlan::from_detected_cuts(observed.end(), &cuts)?;
        Ok(AnalysisOutput {
            opened,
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
    fn consume(&mut self, chunk: lecturejet_media::AudioChunk<'_>) -> Result<(), MediaError> {
        self.detector
            .consume(PcmSpan {
                start: chunk.start(),
                samples: chunk.samples(),
                discontinuous: chunk.is_discontinuous(),
            })
            .map_err(|error| match error {
                AnalysisError::NonFiniteSample => MediaError::NonFiniteSample,
                AnalysisError::DiscontinuousInput => MediaError::TimestampDiscontinuity,
                AnalysisError::ArithmeticOverflow => MediaError::ArithmeticOverflow,
                AnalysisError::NoSamples => MediaError::EndOfStream,
                AnalysisError::TooManyCuts => MediaError::TooManyCuts,
            })
    }
}
