use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};

/// Signal-only cancellation shared by a job's producers.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The one-use arbitration boundary immediately before publication.
#[derive(Debug)]
pub struct CommitGate(Arc<AtomicU8>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommitDecision {
    Commit,
    Cancelled,
    AlreadyConsumed,
}

impl CommitGate {
    pub fn new() -> Self {
        Self(Arc::new(AtomicU8::new(0)))
    }

    pub fn try_commit(&self, cancel: &CancelToken) -> CommitDecision {
        if cancel.is_cancelled() {
            return CommitDecision::Cancelled;
        }
        match self
            .0
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                if cancel.is_cancelled() {
                    CommitDecision::Cancelled
                } else {
                    CommitDecision::Commit
                }
            }
            Err(_) => CommitDecision::AlreadyConsumed,
        }
    }
}

impl Default for CommitGate {
    fn default() -> Self {
        Self::new()
    }
}
