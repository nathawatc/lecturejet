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
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SampleIndex48k(u64);

impl SampleIndex48k {
    pub const fn new(index: u64) -> Self {
        Self(index)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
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

    #[allow(clippy::len_without_is_empty)]
    pub const fn len(self) -> u64 {
        self.end.0 - self.start.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_conversion_uses_wide_intermediate() {
        let t = SourceTime::from_nanos(MAX_SOURCE_NANOS).unwrap();
        assert_eq!(
            SampleIndex48k::from_source_time_ceil(t).unwrap().as_u64(),
            29_030_400_000
        );
    }
}
