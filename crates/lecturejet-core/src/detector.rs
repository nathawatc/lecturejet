use crate::RATE;
use std::ops::Range;
use thiserror::Error;

const WINDOW: usize = 480;
const MINIMUM: u64 = 21_600;
const MARGIN: u64 = 7_200;
const MAX_SAMPLES: u64 = RATE as u64 * 7 * 86400;
const MAX_CUTS: usize = 100_000;

#[derive(Debug, Error, PartialEq)]
pub enum AnalysisError {
    #[error("no decoded audio samples")]
    Empty,
    #[error("non-finite PCM")]
    NonFinite,
    #[error("audio exceeds seven days")]
    Extent,
    #[error("more than 100000 cuts")]
    Cuts,
}

#[derive(Debug, PartialEq)]
pub struct Analysis {
    samples: u64,
    cuts: Vec<Range<u64>>,
}

impl Analysis {
    pub fn samples(&self) -> u64 {
        self.samples
    }
    pub fn cuts(&self) -> &[Range<u64>] {
        &self.cuts
    }
    pub fn removed(&self) -> u64 {
        self.cuts.iter().map(|c| c.end - c.start).sum()
    }
}

pub struct Detector {
    analysis: Analysis,
    threshold_squared: f64,
    pending: usize,
    energy: f64,
    quiet: Option<u64>,
    speech: bool,
}

impl Default for Detector {
    fn default() -> Self {
        Self {
            analysis: Analysis {
                samples: 0,
                cuts: Vec::new(),
            },
            threshold_squared: 10f64.powf(-38.0 / 20.0).powi(2),
            pending: 0,
            energy: 0.0,
            quiet: None,
            speech: false,
        }
    }
}

impl Detector {
    pub fn consume(&mut self, mut pcm: &[f32]) -> Result<(), AnalysisError> {
        if pcm.len() as u64 > MAX_SAMPLES - self.analysis.samples {
            return Err(AnalysisError::Extent);
        }
        while !pcm.is_empty() {
            let (part, rest) = pcm.split_at(pcm.len().min(WINDOW - self.pending));
            // Preserve summation order even when a decoder splits a window.
            for &sample in part {
                let x = f64::from(sample);
                self.energy += x * x;
            }
            self.pending += part.len();
            self.analysis.samples += part.len() as u64;
            if self.pending == WINDOW {
                self.window()?;
            }
            pcm = rest;
        }
        Ok(())
    }

    fn window(&mut self) -> Result<(), AnalysisError> {
        // Even 480 squared f32::MAX values fit in f64. NaN/Inf cannot cancel.
        if !self.energy.is_finite() {
            return Err(AnalysisError::NonFinite);
        }
        let start = self.analysis.samples - self.pending as u64;
        if self.energy / (self.pending as f64) < self.threshold_squared {
            self.quiet.get_or_insert(start);
        } else {
            self.speech = true;
            self.end_run(start)?;
        }
        self.energy = 0.0;
        self.pending = 0;
        Ok(())
    }

    fn end_run(&mut self, end: u64) -> Result<(), AnalysisError> {
        if let Some(start) = self.quiet.take()
            && end - start >= MINIMUM
            && end - start > 2 * MARGIN
        {
            if self.analysis.cuts.len() == MAX_CUTS {
                return Err(AnalysisError::Cuts);
            }
            self.analysis.cuts.push(start + MARGIN..end - MARGIN);
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Analysis, AnalysisError> {
        if self.analysis.samples == 0 {
            return Err(AnalysisError::Empty);
        }
        if self.pending != 0 {
            self.window()?;
        }
        if self.speech {
            self.end_run(self.analysis.samples)?;
        }
        Ok(self.analysis)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(pcm: &[f32], chunk: usize) -> Result<Analysis, AnalysisError> {
        let mut d = Detector::default();
        for part in pcm.chunks(chunk) {
            d.consume(part)?;
        }
        d.finish()
    }

    #[test]
    fn global_windows() {
        let mut pcm = vec![0.0; 96_001];
        pcm[..48_000].fill(0.5);
        let reference = scan(&pcm, pcm.len()).unwrap();
        assert_eq!(reference.cuts().len(), 1);
        assert_eq!(reference.cuts()[0], 55_200..88_801);
        for size in [1, 479, 480, 481, 1024, 8192] {
            assert_eq!(scan(&pcm, size).unwrap(), reference);
        }
    }

    #[test]
    fn equality_is_speech_and_minimum_is_inclusive() {
        for length in [MINIMUM - 1, MINIMUM] {
            let mut d = Detector {
                threshold_squared: 0.25,
                ..Default::default()
            };
            d.consume(&[0.5; WINDOW]).unwrap();
            d.consume(&vec![0.0; length as usize]).unwrap();
            assert_eq!(
                d.finish().unwrap().removed(),
                if length == MINIMUM {
                    MINIMUM - 2 * MARGIN
                } else {
                    0
                }
            );
        }
    }

    #[test]
    fn no_speech_or_no_quiet_keeps_everything() {
        for x in [0.0, 1.0] {
            assert_eq!(scan(&[x; 24_000], 1024).unwrap().removed(), 0);
        }
    }

    #[test]
    fn invalid_input() {
        assert_eq!(scan(&[], 1), Err(AnalysisError::Empty));
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(scan(&[x], 1), Err(AnalysisError::NonFinite));
        }
        let mut d = Detector::default();
        d.analysis.samples = MAX_SAMPLES;
        assert_eq!(d.consume(&[0.0]), Err(AnalysisError::Extent));
    }
}
