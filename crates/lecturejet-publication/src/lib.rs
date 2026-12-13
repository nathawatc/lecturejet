#![doc = "Descriptor-backed input identity and typed atomic publication ownership."]

mod error;
mod input;
mod stage;
#[cfg(test)]
mod tests;

pub use error::PublicationError;
pub use input::{OpenedInput, same_file_identity};
pub use stage::{
    PreparedDestination, PublicationDisposition, PublicationOutcome, PublishMode, SealedOutput,
    StagedOutput, preflight_destination, probe_stage_dir,
};
