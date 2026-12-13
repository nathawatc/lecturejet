use std::hint::black_box;
use std::time::Instant;

use lecturejet_analysis::{Detector, PcmSpan};
use lecturejet_core::{SampleIndex48k, SilencePolicy};

fn main() {
    let policy = SilencePolicy::new(-38.0, 450, 150).expect("baseline policy");
    let samples = vec![0.0_f32; 48_000 * 10];
    let start = Instant::now();
    let mut detector = Detector::new(policy);
    for (offset, chunk) in samples.chunks(8_192).enumerate() {
        detector
            .consume(PcmSpan {
                start: SampleIndex48k::new((offset * 8_192) as u64),
                samples: chunk,
                discontinuous: false,
            })
            .expect("finite contiguous input");
    }
    let result = detector.finish().expect("valid analysis");
    black_box(result);
    eprintln!(
        "detector: {} samples in {:?}",
        samples.len(),
        start.elapsed()
    );
}
