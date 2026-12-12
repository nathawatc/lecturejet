#![doc = "The sole owner of GStreamer and native media integration."]

mod audio;
mod discovery;
mod domain;
mod render;
#[cfg(test)]
mod tests;

pub use audio::ScanReceipt;
pub use domain::{
    AudioChunk, AudioMode, Discovery, MediaError, PcmConsumer, PresentationOffset, ProgressSink,
    Runtime, StreamIdentity, StreamInfo, TimestampMapper, discover_vaapi_devices,
};
pub use lecturejet_core::CancelToken;
pub use render::{FinalizedMedia, RenderProfile, SoftwareOutput};
