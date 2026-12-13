#![doc = "Checked, dependency-free domain values and immutable edit plans."]

mod plan;
mod sync;
mod time;

pub use plan::{EditInterval, EditPlan, PlanError, SilencePolicy};
pub use sync::{CancelToken, CommitDecision, CommitGate};
pub use time::{
    MAX_SOURCE_NANOS, MAX_SOURCE_SAMPLES, NANOS_PER_SECOND, SAMPLE_RATE, SampleIndex48k,
    SampleSpan, SourceTime,
};
