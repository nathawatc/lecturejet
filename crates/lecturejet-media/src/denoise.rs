use crate::{Error, audio::Chunk};
use nnnoiseless::DenoiseState;

const BLOCK: usize = DenoiseState::FRAME_SIZE;

// Fixed 6 dB headroom for codec/downmix overshoot, not a per-block AGC.
const SCALE: f32 = i16::MAX as f32 / 2.0;

pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    input: [f32; BLOCK],
    output: [f32; BLOCK],
    filled: usize,
    delayed: usize,
}

impl Denoiser {
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            input: [0.; BLOCK],
            output: [0.; BLOCK],
            filled: 0,
            delayed: 0,
        }
    }

    fn process(
        &mut self,
        emit: &mut impl FnMut(Chunk<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.input[self.filled..].fill(0.);
        self.state.process_frame(&mut self.output, &self.input);
        // The impulse test measures one block of latency. Only the preceding
        // block's real samples are eligible, including on the synthetic drain.
        let valid = std::mem::replace(&mut self.delayed, self.filled);
        self.filled = 0;
        if valid != 0 {
            let samples = &mut self.output[..valid];
            for x in samples.iter_mut() {
                if !x.is_finite() {
                    return Err(Error::Invalid("nonfinite RNNoise output"));
                }
                *x /= SCALE;
            }
            emit(Chunk::Samples(samples))?;
        }
        Ok(())
    }

    pub fn push(
        &mut self,
        chunk: Chunk<'_>,
        emit: &mut impl FnMut(Chunk<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut pcm = match chunk {
            Chunk::Samples(pcm) => pcm,
            Chunk::Boundary(next) => {
                self.drain(emit)?;
                *self = Self::new();
                return emit(Chunk::Boundary(next));
            }
        };
        while !pcm.is_empty() {
            let (part, rest) = pcm.split_at((BLOCK - self.filled).min(pcm.len()));
            for (dest, &x) in self.input[self.filled..].iter_mut().zip(part) {
                if !(-2.0..=2.0).contains(&x) {
                    return Err(Error::Invalid("invalid PCM or RNNoise headroom exceeded"));
                }
                *dest = x * SCALE;
            }
            self.filled += part.len();
            pcm = rest;
            if self.filled == BLOCK {
                self.process(emit)?;
            }
        }
        Ok(())
    }

    pub fn drain(
        &mut self,
        emit: &mut impl FnMut(Chunk<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if self.filled != 0 {
            self.process(emit)?;
        }
        if self.delayed != 0 {
            self.process(emit)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peak(signal: &[f32]) -> usize {
        signal
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap()
            .0
    }

    fn run(input: &[f32], size: usize) -> Result<Vec<f32>, Error> {
        let mut d = Denoiser::new();
        let mut result = vec![];
        let mut emit = |part: Chunk<'_>| {
            if let Chunk::Samples(samples) = part {
                result.extend_from_slice(samples);
            }
            Ok(())
        };
        for part in input.chunks(size) {
            d.push(Chunk::Samples(part), &mut emit)?;
        }
        d.drain(&mut emit)?;
        Ok(result)
    }

    #[test]
    fn compensated_impulse_at_onset_and_tail() {
        for n in [1, 79, 479, 480, 481, 719, 960, 1441] {
            for pos in [0, n - 1] {
                let mut source = vec![0.; n];
                source[pos] = 1.125;
                let result = run(&source, 97).unwrap();
                assert_eq!(result.len(), n);
                assert_eq!(peak(&result), pos);
                assert!(result[pos].abs() > 0.001);
            }
        }
    }

    #[test]
    fn continuous_across_partitions_and_quiet_regions() {
        let mut signal: Vec<_> = (0..31001).map(|i| (i as f32 * 0.035).sin() * 0.4).collect();
        signal[3512..28654].fill(0.);
        let reference = run(&signal, signal.len()).unwrap();
        for size in [1, 479, 480, 8192] {
            assert_eq!(run(&signal, size).unwrap(), reference);
        }
        for x in [f32::NAN, f32::INFINITY, -2.01] {
            assert!(run(&[x], 1).is_err());
        }
    }

    #[test]
    fn raw_delay() {
        for pos in [0, 1, 157, 479, 480, 888, 1439] {
            let mut state = DenoiseState::new();
            let mut input = [0.; BLOCK * 4];
            input[pos] = 16384.;
            let mut output = [0.; BLOCK * 4];
            for (src, dst) in input
                .as_chunks::<BLOCK>()
                .0
                .iter()
                .zip(output.as_chunks_mut::<BLOCK>().0)
            {
                state.process_frame(dst, src);
            }
            let found = peak(&output);
            assert_eq!(found, pos + BLOCK);
            assert!(output[found].abs() > 1.0);
        }
    }
}
