use super::{CLOCK, adapter};
use crate::ff::format::context::Input;
use lecturejet_core::{EditPlan, TimeBase};

// Experimental cost gate, not a measured crossover. Require at least three
// seconds of indexed progress and aim a full second before retained video.
const MIN_SKIP: i64 = 3 * CLOCK as i64;
const PREROLL: i64 = CLOCK as i64;

#[derive(Default)]
pub(super) struct Gaps {
    next: usize,
}

impl Gaps {
    pub fn target(
        &mut self,
        plan: &EditPlan,
        origin: i64,
        source: TimeBase,
        pts: i64,
        input: &mut Input,
        index: usize,
    ) -> Option<i64> {
        let clock = TimeBase::new(1, CLOCK)?;
        let now = source.rescale_floor(pts, clock)?;
        let boundary =
            |sample: u64| origin.checked_add(i64::try_from(sample).ok()?.checked_mul(15)?);
        // Only discard a pending image once its start is inside a cut. Its
        // predecessor has already been selected using this exact lookahead.
        while let Some(cut) = plan.cuts().get(self.next) {
            if now < boundary(cut.start)? {
                return None;
            }
            self.next += 1; // at most one attempt, including declined seeks
            let end = boundary(cut.end)?;
            if now >= end {
                continue;
            }
            let earliest = now.checked_add(MIN_SKIP)?;
            let target = end.checked_sub(PREROLL)?;
            if target < earliest {
                return None;
            }
            let target = clock.rescale_floor(target, source)?;
            let key = adapter::backward_key(input, index, target)?;
            // Index time can be DTS, not the landing image's PTS. Use it
            // only for the cost gate; independently verify decoded preroll.
            return (key <= target && source.rescale_floor(key, clock)? >= earliest)
                .then_some(target);
        }
        None
    }
}

// A container sync flag alone can also describe an open-GOP recovery point.
// Require an actual IDR as the first coded picture of the AVC sample.
pub(super) fn idr(mut data: &[u8]) -> bool {
    while let Some((size, rest)) = data.split_first_chunk::<4>() {
        let Some((nal, tail)) = rest.split_at_checked(u32::from_be_bytes(*size) as usize) else {
            return false;
        };
        let Some(header) = nal.first() else {
            return false;
        };
        match header & 31 {
            5 => return true,
            6..=9 | 12 => data = tail,
            _ => return false,
        }
    }
    false
}
