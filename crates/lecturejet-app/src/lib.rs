#![doc = "Workflow composition root for application operations."]
#![allow(unused_crate_dependencies)]

use std::any::TypeId;
use std::path::Path;

use lecturejet_analysis::{AnalysisError, AnalysisResult, Detector, PcmSpan};
use lecturejet_core::{
    CancelToken, CommitGate, EditPlan, SampleIndex48k, SampleSpan, SilencePolicy,
};
pub use lecturejet_media::{
    AudioMode, RenderProfile, Runtime, SoftwareOutput, discover_vaapi_devices,
};
use lecturejet_media::{CancelToken as MediaCancelToken, MediaError, PcmConsumer};
use lecturejet_publication::{
    OpenedInput, PreparedDestination, PublicationError, PublicationOutcome,
};
pub use lecturejet_publication::{PublicationDisposition, PublishMode};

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

    /// Runs one selected audio pass and binds its immutable result to one plan.
    pub fn analyze(
        mut self,
        path: &Path,
        mode: AudioMode,
        cancel: &CancelToken,
    ) -> Result<AnalysisOutput, AnalyzeError> {
        let opened = OpenedInput::open(path)?;
        let runtime = Runtime::initialize()?;
        #[cfg(unix)]
        let discovery = runtime.discover_file(opened.file())?;
        #[cfg(not(unix))]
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
                AnalysisError::TooManyCuts => MediaError::TooManyCuts,
            })
    }
}

#[allow(dead_code)]
fn _sample_type_is_domain_only(_: SampleIndex48k) {}

#[cfg(test)]
mod render_tests {
    use super::*;
    use lecturejet_core::SampleIndex48k;
    use lecturejet_media::{AudioMode, SoftwareOutput};

    #[test]
    fn render_and_publish_consumes_stage_after_real_eos() {
        if std::env::var_os("LECTUREJET_RENDER").is_none() {
            eprintln!("skipping app render qualification; set LECTUREJET_RENDER=1");
            return;
        }
        let root =
            std::env::temp_dir().join(format!("lecturejet-app-render-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let input = root.join("input.webm");
        let output = root.join("output.webm");
        let status = std::process::Command::new("gst-launch-1.0")
            .args(["-q", "-e", "webmmux", "name=mux", "!", "filesink"])
            .arg(format!("location={}", input.display()))
            .args([
                "videotestsrc",
                "num-buffers=12",
                "!",
                "video/x-raw,framerate=24/1,width=160,height=120",
                "!",
                "videoconvert",
                "!",
                "vp8enc",
                "deadline=1",
                "!",
                "queue",
                "!",
                "mux.",
            ])
            .args([
                "audiotestsrc",
                "num-buffers=24",
                "!",
                "audioconvert",
                "!",
                "audioresample",
                "!",
                "audio/x-raw,rate=48000,channels=1",
                "!",
                "opusenc",
                "!",
                "queue",
                "!",
                "mux.",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let end = SampleIndex48k::new(48_000);
        let plan = EditPlan::from_detected_cuts(end, &[]).unwrap();
        let cancel = CancelToken::new();
        let result = render_and_publish(
            &input,
            &output,
            &plan,
            RenderProfile {
                output: SoftwareOutput::WebmVp8Opus,
                audio: AudioMode::Mono,
                vaapi_device: None,
            },
            &cancel,
            &CommitGate::new(),
        )
        .unwrap();
        assert_eq!(
            result.disposition,
            lecturejet_publication::PublicationDisposition::PublishedDurable
        );
        assert!(std::fs::metadata(&output).unwrap().len() > 0);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[derive(Debug)]
pub enum RenderError {
    Media(MediaError),
    Publication(PublicationError),
    InputChanged,
}

impl From<MediaError> for RenderError {
    fn from(value: MediaError) -> Self {
        Self::Media(value)
    }
}
impl From<PublicationError> for RenderError {
    fn from(value: PublicationError) -> Self {
        Self::Publication(value)
    }
}

/// An opaque, single-input render proof. The input identity, selected stream discovery,
/// immutable plan, and output profile cannot be substituted between preparation and execution.
#[derive(Debug)]
pub struct PreparedRender {
    opened: OpenedInput,
    discovery: lecturejet_media::Discovery,
    plan: EditPlan,
    profile: RenderProfile,
}

impl PreparedRender {
    pub fn from_analysis(
        output: AnalysisOutput,
        profile: RenderProfile,
    ) -> Result<Self, RenderError> {
        if !output.opened.unchanged()? {
            return Err(RenderError::InputChanged);
        }
        Ok(Self {
            opened: output.opened,
            discovery: output.discovery,
            plan: output.plan,
            profile,
        })
    }

    pub fn prepare(
        input: &Path,
        plan: &EditPlan,
        profile: RenderProfile,
    ) -> Result<Self, RenderError> {
        let opened = OpenedInput::open(input)?;
        let runtime = Runtime::initialize()?;
        #[cfg(unix)]
        let discovery = runtime.discover_file(opened.file())?;
        #[cfg(not(unix))]
        let discovery = runtime.discover(opened.path())?;
        if !opened.unchanged()? {
            return Err(RenderError::InputChanged);
        }
        Ok(Self {
            opened,
            discovery,
            plan: plan.clone(),
            profile,
        })
    }

    pub fn render_and_publish(
        self,
        destination: &Path,
        cancel: &MediaCancelToken,
        gate: &CommitGate,
    ) -> Result<PublicationOutcome, RenderError> {
        self.render_and_publish_with_mode(destination, PublishMode::NoReplace, cancel, gate)
    }

    pub fn render_and_publish_with_mode(
        self,
        destination: &Path,
        mode: PublishMode,
        cancel: &MediaCancelToken,
        gate: &CommitGate,
    ) -> Result<PublicationOutcome, RenderError> {
        let runtime = Runtime::initialize()?;
        let stage = PreparedDestination::prepare(destination, mode)?.stage();
        let sealed = stage?.write_and_seal(|file| {
            let finalized = runtime
                .render(&self.discovery, &self.plan, self.profile, file, cancel)
                .map_err(|error| PublicationError::Writer(error.to_string()))?;
            Ok(finalized.into_file())
        })?;
        if !self.opened.unchanged()? {
            sealed.discard();
            return Err(RenderError::InputChanged);
        }
        Ok(sealed.publish(gate, cancel)?)
    }
}

/// Prepares and executes a qualified software render into a private stage, publishing only after
/// EOS, output sync, and the final input identity check have succeeded.
pub fn render_and_publish(
    input: &Path,
    destination: &Path,
    plan: &EditPlan,
    profile: RenderProfile,
    cancel: &MediaCancelToken,
    gate: &CommitGate,
) -> Result<PublicationOutcome, RenderError> {
    PreparedRender::prepare(input, plan, profile)?.render_and_publish(destination, cancel, gate)
}
