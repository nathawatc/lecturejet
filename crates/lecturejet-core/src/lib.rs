#![doc = "Checked, dependency-free domain values and immutable edit plans."]

use std::num::NonZeroU64;

pub const NANOS_PER_SECOND: u64 = 1_000_000_000;
pub const SAMPLE_RATE: u64 = 48_000;
pub const MAX_SOURCE_NANOS: u64 = 7 * 24 * 60 * 60 * NANOS_PER_SECOND;
pub const MAX_SOURCE_SAMPLES: u64 = MAX_SOURCE_NANOS / NANOS_PER_SECOND * SAMPLE_RATE;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SourceTime(u64);

impl SourceTime {
    pub const fn from_nanos(nanos: u64) -> Option<Self> {
        if nanos <= MAX_SOURCE_NANOS {
            Some(Self(nanos))
        } else {
            None
        }
    }
    pub const fn as_nanos(self) -> u64 {
        self.0
    }
    pub fn checked_add(self, other: Self) -> Option<Self> {
        Self::from_nanos(self.0.checked_add(other.0)?)
    }
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        Self::from_nanos(self.0.checked_sub(other.0)?)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct OutputTime(u64);

impl OutputTime {
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }
    pub const fn as_nanos(self) -> u64 {
        self.0
    }
    pub fn checked_add(self, other: Self) -> Option<Self> {
        Some(Self(self.0.checked_add(other.0)?))
    }
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        Some(Self(self.0.checked_sub(other.0)?))
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SampleIndex48k(u64);

impl SampleIndex48k {
    pub const RATE: NonZeroU64 = NonZeroU64::new(SAMPLE_RATE).expect("constant is non-zero");
    pub const fn new(index: u64) -> Self {
        Self(index)
    }
    pub const fn as_u64(self) -> u64 {
        self.0
    }
    pub fn checked_add(self, count: u64) -> Option<Self> {
        Some(Self(self.0.checked_add(count)?))
    }
    pub fn checked_sub(self, count: u64) -> Option<Self> {
        Some(Self(self.0.checked_sub(count)?))
    }
    pub fn to_source_time(self) -> Option<SourceTime> {
        let nanos = (self.0 as u128).checked_mul(NANOS_PER_SECOND as u128)? / SAMPLE_RATE as u128;
        SourceTime::from_nanos(u64::try_from(nanos).ok()?)
    }
    pub fn from_source_time_floor(time: SourceTime) -> Self {
        Self(((time.as_nanos() as u128 * SAMPLE_RATE as u128) / NANOS_PER_SECOND as u128) as u64)
    }
    pub fn from_source_time_ceil(time: SourceTime) -> Option<Self> {
        let n = time.as_nanos() as u128 * SAMPLE_RATE as u128;
        Self::new(u64::try_from(n.div_ceil(NANOS_PER_SECOND as u128)).ok()?).into()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SampleSpan {
    start: SampleIndex48k,
    end: SampleIndex48k,
}
impl SampleSpan {
    pub const fn new(start: SampleIndex48k, end: SampleIndex48k) -> Option<Self> {
        if start.0 < end.0 {
            Some(Self { start, end })
        } else {
            None
        }
    }
    pub const fn start(self) -> SampleIndex48k {
        self.start
    }
    pub const fn end(self) -> SampleIndex48k {
        self.end
    }
    pub const fn len(self) -> u64 {
        self.end.0 - self.start.0
    }
    pub const fn is_empty(self) -> bool {
        self.start.0 == self.end.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceExtent {
    start: SourceTime,
    end: SourceTime,
}
impl SourceExtent {
    pub fn new(start: SourceTime, end: SourceTime) -> Option<Self> {
        (start < end).then_some(Self { start, end })
    }
    pub const fn start(self) -> SourceTime {
        self.start
    }
    pub const fn end(self) -> SourceTime {
        self.end
    }
    pub fn duration(self) -> SourceTime {
        SourceTime(self.end.0 - self.start.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceSpan {
    start: SourceTime,
    end: SourceTime,
}
impl SourceSpan {
    pub fn new(extent: SourceExtent, start: SourceTime, end: SourceTime) -> Option<Self> {
        (extent.start <= start && start < end && end <= extent.end).then_some(Self { start, end })
    }
    pub const fn start(self) -> SourceTime {
        self.start
    }
    pub const fn end(self) -> SourceTime {
        self.end
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilencePolicy {
    threshold_dbfs: f32,
    threshold_squared: f64,
    min_silence_samples: u64,
    margin_samples: u64,
}
impl SilencePolicy {
    pub fn new(threshold_dbfs: f32, min_silence_ms: u64, margin_ms: u64) -> Option<Self> {
        if !threshold_dbfs.is_finite() || !(-120.0..=0.0).contains(&threshold_dbfs) {
            return None;
        }
        let min_silence_samples = min_silence_ms.checked_mul(SAMPLE_RATE / 1_000)?;
        let margin_samples = margin_ms.checked_mul(SAMPLE_RATE / 1_000)?;
        let amplitude = 10.0_f64.powf(threshold_dbfs as f64 / 20.0);
        Some(Self {
            threshold_dbfs,
            threshold_squared: amplitude * amplitude,
            min_silence_samples,
            margin_samples,
        })
    }
    pub const fn threshold_dbfs(self) -> f32 {
        self.threshold_dbfs
    }
    pub const fn threshold_squared(self) -> f64 {
        self.threshold_squared
    }
    pub const fn min_silence_samples(self) -> u64 {
        self.min_silence_samples
    }
    pub const fn margin_samples(self) -> u64 {
        self.margin_samples
    }
}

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
    pub fn output_end(self) -> SampleIndex48k {
        SampleIndex48k(self.output_start.0 + self.source.len())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditPlan {
    source_end: SampleIndex48k,
    intervals: Vec<EditInterval>,
    kept_samples: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanError {
    EmptyExtent,
    UnorderedCut,
    OverlappingCut,
    OutsideExtent,
    TooManyCuts,
    ArithmeticOverflow,
    EmptyKeep,
}

impl EditPlan {
    pub const MAX_CUTS: usize = 100_000;
    pub fn from_detected_cuts(
        source_end: SampleIndex48k,
        cuts: &[SampleSpan],
    ) -> Result<Self, PlanError> {
        if source_end.as_u64() == 0 {
            return Err(PlanError::EmptyExtent);
        }
        if source_end.as_u64() > MAX_SOURCE_SAMPLES {
            return Err(PlanError::ArithmeticOverflow);
        }
        if cuts.len() > Self::MAX_CUTS {
            return Err(PlanError::TooManyCuts);
        }
        let mut normalized: Vec<SampleSpan> = Vec::with_capacity(cuts.len());
        let mut previous_end = 0;
        for cut in cuts {
            if cut.end() > source_end || cut.start().as_u64() < previous_end {
                return Err(if cut.end() > source_end {
                    PlanError::OutsideExtent
                } else {
                    PlanError::OverlappingCut
                });
            }
            if cut.start().as_u64() == previous_end
                && let Some(last) = normalized.last_mut()
            {
                *last = SampleSpan::new(last.start(), cut.end())
                    .ok_or(PlanError::ArithmeticOverflow)?;
            } else {
                normalized.push(*cut);
            }
            previous_end = cut.end().as_u64();
        }
        let mut intervals = Vec::with_capacity(normalized.len() + 1);
        let mut cursor = 0u64;
        let mut output = 0u64;
        for cut in normalized {
            if cursor < cut.start().as_u64() {
                let span = SampleSpan::new(SampleIndex48k(cursor), cut.start())
                    .ok_or(PlanError::ArithmeticOverflow)?;
                intervals.push(EditInterval {
                    source: span,
                    output_start: SampleIndex48k(output),
                });
                output = output
                    .checked_add(span.len())
                    .ok_or(PlanError::ArithmeticOverflow)?;
            }
            cursor = cut.end().as_u64();
        }
        if cursor < source_end.as_u64() {
            let span = SampleSpan::new(SampleIndex48k(cursor), source_end)
                .ok_or(PlanError::ArithmeticOverflow)?;
            intervals.push(EditInterval {
                source: span,
                output_start: SampleIndex48k(output),
            });
            output = output
                .checked_add(span.len())
                .ok_or(PlanError::ArithmeticOverflow)?;
        }
        if intervals.is_empty() {
            return Err(PlanError::EmptyKeep);
        }
        Ok(Self {
            source_end,
            intervals,
            kept_samples: output,
        })
    }
    pub const fn source_end(&self) -> SampleIndex48k {
        self.source_end
    }
    pub const fn kept_samples(&self) -> u64 {
        self.kept_samples
    }
    pub fn intervals(&self) -> &[EditInterval] {
        &self.intervals
    }
    pub fn source_to_output(&self, source: SampleIndex48k) -> Option<SampleIndex48k> {
        if source > self.source_end {
            return None;
        }
        let idx = self
            .intervals
            .partition_point(|interval| interval.source.end() < source);
        let Some(interval) = self.intervals.get(idx) else {
            return Some(SampleIndex48k(self.kept_samples));
        };
        if source < interval.source.start() {
            Some(interval.output_start)
        } else {
            Some(SampleIndex48k(
                interval.output_start.0 + (source.0 - interval.source.start().0),
            ))
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_rejects_invalid_values() {
        assert!(SilencePolicy::new(-38.0, 450, 150).is_some());
        assert!(SilencePolicy::new(f32::NAN, 450, 150).is_none());
        assert!(SilencePolicy::new(1.0, 450, 150).is_none());
        assert!(SilencePolicy::new(-38.0, u64::MAX, 0).is_none());
    }
    #[test]
    fn plan_complements_and_maps_cuts() {
        let end = SampleIndex48k::new(100);
        let cuts = [
            SampleSpan::new(SampleIndex48k::new(0), SampleIndex48k::new(10)).unwrap(),
            SampleSpan::new(SampleIndex48k::new(20), SampleIndex48k::new(40)).unwrap(),
            SampleSpan::new(SampleIndex48k::new(90), SampleIndex48k::new(100)).unwrap(),
        ];
        let plan = EditPlan::from_detected_cuts(end, &cuts).unwrap();
        assert_eq!(plan.kept_samples(), 60);
        // Leading cut collapses to 0.
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(0)),
            Some(SampleIndex48k::new(0))
        );
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(5)),
            Some(SampleIndex48k::new(0))
        );
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(10)),
            Some(SampleIndex48k::new(0))
        );
        // First kept interval [10, 20) -> [0, 10).
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(15)),
            Some(SampleIndex48k::new(5))
        );
        // Middle cut [20, 40) collapses to 10.
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(20)),
            Some(SampleIndex48k::new(10))
        );
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(30)),
            Some(SampleIndex48k::new(10))
        );
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(40)),
            Some(SampleIndex48k::new(10))
        );
        // Second kept interval [40, 90) -> [10, 60).
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(65)),
            Some(SampleIndex48k::new(35))
        );
        // Trailing cut [90, 100) collapses to kept_samples (60).
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(90)),
            Some(SampleIndex48k::new(60))
        );
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(95)),
            Some(SampleIndex48k::new(60))
        );
        assert_eq!(
            plan.source_to_output(SampleIndex48k::new(100)),
            Some(SampleIndex48k::new(60))
        );
        assert_eq!(plan.source_to_output(SampleIndex48k::new(101)), None);
    }
    #[test]
    fn plan_rejects_extent_beyond_checked_duration_bound() {
        assert_eq!(
            EditPlan::from_detected_cuts(SampleIndex48k::new(MAX_SOURCE_SAMPLES + 1), &[]),
            Err(PlanError::ArithmeticOverflow)
        );
    }

    #[test]
    fn sample_conversion_uses_wide_intermediate() {
        let t = SourceTime::from_nanos(MAX_SOURCE_NANOS).unwrap();
        assert_eq!(
            SampleIndex48k::from_source_time_ceil(t).unwrap().as_u64(),
            29_030_400_000
        );
    }
}
