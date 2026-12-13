use lecturejet_core::{SampleIndex48k, SampleSpan, SilencePolicy};

pub const WINDOW_SAMPLES: u64 = 480;

#[derive(Clone, Copy, Debug)]
pub struct PcmSpan<'a> {
    pub start: SampleIndex48k,
    pub samples: &'a [f32],
    pub discontinuous: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DetectedSilence {
    span: SampleSpan,
}

impl DetectedSilence {
    pub const fn span(self) -> SampleSpan {
        self.span
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnalysisError {
    DiscontinuousInput,
    NonFiniteSample,
    ArithmeticOverflow,
    NoSamples,
    TooManyCuts,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnalysisResult {
    silences: Vec<DetectedSilence>,
    observed: Option<SampleSpan>,
    all_silent: bool,
}

impl AnalysisResult {
    pub fn silences(&self) -> &[DetectedSilence] {
        &self.silences
    }

    pub const fn observed(&self) -> Option<SampleSpan> {
        self.observed
    }

    pub const fn all_silent(&self) -> bool {
        self.all_silent
    }

    #[cfg(test)]
    pub(crate) fn into_silences(self) -> Vec<DetectedSilence> {
        self.silences
    }
}

#[derive(Debug)]
pub struct Detector {
    policy: SilencePolicy,
    next_sample: Option<u64>,
    window_start: u64,
    window_count: u64,
    window_energy: f64,
    quiet_start: Option<u64>,
    silences: Vec<DetectedSilence>,
    observed_start: Option<u64>,
    observed_end: Option<u64>,
    saw_non_quiet: bool,
}

impl Detector {
    pub fn new(policy: SilencePolicy) -> Self {
        Self {
            policy,
            next_sample: None,
            window_start: 0,
            window_count: 0,
            window_energy: 0.0,
            quiet_start: None,
            silences: Vec::new(),
            observed_start: None,
            observed_end: None,
            saw_non_quiet: false,
        }
    }

    pub fn consume(&mut self, pcm: PcmSpan<'_>) -> Result<(), AnalysisError> {
        let start = pcm.start.as_u64();
        if let Some(next) = self.next_sample {
            if start < next {
                return Err(AnalysisError::DiscontinuousInput);
            }
            if start > next || pcm.discontinuous {
                // A DISCONT buffer is a hard analysis boundary even when its
                // timestamp happens to land exactly at the next sample.
                self.finish_window()?;
                self.finish_quiet(start.max(next))?;
                self.next_sample = Some(start);
                self.reset_window(start);
            }
        } else {
            self.next_sample = Some(start);
            self.observed_start = Some(start);
            self.reset_window(start);
        }
        let end = start
            .checked_add(pcm.samples.len() as u64)
            .ok_or(AnalysisError::ArithmeticOverflow)?;
        let mut cursor = start;
        let mut remaining = pcm.samples;
        while !remaining.is_empty() {
            let need = (WINDOW_SAMPLES - self.window_count) as usize;
            let take = remaining.len().min(need);
            let (slice, rest) = remaining.split_at(take);
            // Keep exact left-to-right f64 summation order for partition invariance.
            let mut energy = self.window_energy;
            for &sample in slice {
                if !sample.is_finite() {
                    return Err(AnalysisError::NonFiniteSample);
                }
                energy += f64::from(sample) * f64::from(sample);
            }
            self.window_energy = energy;
            self.window_count += take as u64;
            cursor += take as u64;
            self.next_sample = Some(cursor);
            self.observed_end = Some(cursor);
            if self.window_count == WINDOW_SAMPLES {
                self.finish_window()?;
                self.reset_window(cursor);
            }
            remaining = rest;
        }
        debug_assert_eq!(cursor, end);
        Ok(())
    }

    pub fn finish(mut self) -> Result<AnalysisResult, AnalysisError> {
        if self.observed_start.is_none() {
            return Err(AnalysisError::NoSamples);
        }
        self.finish_window()?;
        if let Some(end) = self.next_sample {
            self.finish_quiet(end)?;
        }
        let observed = match (self.observed_start, self.observed_end) {
            (Some(start), Some(end)) => {
                SampleSpan::new(SampleIndex48k::new(start), SampleIndex48k::new(end))
            }
            _ => None,
        };
        Ok(AnalysisResult {
            silences: self.silences,
            observed,
            all_silent: !self.saw_non_quiet,
        })
    }

    fn reset_window(&mut self, start: u64) {
        self.window_start = start;
        self.window_count = 0;
        self.window_energy = 0.0;
    }

    fn finish_window(&mut self) -> Result<(), AnalysisError> {
        if self.window_count == 0 {
            return Ok(());
        }
        let quiet =
            self.window_energy / (self.window_count as f64) < self.policy.threshold_squared();
        let end = self.window_start.saturating_add(self.window_count);
        if quiet {
            self.quiet_start.get_or_insert(self.window_start);
            // A non-quiet window is a hard boundary. A quiet window is extended only by its observed samples.
            self.next_sample = self.next_sample.or(Some(end));
        } else {
            self.saw_non_quiet = true;
            self.finish_quiet(self.window_start)?;
        }
        Ok(())
    }

    fn finish_quiet(&mut self, end: u64) -> Result<(), AnalysisError> {
        let Some(start) = self.quiet_start.take() else {
            return Ok(());
        };
        if end <= start || end - start < self.policy.min_silence_samples() {
            return Ok(());
        }
        let margin = self.policy.margin_samples();
        let cut_start = start
            .checked_add(margin)
            .ok_or(AnalysisError::ArithmeticOverflow)?;
        let Some(cut_end) = end.checked_sub(margin) else {
            return Ok(());
        };
        let Some(span) =
            SampleSpan::new(SampleIndex48k::new(cut_start), SampleIndex48k::new(cut_end))
        else {
            return Ok(());
        };
        if self.silences.len() >= lecturejet_core::EditPlan::MAX_CUTS {
            return Err(AnalysisError::TooManyCuts);
        }
        self.silences.push(DetectedSilence { span });
        Ok(())
    }
}
