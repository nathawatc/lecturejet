#![doc = "Bounded, partition-independent PCM analysis."]

use lecturejet_core::{SampleIndex48k, SampleSpan, SilencePolicy};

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

#[derive(Debug)]
pub struct Detector {
    policy: SilencePolicy,
    next_sample: u64,
    quiet_start: Option<u64>,
    silences: Vec<DetectedSilence>,
}

impl Detector {
    pub fn new(policy: SilencePolicy) -> Self {
        Self {
            policy,
            next_sample: 0,
            quiet_start: None,
            silences: Vec::new(),
        }
    }

    pub fn consume(&mut self, pcm: PcmSpan<'_>) {
        for (offset, sample) in pcm.samples.iter().copied().enumerate() {
            let quiet = sample.abs() < threshold_amplitude(self.policy.threshold_dbfs());
            let position = pcm.start.as_u64() + offset as u64;
            if quiet {
                self.quiet_start.get_or_insert(position);
            } else {
                self.finish_quiet(position);
            }
            self.next_sample = position.saturating_add(1);
        }
    }

    pub fn finish(mut self) -> Vec<DetectedSilence> {
        self.finish_quiet(self.next_sample);
        self.silences
    }

    fn finish_quiet(&mut self, end: u64) {
        let Some(start) = self.quiet_start.take() else {
            return;
        };
        if end.saturating_sub(start) >= self.policy.min_silence_samples() {
            let margin = self.policy.margin_samples();
            let start = start.saturating_sub(margin);
            let end = end.saturating_add(margin);
            if let Some(span) =
                SampleSpan::new(SampleIndex48k::new(start), SampleIndex48k::new(end))
            {
                self.silences.push(DetectedSilence { span });
            }
        }
    }
}

fn threshold_amplitude(dbfs: f32) -> f32 {
    10.0_f32.powf(dbfs / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_do_not_change_quiet_run_detection() {
        let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
        let mut detector = Detector::new(policy);
        detector.consume(PcmSpan {
            start: SampleIndex48k::new(0),
            samples: &[0.0; 240],
        });
        detector.consume(PcmSpan {
            start: SampleIndex48k::new(240),
            samples: &[0.0; 240],
        });
        assert_eq!(detector.finish().len(), 1);
    }
}
