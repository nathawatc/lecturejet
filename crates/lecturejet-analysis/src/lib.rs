#![doc = "Bounded, partition-independent streaming PCM analysis."]

use lecturejet_core::{SampleIndex48k, SampleSpan, SilencePolicy};

pub const WINDOW_SAMPLES: u64 = 480;

#[derive(Clone, Copy, Debug)]
pub struct PcmSpan<'a> {
    pub start: SampleIndex48k,
    pub samples: &'a [f32],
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
    pub fn into_silences(self) -> Vec<DetectedSilence> {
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
    too_many_cuts: bool,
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
            too_many_cuts: false,
        }
    }

    pub fn consume(&mut self, pcm: PcmSpan<'_>) -> Result<(), AnalysisError> {
        let start = pcm.start.as_u64();
        if let Some(next) = self.next_sample {
            if start < next {
                return Err(AnalysisError::DiscontinuousInput);
            }
            if start > next {
                self.finish_window();
                self.finish_quiet(next)?;
                self.next_sample = Some(start);
                self.reset_window(start);
            }
        } else {
            self.next_sample = Some(start);
            self.observed_start = Some(start);
            self.reset_window(start);
        }
        for (offset, sample) in pcm.samples.iter().copied().enumerate() {
            if !sample.is_finite() {
                return Err(AnalysisError::NonFiniteSample);
            }
            let position = start
                .checked_add(offset as u64)
                .ok_or(AnalysisError::ArithmeticOverflow)?;
            // A chunk can end anywhere; the window state, not the chunk boundary, owns the cursor.
            if position != self.next_sample.expect("cursor initialized") {
                return Err(AnalysisError::DiscontinuousInput);
            }
            self.window_energy += f64::from(sample) * f64::from(sample);
            self.window_count += 1;
            self.next_sample = Some(
                position
                    .checked_add(1)
                    .ok_or(AnalysisError::ArithmeticOverflow)?,
            );
            self.observed_end = self.next_sample;
            let boundary = position
                .checked_add(1)
                .ok_or(AnalysisError::ArithmeticOverflow)?;
            let window_end = self
                .window_start
                .checked_add(WINDOW_SAMPLES)
                .ok_or(AnalysisError::ArithmeticOverflow)?;
            if boundary >= window_end {
                self.finish_window();
                self.reset_window(boundary);
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<AnalysisResult, AnalysisError> {
        if self.observed_start.is_none() {
            return Err(AnalysisError::NoSamples);
        }
        self.finish_window();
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

    fn finish_window(&mut self) {
        if self.window_count == 0 {
            return;
        }
        let quiet =
            self.window_energy / (self.window_count as f64) < self.policy.threshold_squared();
        let end = self.window_start.saturating_add(self.window_count);
        if quiet {
            self.quiet_start.get_or_insert(self.window_start);
        } else {
            self.saw_non_quiet = true;
            let _ = self.finish_quiet_unchecked(self.window_start);
        }
        if !quiet && self.quiet_start.is_some() {
            let _ = self.finish_quiet_unchecked(self.window_start);
        }
        // A non-quiet window is a hard boundary. A quiet window is extended only by its observed samples.
        if quiet {
            self.next_sample = self.next_sample.or(Some(end));
        }
    }

    fn finish_quiet_unchecked(&mut self, end: u64) -> Option<()> {
        let start = self.quiet_start.take()?;
        if end.saturating_sub(start) < self.policy.min_silence_samples() {
            return Some(());
        }
        let cut_start = start.saturating_sub(self.policy.margin_samples());
        let cut_end = end.checked_add(self.policy.margin_samples())?;
        let span = SampleSpan::new(SampleIndex48k::new(cut_start), SampleIndex48k::new(cut_end))?;
        if self.silences.len() >= lecturejet_core::EditPlan::MAX_CUTS {
            self.too_many_cuts = true;
            return None;
        }
        self.silences.push(DetectedSilence { span });
        Some(())
    }

    fn finish_quiet(&mut self, end: u64) -> Result<(), AnalysisError> {
        if self.quiet_start.is_some() && end.checked_add(self.policy.margin_samples()).is_none() {
            return Err(AnalysisError::ArithmeticOverflow);
        }
        let _ = self.finish_quiet_unchecked(end);
        if self.too_many_cuts {
            Err(AnalysisError::TooManyCuts)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pcm(start: u64, values: &[f32]) -> PcmSpan<'_> {
        PcmSpan {
            start: SampleIndex48k::new(start),
            samples: values,
        }
    }

    #[test]
    fn rms_is_partition_invariant_and_uses_strict_threshold() {
        let policy = SilencePolicy::new(-38.0, 450, 150).unwrap();
        let quiet = vec![0.0; 21_600];
        let mut one = Detector::new(policy);
        one.consume(pcm(0, &quiet)).unwrap();
        let expected = one.finish().unwrap().into_silences();
        let mut split = Detector::new(policy);
        for (i, chunk) in quiet.chunks(137).enumerate() {
            split.consume(pcm((i * 137) as u64, chunk)).unwrap();
        }
        assert_eq!(split.finish().unwrap().into_silences(), expected);
        assert_eq!(expected[0].span().start().as_u64(), 0);
        assert_eq!(expected[0].span().end().as_u64(), 28_800);
    }

    #[test]
    fn gaps_do_not_join_quiet_material() {
        let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
        let mut detector = Detector::new(policy);
        detector.consume(pcm(0, &[0.0; 480])).unwrap();
        detector.consume(pcm(960, &[0.0; 480])).unwrap();
        assert_eq!(detector.finish().unwrap().silences().len(), 2);
    }

    #[test]
    fn empty_input_is_a_structured_failure() {
        let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
        assert_eq!(
            Detector::new(policy).finish(),
            Err(AnalysisError::NoSamples)
        );
    }

    #[test]
    fn cut_budget_fails_before_plan_construction_can_grow_unbounded() {
        let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
        let mut detector = Detector::new(policy);
        for index in 0..=lecturejet_core::EditPlan::MAX_CUTS {
            let start = (index as u64) * 960;
            detector.consume(pcm(start, &[0.0; 480])).unwrap();
        }
        assert_eq!(detector.finish(), Err(AnalysisError::TooManyCuts));
    }

    #[test]
    fn nonfinite_and_overlap_are_failures() {
        let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
        let mut detector = Detector::new(policy);
        assert_eq!(
            detector.consume(pcm(0, &[f32::NAN])),
            Err(AnalysisError::NonFiniteSample)
        );
        detector.consume(pcm(0, &[0.0; 4])).unwrap();
        assert_eq!(
            detector.consume(pcm(2, &[0.0])),
            Err(AnalysisError::DiscontinuousInput)
        );
    }
}
