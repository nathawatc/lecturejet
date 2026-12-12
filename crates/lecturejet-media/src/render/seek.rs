use lecturejet_core::EditPlan;

/// Minimum removed interval for which a key-unit seek can repay its bounded
/// preroll cost. The planner is deliberately independent of GStreamer so the
/// linear route remains the correctness oracle.
const SEEK_MINIMUM_NANOS: u64 = 3_000_000_000;
const PREROLL_NANOS: u64 = 2_000_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SeekDecision {
    Linear,
    KeyUnit {
        start_nanos: u64,
        lookbehind_nanos: u64,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SeekPlanner {
    decision: SeekDecision,
}

impl SeekPlanner {
    pub(crate) fn new(plan: &EditPlan, seekable: bool) -> Self {
        if !seekable {
            return Self {
                decision: SeekDecision::Linear,
            };
        }
        let mut cursor = 0u64;
        let mut best = None;
        for interval in plan.intervals() {
            let start = interval.source().start().to_source_time();
            let end = interval.source().end().to_source_time();
            let (Some(start), Some(end)) = (start, end) else {
                continue;
            };
            if start.as_nanos() > cursor {
                let removed = start.as_nanos().saturating_sub(cursor);
                if removed >= SEEK_MINIMUM_NANOS {
                    best = Some(SeekDecision::KeyUnit {
                        start_nanos: start.as_nanos(),
                        lookbehind_nanos: PREROLL_NANOS.min(start.as_nanos()),
                    });
                    break;
                }
            }
            cursor = end.as_nanos();
        }
        Self {
            decision: best.unwrap_or(SeekDecision::Linear),
        }
    }

    pub(crate) const fn decision(self) -> SeekDecision {
        self.decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lecturejet_core::{SampleIndex48k, SampleSpan};

    #[test]
    fn short_removed_ranges_stay_linear() {
        let plan = EditPlan::from_detected_cuts(
            SampleIndex48k::new(480_000),
            &[SampleSpan::new(SampleIndex48k::new(1), SampleIndex48k::new(2)).unwrap()],
        )
        .unwrap();
        assert_eq!(
            SeekPlanner::new(&plan, true).decision(),
            SeekDecision::Linear
        );
    }

    #[test]
    fn long_removed_ranges_request_bounded_key_unit_seek() {
        let start = SampleIndex48k::new(48_000);
        let end = SampleIndex48k::new(48_000 * 5);
        let plan = EditPlan::from_detected_cuts(
            SampleIndex48k::new(48_000 * 8),
            &[SampleSpan::new(start, end).unwrap()],
        )
        .unwrap();
        assert_eq!(
            SeekPlanner::new(&plan, true).decision(),
            SeekDecision::KeyUnit {
                start_nanos: 5_000_000_000,
                lookbehind_nanos: 2_000_000_000,
            }
        );
    }
}
