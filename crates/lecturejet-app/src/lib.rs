#![doc = "Workflow composition root for application operations."]
#![allow(unused_crate_dependencies)]

use std::any::TypeId;

use lecturejet_analysis::Detector;
use lecturejet_core::SilencePolicy;

pub fn owner_boundary_marker() -> usize {
    let _ = TypeId::of::<lecturejet_media::Discovery>();
    let _ = TypeId::of::<lecturejet_publication::InputIdentity>();
    0
}

#[derive(Debug)]
pub struct AnalysisJob {
    _detector: Detector,
}

impl AnalysisJob {
    pub fn new(policy: SilencePolicy) -> Self {
        Self {
            _detector: Detector::new(policy),
        }
    }
}
