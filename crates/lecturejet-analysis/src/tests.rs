use crate::{AnalysisError, Detector, PcmSpan, WINDOW_SAMPLES};
use lecturejet_core::{SampleIndex48k, SampleSpan, SilencePolicy};

fn pcm(start: u64, values: &[f32]) -> PcmSpan<'_> {
    PcmSpan {
        start: SampleIndex48k::new(start),
        samples: values,
        discontinuous: false,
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
    assert_eq!(expected.len(), 1);
    assert_eq!(expected[0].span().start().as_u64(), 7_200);
    assert_eq!(expected[0].span().end().as_u64(), 14_400);
}

#[test]
fn adjacent_silences_separated_by_short_speech_do_not_overlap() {
    let policy = SilencePolicy::new(-38.0, 450, 150).unwrap();
    let ms = |millis: u64| millis * (lecturejet_core::SAMPLE_RATE / 1_000);
    let speech = |millis: u64| vec![0.2_f32; ms(millis) as usize];
    let quiet = |millis: u64| vec![0.0_f32; ms(millis) as usize];

    for short_speech_ms in [10_u64, 50, 100, 290] {
        let mut signal = Vec::new();
        signal.extend(speech(100)); // [0, 100ms)
        signal.extend(quiet(500)); // [100ms, 600ms) -> cut [250ms, 450ms)
        signal.extend(speech(short_speech_ms)); // [600ms, 600+short)
        let second_quiet_start = 600 + short_speech_ms;
        signal.extend(quiet(500)); // [second_quiet_start, second_quiet_start+500)
        signal.extend(speech(100));

        let mut detector = Detector::new(policy);
        detector.consume(pcm(0, &signal)).unwrap();
        let result = detector.finish().unwrap();
        let cuts: Vec<SampleSpan> = result.silences().iter().map(|s| s.span()).collect();
        assert_eq!(cuts.len(), 2, "short_speech_ms={short_speech_ms}");
        assert_eq!(
            cuts[0],
            SampleSpan::new(SampleIndex48k::new(ms(250)), SampleIndex48k::new(ms(450))).unwrap()
        );
        assert_eq!(
            cuts[1],
            SampleSpan::new(
                SampleIndex48k::new(ms(second_quiet_start + 150)),
                SampleIndex48k::new(ms(second_quiet_start + 350)),
            )
            .unwrap()
        );
        assert!(cuts[0].end() < cuts[1].start());

        let observed = result.observed().unwrap();
        let plan = lecturejet_core::EditPlan::from_detected_cuts(observed.end(), &cuts)
            .expect("shrunk cuts around short speech must produce a valid EditPlan");
        let removed: u64 = cuts.iter().map(|cut| cut.len()).sum();
        assert_eq!(plan.kept_samples(), observed.len() - removed);
    }
}

#[test]
fn empty_and_inverted_intervals_after_margin_are_discarded() {
    let ms = |millis: u64| millis * (lecturejet_core::SAMPLE_RATE / 1_000);

    // end < margin (100ms quiet starting at 0 with 150ms margin)
    let policy = SilencePolicy::new(-38.0, 100, 150).unwrap();
    let mut detector = Detector::new(policy);
    detector
        .consume(pcm(0, &vec![0.0; ms(100) as usize]))
        .unwrap();
    assert!(detector.finish().unwrap().silences().is_empty());

    // cut_start == cut_end (300ms quiet with 150ms margin on each side)
    let policy = SilencePolicy::new(-38.0, 200, 150).unwrap();
    let mut signal = vec![0.2_f32; ms(100) as usize];
    signal.extend(vec![0.0_f32; ms(300) as usize]);
    signal.extend(vec![0.2_f32; ms(100) as usize]);
    let mut detector = Detector::new(policy);
    detector.consume(pcm(0, &signal)).unwrap();
    assert!(detector.finish().unwrap().silences().is_empty());

    // cut_start > cut_end (250ms quiet with 150ms margin on each side)
    let mut signal = vec![0.2_f32; ms(100) as usize];
    signal.extend(vec![0.0_f32; ms(250) as usize]);
    signal.extend(vec![0.2_f32; ms(100) as usize]);
    let mut detector = Detector::new(policy);
    detector.consume(pcm(0, &signal)).unwrap();
    assert!(detector.finish().unwrap().silences().is_empty());
}

#[test]
fn margin_addition_overflow_returns_explicit_error() {
    let policy = SilencePolicy::new(-38.0, 10, 150).unwrap();

    // Overflow detected at finish()
    let start = u64::MAX - 1_000;
    let mut detector = Detector::new(policy);
    detector.consume(pcm(start, &[0.0; 480])).unwrap();
    assert_eq!(detector.finish(), Err(AnalysisError::ArithmeticOverflow));

    // Overflow detected when a non-quiet window closes the silence candidate
    let start = u64::MAX - 2_000;
    let mut detector = Detector::new(policy);
    let mut samples = vec![0.0_f32; 480];
    samples.extend([0.2_f32; 480]);
    assert_eq!(
        detector.consume(pcm(start, &samples)),
        Err(AnalysisError::ArithmeticOverflow)
    );
}

/// Reference implementation mirroring Go `ea5e2a6:internal/analyze/detector.go` at 48 kHz.
fn go_baseline_cuts(
    samples: &[f32],
    threshold_dbfs: f64,
    min_silence_ms: u64,
    margin_ms: u64,
) -> Vec<(u64, u64)> {
    let rate = lecturejet_core::SAMPLE_RATE as i64;
    let window_samples = WINDOW_SAMPLES as usize;
    let threshold = 10.0_f64.powf(threshold_dbfs / 20.0);
    let min_samples = (min_silence_ms as i64) * rate / 1_000;
    let margin_samples = (margin_ms as i64) * rate / 1_000;

    let mut in_silence = false;
    let mut quiet_start: i64 = 0;
    let mut last_sample: i64 = 0;
    let mut cuts = Vec::new();

    let finish_candidate = |quiet_start: i64, end_sample: i64, cuts: &mut Vec<(u64, u64)>| {
        if end_sample <= quiet_start || end_sample - quiet_start < min_samples {
            return;
        }
        let start = quiet_start + margin_samples;
        let end = end_sample - margin_samples;
        if end <= start {
            return;
        }
        cuts.push((start as u64, end as u64));
    };

    for (window_idx, chunk) in samples.chunks(window_samples).enumerate() {
        let start_sample = (window_idx * window_samples) as i64;
        let end = start_sample + chunk.len() as i64;
        if end > last_sample {
            last_sample = end;
        }
        let sum_sq: f64 = chunk.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        let rms = (sum_sq / chunk.len() as f64).sqrt();
        let silent = rms < threshold;
        if !in_silence {
            if silent {
                in_silence = true;
                quiet_start = start_sample;
            }
        } else if !silent {
            finish_candidate(quiet_start, start_sample, &mut cuts);
            in_silence = false;
        }
    }
    if in_silence {
        finish_candidate(quiet_start, last_sample, &mut cuts);
    }
    cuts
}

#[test]
fn differential_matches_go_baseline_ea5e2a6() {
    let ms = |millis: u64| (millis * (lecturejet_core::SAMPLE_RATE / 1_000)) as usize;
    let build = |segments: &[(f32, u64)]| -> Vec<f32> {
        let mut out = Vec::new();
        for &(amp, millis) in segments {
            out.extend(std::iter::repeat_n(amp, ms(millis)));
        }
        out
    };

    struct DifferentialCase<'a> {
        name: &'a str,
        threshold_db: f32,
        min_silence_ms: u64,
        margin_ms: u64,
        segments: &'a [(f32, u64)],
    }

    let cases = [
        DifferentialCase {
            name: "go_short_silence_preserved",
            threshold_db: -38.0,
            min_silence_ms: 450,
            margin_ms: 150,
            segments: &[(0.2, 100), (0.0, 400)],
        },
        DifferentialCase {
            name: "go_long_silence_shrunk_by_margin",
            threshold_db: -38.0,
            min_silence_ms: 450,
            margin_ms: 150,
            segments: &[(0.2, 100), (0.0, 5000), (0.2, 100)],
        },
        DifferentialCase {
            name: "go_margin_100ms_protects_speech",
            threshold_db: -38.0,
            min_silence_ms: 450,
            margin_ms: 100,
            segments: &[(0.2, 100), (0.0, 600), (0.2, 100)],
        },
        DifferentialCase {
            name: "adjacent_silences_short_speech_gap",
            threshold_db: -38.0,
            min_silence_ms: 450,
            margin_ms: 150,
            segments: &[(0.2, 100), (0.0, 600), (0.2, 40), (0.0, 700), (0.2, 100)],
        },
        DifferentialCase {
            name: "multiple_silences_mixed_durations",
            threshold_db: -38.0,
            min_silence_ms: 450,
            margin_ms: 150,
            segments: &[
                (0.0, 500),
                (0.2, 20),
                (0.0, 300),
                (0.2, 50),
                (0.0, 450),
                (0.2, 10),
                (0.0, 1000),
            ],
        },
        DifferentialCase {
            name: "margin_eliminates_exact_and_shorter_silences",
            threshold_db: -38.0,
            min_silence_ms: 200,
            margin_ms: 250,
            segments: &[(0.2, 100), (0.0, 500), (0.2, 100), (0.0, 520), (0.2, 100)],
        },
        DifferentialCase {
            name: "zero_margin_preserves_full_silence_span",
            threshold_db: -38.0,
            min_silence_ms: 450,
            margin_ms: 0,
            segments: &[(0.2, 100), (0.0, 450), (0.2, 10), (0.0, 450), (0.2, 100)],
        },
    ];

    for case in cases {
        let samples = build(case.segments);
        let policy =
            SilencePolicy::new(case.threshold_db, case.min_silence_ms, case.margin_ms).unwrap();
        let mut detector = Detector::new(policy);
        detector.consume(pcm(0, &samples)).unwrap();
        let result = detector.finish().unwrap();
        let rust_cuts: Vec<(u64, u64)> = result
            .silences()
            .iter()
            .map(|s| (s.span().start().as_u64(), s.span().end().as_u64()))
            .collect();
        let go_cuts = go_baseline_cuts(
            &samples,
            f64::from(case.threshold_db),
            case.min_silence_ms,
            case.margin_ms,
        );
        assert_eq!(
            rust_cuts, go_cuts,
            "differential mismatch in case {}",
            case.name
        );

        if !result.all_silent() {
            let spans: Vec<SampleSpan> = result.silences().iter().map(|s| s.span()).collect();
            let observed = result.observed().unwrap();
            lecturejet_core::EditPlan::from_detected_cuts(observed.end(), &spans)
                .unwrap_or_else(|err| panic!("EditPlan failed in case {}: {err:?}", case.name));
        }
    }
}

#[test]
fn discontinuities_do_not_join_quiet_material() {
    let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
    let mut detector = Detector::new(policy);
    detector.consume(pcm(0, &[0.0; 480])).unwrap();
    detector
        .consume(PcmSpan {
            start: SampleIndex48k::new(480),
            samples: &[0.0; 480],
            discontinuous: true,
        })
        .unwrap();
    assert_eq!(detector.finish().unwrap().silences().len(), 2);
}

#[test]
fn discontinuity_at_same_sample_boundary_does_not_join_quiet_windows() {
    let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
    let mut detector = Detector::new(policy);
    detector
        .consume(PcmSpan {
            start: SampleIndex48k::new(0),
            samples: &[0.0; 480],
            discontinuous: false,
        })
        .unwrap();
    detector
        .consume(PcmSpan {
            start: SampleIndex48k::new(480),
            samples: &[0.0; 480],
            discontinuous: true,
        })
        .unwrap();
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
