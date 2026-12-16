use crate::{EditPlan, MAX_SOURCE_SAMPLES, PlanError, SAMPLE_RATE, SampleIndex48k, SampleSpan};
use std::ops::Range;
use thiserror::Error;

const WINDOW: usize = 480;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SilencePolicy {
    threshold_squared: f64,
    min_silence_samples: u64,
    margin_samples: u64,
}

impl SilencePolicy {
    pub fn new(threshold_dbfs: f32, min_silence_ms: u64, margin_ms: u64) -> Option<Self> {
        if !(-120.0..=0.0).contains(&threshold_dbfs) {
            return None;
        }
        let samples = |ms: u64| {
            ms.checked_mul(SAMPLE_RATE / 1000)
                .filter(|&n| n <= MAX_SOURCE_SAMPLES)
        };
        let amplitude = 10.0_f64.powf(f64::from(threshold_dbfs) / 20.0);
        Some(Self {
            threshold_squared: amplitude * amplitude,
            min_silence_samples: samples(min_silence_ms)?,
            margin_samples: samples(margin_ms)?,
        })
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

impl Default for SilencePolicy {
    fn default() -> Self {
        Self::new(-38.0, 450, 150).unwrap()
    }
}

#[derive(Debug, Error, PartialEq)]
pub enum AnalysisError {
    #[error("no decoded audio samples")]
    Empty,
    #[error("non-finite PCM")]
    NonFinite,
    #[error("audio exceeds seven days")]
    Extent,
    #[error("audio position moved backwards")]
    Backwards,
    #[error("more than 100000 cuts")]
    Cuts,
    #[error(transparent)]
    Plan(#[from] PlanError),
}

#[derive(Debug, PartialEq)]
pub struct Analysis {
    samples: u64,
    plan: EditPlan,
}

impl Analysis {
    /// Actually decoded samples, excluding unobserved gaps.
    pub fn samples(&self) -> u64 {
        self.samples
    }
    /// Exclusive audio-relative end, including gaps.
    pub fn extent(&self) -> u64 {
        self.plan.source_end().as_u64()
    }
    pub fn plan(&self) -> &EditPlan {
        &self.plan
    }
    pub fn cuts(&self) -> &[Range<u64>] {
        self.plan.cuts()
    }
    pub fn removed(&self) -> u64 {
        self.extent() - self.plan.kept_samples()
    }
}

/// Streaming mono 48 kHz RMS detector. Discard the detector on error.
#[derive(Default)]
pub struct Detector {
    policy: SilencePolicy,
    samples: u64,
    position: u64,
    cuts: Vec<SampleSpan>,
    pending: usize,
    energy: [f64; 4],
    quiet: Option<u64>,
    speech: bool,
}

impl Detector {
    pub fn new(policy: SilencePolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }

    pub fn progress(&self) -> (u64, usize) {
        (self.samples, self.cuts.len())
    }

    pub fn consume(&mut self, mut pcm: &[f32]) -> Result<(), AnalysisError> {
        if pcm.len() as u64 > MAX_SOURCE_SAMPLES - self.position {
            return Err(AnalysisError::Extent);
        }
        while !pcm.is_empty() {
            let (part, rest) = pcm.split_at(pcm.len().min(WINDOW - self.pending));
            // Independent sums avoid a 480-add dependency chain. Assign samples
            // by window position, not by the start of the decoder buffer.
            let prefix = part
                .len()
                .min(self.pending.next_multiple_of(4) - self.pending);
            for (i, &sample) in part[..prefix].iter().enumerate() {
                self.energy[(self.pending + i) % 4] += f64::from(sample).powi(2);
            }
            let (groups, tail) = part[prefix..].as_chunks::<4>();
            for group in groups {
                for (sum, &sample) in self.energy.iter_mut().zip(group) {
                    *sum += f64::from(sample).powi(2);
                }
            }
            for (sum, &sample) in self.energy.iter_mut().zip(tail) {
                *sum += f64::from(sample).powi(2);
            }
            // Even 480 squared f32::MAX values fit in f64. NaN/Inf cannot cancel.
            if !self.energy.iter().sum::<f64>().is_finite() {
                return Err(AnalysisError::NonFinite);
            }
            self.pending += part.len();
            self.samples += part.len() as u64;
            self.position += part.len() as u64;
            if self.pending == WINDOW {
                self.window()?;
            }
            pcm = rest;
        }
        Ok(())
    }

    fn window(&mut self) -> Result<(), AnalysisError> {
        let start = self.position - self.pending as u64;
        if self.energy.iter().sum::<f64>() / (self.pending as f64) < self.policy.threshold_squared {
            self.quiet.get_or_insert(start);
        } else {
            self.speech = true;
            self.end_run(start)?;
        }
        self.energy = [0.0; 4];
        self.pending = 0;
        Ok(())
    }

    fn end_run(&mut self, end: u64) -> Result<(), AnalysisError> {
        let margin = self.policy.margin_samples;
        if let Some(start) = self.quiet.take()
            && end - start >= self.policy.min_silence_samples
            && end - start > 2 * margin
        {
            if self.cuts.len() == EditPlan::MAX_CUTS {
                return Err(AnalysisError::Cuts);
            }
            let start = SampleIndex48k::new(start + margin).ok_or(AnalysisError::Extent)?;
            let end = SampleIndex48k::new(end - margin).ok_or(AnalysisError::Extent)?;
            self.cuts
                .push(SampleSpan::new(start, end).expect("positive trimmed run"));
        }
        Ok(())
    }

    /// Close the current segment, even at a contiguous boundary. `next` is
    /// absolute relative to the audio origin, not a gap length.
    pub fn discontinuity(&mut self, next: u64) -> Result<(), AnalysisError> {
        if next < self.position {
            return Err(AnalysisError::Backwards);
        }
        if next > MAX_SOURCE_SAMPLES {
            return Err(AnalysisError::Extent);
        }
        if self.pending != 0 {
            self.window()?;
        }
        self.end_run(self.position)?;
        self.position = next;
        Ok(())
    }

    pub fn finish(mut self) -> Result<Analysis, AnalysisError> {
        if self.samples == 0 {
            return Err(AnalysisError::Empty);
        }
        self.discontinuity(self.position)?;
        if !self.speech {
            self.cuts.clear();
        }
        let end = SampleIndex48k::new(self.position).ok_or(AnalysisError::Extent)?;
        Ok(Analysis {
            samples: self.samples,
            plan: EditPlan::from_detected_cuts(end, &self.cuts)?,
        })
    }
}
