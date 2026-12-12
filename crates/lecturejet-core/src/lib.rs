#![doc = "Pure domain values shared by LectureJet workflow owners."]

use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SourceTime(u64);

impl SourceTime {
    pub const fn from_nanos(nanos: u64) -> Option<Self> {
        Some(Self(nanos))
    }

    pub const fn as_nanos(self) -> u64 {
        self.0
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
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SampleIndex48k(u64);

impl SampleIndex48k {
    pub const RATE: NonZeroU64 = NonZeroU64::new(48_000).expect("constant is non-zero");

    pub const fn new(index: u64) -> Self {
        Self(index)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SampleSpan {
    start: SampleIndex48k,
    end: SampleIndex48k,
}

impl SampleSpan {
    pub const fn new(start: SampleIndex48k, end: SampleIndex48k) -> Option<Self> {
        if start.as_u64() < end.as_u64() {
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
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilencePolicy {
    threshold_dbfs: f32,
    min_silence_samples: u64,
    margin_samples: u64,
}

impl SilencePolicy {
    pub fn new(threshold_dbfs: f32, min_silence_ms: u64, margin_ms: u64) -> Option<Self> {
        if !threshold_dbfs.is_finite() || !(-120.0..=0.0).contains(&threshold_dbfs) {
            return None;
        }
        let min_silence_samples = min_silence_ms.checked_mul(48)?;
        let margin_samples = margin_ms.checked_mul(48)?;
        Some(Self {
            threshold_dbfs,
            min_silence_samples,
            margin_samples,
        })
    }

    pub const fn threshold_dbfs(self) -> f32 {
        self.threshold_dbfs
    }
    pub const fn min_silence_samples(self) -> u64 {
        self.min_silence_samples
    }
    pub const fn margin_samples(self) -> u64 {
        self.margin_samples
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_spans_are_strictly_increasing() {
        assert!(SampleSpan::new(SampleIndex48k::new(1), SampleIndex48k::new(2)).is_some());
        assert!(SampleSpan::new(SampleIndex48k::new(2), SampleIndex48k::new(2)).is_none());
    }

    #[test]
    fn policy_rejects_non_finite_and_out_of_range_thresholds() {
        assert!(SilencePolicy::new(-38.0, 450, 150).is_some());
        assert!(SilencePolicy::new(f32::NAN, 450, 150).is_none());
        assert!(SilencePolicy::new(1.0, 450, 150).is_none());
    }
}
