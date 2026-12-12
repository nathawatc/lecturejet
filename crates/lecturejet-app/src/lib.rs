#![doc = "Workflow composition root for application operations."]

mod analysis;
mod render;

pub use analysis::{AnalysisJob, AnalysisOutput, AnalyzeError};
pub(crate) use lecturejet_media::CancelToken as MediaCancelToken;
pub use lecturejet_media::{
    AudioMode, MediaError, ProgressSink, RenderProfile, Runtime, SoftwareOutput,
    discover_vaapi_devices,
};
pub use lecturejet_publication::{
    PublicationDisposition, PublicationError, PublishMode, preflight_destination, probe_stage_dir,
    same_file_identity,
};
pub use render::{PreparedRender, RenderError, render_and_publish};
