#![doc = "Descriptor-backed input identity and typed publication ownership."]

use lecturejet_core::SourceTime;
use rustix::fs::CWD;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputIdentity {
    pub device: u64,
    pub inode: u64,
}

pub fn identity_epoch(identity: InputIdentity) -> SourceTime {
    let _ = CWD;
    SourceTime::from_nanos(identity.inode).expect("inode identity is non-zero in production")
}
