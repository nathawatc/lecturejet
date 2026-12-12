#![doc = "The sole owner of GStreamer and native media integration."]
#![allow(unused_crate_dependencies)]

use std::any::TypeId;

use lecturejet_core::SourceTime;

pub fn binding_owner_marker() -> usize {
    let _ = TypeId::of::<gstreamer::Element>();
    let _ = TypeId::of::<gstreamer_app::AppSink>();
    let _ = TypeId::of::<gstreamer_audio::AudioInfo>();
    let _ = TypeId::of::<gstreamer_video::VideoInfo>();
    let _ = TypeId::of::<gstreamer_pbutils::Discoverer>();
    let _ = TypeId::of::<gstreamer_allocators::DmaBufAllocator>();
    0
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Discovery {
    pub duration: Option<SourceTime>,
}
