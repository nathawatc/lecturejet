pub const NANOS_PER_SECOND: u64 = 1_000_000_000;
pub const SAMPLE_RATE: u64 = crate::RATE as u64;
const MAX_SECONDS: u64 = 7 * 24 * 60 * 60;
pub const MAX_SOURCE_NANOS: u64 = MAX_SECONDS * NANOS_PER_SECOND;
pub const MAX_SOURCE_SAMPLES: u64 = MAX_SECONDS * SAMPLE_RATE;

/// Nonnegative elapsed time, not an absolute stream timestamp.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SourceTime(u64);

impl SourceTime {
    pub fn from_nanos(nanos: u64) -> Option<Self> {
        (nanos <= MAX_SOURCE_NANOS).then_some(Self(nanos))
    }

    pub const fn as_nanos(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SampleIndex48k(u64);

impl SampleIndex48k {
    pub fn new(index: u64) -> Option<Self> {
        (index <= MAX_SOURCE_SAMPLES).then_some(Self(index))
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// First sample boundary at or after `time`.
    pub fn from_source_time_ceil(time: SourceTime) -> Self {
        let n = u128::from(time.0) * u128::from(SAMPLE_RATE);
        Self(n.div_ceil(u128::from(NANOS_PER_SECOND)) as u64)
    }

    /// Round down to whole nanoseconds so ceiling back yields this boundary.
    pub fn to_source_time_floor(self) -> SourceTime {
        let n = u128::from(self.0) * u128::from(NANOS_PER_SECOND);
        SourceTime((n / u128::from(SAMPLE_RATE)) as u64)
    }
}

/// A nonempty half-open interval in the audio timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SampleSpan {
    start: SampleIndex48k,
    end: SampleIndex48k,
}

impl SampleSpan {
    pub fn new(start: SampleIndex48k, end: SampleIndex48k) -> Option<Self> {
        (start < end).then_some(Self { start, end })
    }
    pub const fn start(self) -> SampleIndex48k {
        self.start
    }
    pub const fn end(self) -> SampleIndex48k {
        self.end
    }
    #[allow(clippy::len_without_is_empty)]
    pub const fn len(self) -> u64 {
        self.end.0 - self.start.0
    }
}

/// Positive rational seconds per signed presentation tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeBase {
    numerator: u32,
    denominator: u32,
}

impl TimeBase {
    pub fn new(numerator: u32, denominator: u32) -> Option<Self> {
        (numerator != 0 && denominator != 0).then_some(Self {
            numerator,
            denominator,
        })
    }

    /// Round toward negative infinity, including for pre-origin timestamps.
    pub fn rescale_floor(self, ticks: i64, to: Self) -> Option<i64> {
        // One signed 64-bit and two unsigned 32-bit factors fit in i128.
        let n = i128::from(ticks) * i128::from(self.numerator) * i128::from(to.denominator);
        let d = i128::from(self.denominator) * i128::from(to.numerator);
        n.div_euclid(d).try_into().ok()
    }

    /// Common integer units per tick and per sample, respectively.
    pub(crate) fn scales(self) -> (i128, i128) {
        (
            i128::from(self.numerator) * i128::from(SAMPLE_RATE),
            i128::from(self.denominator),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_sample_boundaries() {
        assert!(SourceTime::from_nanos(MAX_SOURCE_NANOS + 1).is_none());
        assert!(SampleIndex48k::new(MAX_SOURCE_SAMPLES + 1).is_none());
        assert_eq!(MAX_SOURCE_SAMPLES, 29_030_400_000);
        for index in [0, 1, 2, 48_000, MAX_SOURCE_SAMPLES - 1, MAX_SOURCE_SAMPLES] {
            let sample = SampleIndex48k::new(index).unwrap();
            assert_eq!(
                SampleIndex48k::from_source_time_ceil(sample.to_source_time_floor()),
                sample
            );
        }
        for (ns, sample) in [(1, 1), (20_833, 1), (20_834, 2), (62_500, 3)] {
            assert_eq!(
                SampleIndex48k::from_source_time_ceil(SourceTime::from_nanos(ns).unwrap()).as_u64(),
                sample
            );
        }
    }

    #[test]
    fn signed_rescaling_is_checked() {
        assert!(TimeBase::new(0, 1).is_none());
        assert!(TimeBase::new(1, 0).is_none());
        let frame = TimeBase::new(1001, 30000).unwrap();
        let ms = TimeBase::new(1, 1000).unwrap();
        assert_eq!(frame.rescale_floor(-1, ms), Some(-34));
        assert_eq!(frame.rescale_floor(30, ms), Some(1001));
        let huge = TimeBase::new(u32::MAX, 1).unwrap();
        assert_eq!(
            huge.rescale_floor(i64::MIN, TimeBase::new(1, u32::MAX).unwrap()),
            None
        );
    }
}
