use crate::analysis::AnalysisOutput;
use crate::{MediaCancelToken, PublishMode};
use lecturejet_core::{CommitGate, EditPlan};
use lecturejet_media::{MediaError, ProgressSink, RenderProfile, Runtime};
use lecturejet_publication::{PreparedDestination, PublicationError, PublicationOutcome};
use std::path::Path;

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

#[derive(Debug)]
pub struct PreparedRender {
    opened: lecturejet_publication::OpenedInput,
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
        let opened = lecturejet_publication::OpenedInput::open(input)?;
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
        self.render_and_publish_with_progress(destination, mode, cancel, gate, None)
    }
    pub fn render_and_publish_with_progress(
        self,
        destination: &Path,
        mode: PublishMode,
        cancel: &MediaCancelToken,
        gate: &CommitGate,
        progress: Option<&mut dyn ProgressSink>,
    ) -> Result<PublicationOutcome, RenderError> {
        let runtime = Runtime::initialize()?;
        let stage = PreparedDestination::prepare(destination, mode)?.stage();
        let sealed = stage?.write_and_seal(|file| {
            let finalized = runtime
                .render_with_progress(
                    &self.discovery,
                    &self.plan,
                    self.profile,
                    file,
                    cancel,
                    progress,
                )
                .map_err(|error| match error {
                    MediaError::Cancelled => PublicationError::Cancelled,
                    other => PublicationError::Writer(other.to_string()),
                })?;
            Ok(finalized.into_file())
        })?;
        if !self.opened.unchanged()? {
            sealed.discard();
            return Err(RenderError::InputChanged);
        }
        Ok(sealed.publish(gate, cancel)?)
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use lecturejet_core::{CancelToken, SampleIndex48k};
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
        let plan = EditPlan::from_detected_cuts(SampleIndex48k::new(48_000), &[]).unwrap();
        let result = render_and_publish(
            &input,
            &output,
            &plan,
            RenderProfile {
                output: SoftwareOutput::WebmVp8Opus,
                audio: AudioMode::Mono,
                vaapi_device: None,
            },
            &CancelToken::new(),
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
