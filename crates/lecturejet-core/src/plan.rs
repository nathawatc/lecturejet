use crate::{SampleIndex48k, SampleSpan, TimeBase};
use std::ops::Range;
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EditInterval {
    source: SampleSpan,
    output_start: SampleIndex48k,
}

impl EditInterval {
    pub const fn source(self) -> SampleSpan {
        self.source
    }
    pub const fn output_start(self) -> SampleIndex48k {
        self.output_start
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditPlan {
    source_end: SampleIndex48k,
    cuts: Vec<Range<u64>>,
    intervals: Vec<EditInterval>,
    kept_samples: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum PlanError {
    #[error("empty audio extent")]
    EmptyExtent,
    #[error("overlapping or unordered cuts")]
    OverlappingCut,
    #[error("cut outside audio extent")]
    OutsideExtent,
    #[error("more than 100000 cuts")]
    TooManyCuts,
}

impl EditPlan {
    pub const MAX_CUTS: usize = 100_000;

    /// Validate ordered candidates, merge touching cuts and retain the entire
    /// source if cutting would leave no output. The cap applies before merging.
    pub fn from_detected_cuts(
        source_end: SampleIndex48k,
        candidates: &[SampleSpan],
    ) -> Result<Self, PlanError> {
        let extent = source_end.as_u64();
        if extent == 0 {
            return Err(PlanError::EmptyExtent);
        }
        if candidates.len() > Self::MAX_CUTS {
            return Err(PlanError::TooManyCuts);
        }
        let mut cuts: Vec<Range<u64>> = Vec::with_capacity(candidates.len());
        for span in candidates {
            let start = span.start().as_u64();
            let end = span.end().as_u64();
            if end > extent {
                return Err(PlanError::OutsideExtent);
            }
            if let Some(last) = cuts.last_mut() {
                if start < last.end {
                    return Err(PlanError::OverlappingCut);
                }
                if start == last.end {
                    last.end = end;
                    continue;
                }
            }
            cuts.push(start..end);
        }
        if cuts.first() == Some(&(0..extent)) {
            cuts.clear();
        }

        let mut intervals = Vec::with_capacity(cuts.len() + 1);
        let mut cursor = 0;
        let mut kept_samples = 0;
        // The terminal boundary closes the last keep. All coordinates and
        // the sum of disjoint keep lengths are bounded by the checked extent.
        for cut in cuts.iter().chain(std::iter::once(&(extent..extent))) {
            if cursor < cut.start {
                let source = SampleSpan::new(
                    SampleIndex48k::new(cursor).unwrap(),
                    SampleIndex48k::new(cut.start).unwrap(),
                )
                .unwrap();
                intervals.push(EditInterval {
                    source,
                    output_start: SampleIndex48k::new(kept_samples).unwrap(),
                });
                kept_samples += source.len();
            }
            cursor = cut.end;
        }
        Ok(Self {
            source_end,
            cuts,
            intervals,
            kept_samples,
        })
    }

    pub const fn source_end(&self) -> SampleIndex48k {
        self.source_end
    }
    /// Timeline length after editing, including retained unknown gaps.
    pub const fn kept_samples(&self) -> u64 {
        self.kept_samples
    }
    pub fn cuts(&self) -> &[Range<u64>] {
        &self.cuts
    }
    pub fn intervals(&self) -> &[EditInterval] {
        &self.intervals
    }

    /// Includes the exclusive end boundary. Positions in a cut collapse to
    /// the preceding kept length.
    pub fn source_to_output(&self, source: SampleIndex48k) -> Option<SampleIndex48k> {
        if source > self.source_end {
            return None;
        }
        SampleIndex48k::new(
            self.kept_prefix(i128::from(source.as_u64()), 1)
                .try_into()
                .ok()?,
        )
    }

    /// Map signed presentation ticks in a shared clock, preserving the audio
    /// origin and media outside the audio extent. Floor only the final result;
    /// subtract a common output origin separately, never one per stream.
    pub fn map_presentation(&self, ticks: i64, audio_origin: i64, clock: TimeBase) -> Option<i64> {
        let (tick, sample) = clock.scales();
        let origin = i128::from(audio_origin);
        let relative = (i128::from(ticks) - origin) * tick;
        (origin + self.kept_prefix(relative, sample).div_euclid(tick))
            .try_into()
            .ok()
    }

    fn kept_prefix(&self, position: i128, scale: i128) -> i128 {
        if position <= 0 {
            return position;
        }
        let units = |index: SampleIndex48k| i128::from(index.as_u64()) * scale;
        let idx = self
            .intervals
            .partition_point(|interval| units(interval.source.end()) < position);
        match self.intervals.get(idx) {
            Some(interval) => {
                units(interval.output_start) + (position - units(interval.source.start())).max(0)
            }
            None => {
                i128::from(self.kept_samples) * scale + (position - units(self.source_end)).max(0)
            }
        }
    }
}
