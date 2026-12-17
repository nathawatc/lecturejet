use crate::*;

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
    for size in [1, 137, 479, 480, 481, 1024, 8192] {
        assert_eq!(scan(&pcm, size).unwrap(), reference);
    }
}

#[test]
fn alternating_windows_are_independent_of_irregular_partitions() {
    let policy = SilencePolicy::new(-38.0, 10, 0).unwrap();
    let mut pcm = Vec::new();
    let mut expected = Vec::new();
    for window in 0..64 {
        let start = window * 480;
        if window % 2 == 0 {
            expected.push(start..start + 480);
        }
        // A single peak above threshold does not necessarily make the RMS loud.
        pcm.push(if window % 2 == 0 { 0.25 } else { 0.30 });
        pcm.extend((1..480).map(|i| (i % 7) as f32 * 0.0001));
    }
    for seed in 1..=32_u32 {
        let mut state = seed;
        let mut d = Detector::new(policy);
        let mut remaining = pcm.as_slice();
        while !remaining.is_empty() {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let size = 1 + state as usize % 1500;
            let (part, rest) = remaining.split_at(size.min(remaining.len()));
            d.consume(part).unwrap();
            remaining = rest;
        }
        assert_eq!(d.finish().unwrap().cuts(), expected, "seed {seed}");
    }
}

#[test]
fn checked_policy_and_defaults() {
    let p = SilencePolicy::default();
    assert_eq!(p, SilencePolicy::new(-38.0, 450, 150).unwrap());
    assert_eq!(
        (p.min_silence_samples(), p.margin_samples()),
        (21_600, 7200)
    );
    for db in [f32::NAN, f32::INFINITY, -121.0, 1.0] {
        assert!(SilencePolicy::new(db, 450, 150).is_none());
    }
    assert!(SilencePolicy::new(-38.0, u64::MAX, 0).is_none());
    assert!(SilencePolicy::new(-38.0, 1, u64::MAX).is_none());
}

#[test]
fn equality_is_speech_and_minimum_is_inclusive() {
    for (length, removed) in [(21_599, 0), (21_600, 7200)] {
        let mut d = Detector::new(SilencePolicy::new(0.0, 450, 150).unwrap());
        d.consume(&[1.0; 480]).unwrap();
        d.consume(&vec![0.0; length]).unwrap();
        assert_eq!(d.finish().unwrap().removed(), removed);
    }
}

#[test]
fn margins_must_leave_positive_length() {
    for (length, removed) in [(4800, 0), (12_000, 0), (14_400, 0), (14_401, 1)] {
        let mut d = Detector::new(SilencePolicy::new(-38.0, 100, 150).unwrap());
        d.consume(&[0.2; 480]).unwrap();
        d.consume(&vec![0.0; length]).unwrap();
        assert_eq!(d.finish().unwrap().removed(), removed);
    }
}

#[test]
fn short_speech_between_silences_survives() {
    for speech_ms in [10, 50, 100, 290] {
        let mut pcm = vec![0.0; 48_000 + speech_ms * 48];
        pcm[24_000..24_000 + speech_ms * 48].fill(0.2);
        let a = scan(&pcm, 137).unwrap();
        let second = 24_000 + speech_ms as u64 * 48;
        assert_eq!(a.cuts(), &[7200..16_800, second + 7200..second + 16_800]);
        assert_eq!(a.plan().kept_samples(), a.samples() - a.removed());
    }
}

#[test]
fn no_speech_or_no_quiet_keeps_everything_even_across_gaps() {
    for x in [0.0, 1.0] {
        assert_eq!(scan(&[x; 24_000], 1024).unwrap().removed(), 0);
        let mut d = Detector::default();
        d.consume(&[x; 24_000]).unwrap();
        d.discontinuity(26_000).unwrap();
        d.consume(&[x; 24_000]).unwrap();
        let a = d.finish().unwrap();
        assert!(a.cuts().is_empty());
        assert_eq!(a.plan().kept_samples(), 50_000);
    }
}

#[test]
fn discontinuity_flushes_partial_window_without_cutting_gap() {
    let mut d = Detector::new(SilencePolicy::new(-38.0, 10, 0).unwrap());
    d.consume(&[0.0; 501]).unwrap();
    d.discontinuity(1000).unwrap();
    d.consume(&[0.0; 480]).unwrap();
    d.consume(&[1.0]).unwrap();
    let a = d.finish().unwrap();
    assert_eq!((a.samples(), a.extent(), a.removed()), (982, 1481, 981));
    assert_eq!(a.cuts(), &[0..501, 1000..1480]);
    assert_eq!(a.plan().intervals()[0].source(), span(501, 1000));
    assert_eq!(a.plan().kept_samples(), 500);
}

#[test]
fn quiet_runs_do_not_bridge_even_contiguous_resets() {
    for next in [300, 10_000] {
        let mut d = Detector::new(SilencePolicy::new(-38.0, 10, 0).unwrap());
        d.consume(&[0.0; 300]).unwrap();
        d.discontinuity(next).unwrap();
        d.consume(&[0.0; 300]).unwrap();
        d.discontinuity(next + 300).unwrap();
        d.consume(&[1.0]).unwrap();
        assert!(d.finish().unwrap().cuts().is_empty());
    }
}

#[test]
fn invalid_input_and_seven_day_boundary() {
    assert_eq!(scan(&[], 1), Err(AnalysisError::Empty));
    for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(scan(&[x], 1), Err(AnalysisError::NonFinite));
    }
    let mut d = Detector::default();
    d.discontinuity(1).unwrap();
    assert_eq!(d.finish(), Err(AnalysisError::Empty));
    let mut d = Detector::default();
    d.consume(&[1.0]).unwrap();
    assert_eq!(d.discontinuity(0), Err(AnalysisError::Backwards));
    assert_eq!(d.discontinuity(u64::MAX), Err(AnalysisError::Extent));
    d.discontinuity(MAX_SOURCE_SAMPLES - 1).unwrap();
    d.consume(&[0.0]).unwrap();
    assert_eq!(d.consume(&[0.0]), Err(AnalysisError::Extent));
    let a = d.finish().unwrap();
    assert_eq!((a.samples(), a.extent()), (2, MAX_SOURCE_SAMPLES));
}

fn index(n: u64) -> SampleIndex48k {
    SampleIndex48k::new(n).unwrap()
}
fn span(a: u64, b: u64) -> SampleSpan {
    SampleSpan::new(index(a), index(b)).unwrap()
}

#[test]
fn invalid_and_fully_trimmed_plans() {
    assert!(SampleSpan::new(index(1), index(1)).is_none());
    assert!(SampleSpan::new(index(2), index(1)).is_none());
    assert_eq!(
        EditPlan::from_detected_cuts(index(0), &[]),
        Err(PlanError::EmptyExtent)
    );
    let plan = |cuts: &[SampleSpan]| EditPlan::from_detected_cuts(index(10), cuts);
    assert_eq!(plan(&[span(1, 11)]), Err(PlanError::OutsideExtent));
    for second in [span(5, 8), span(0, 1)] {
        assert_eq!(plan(&[span(2, 6), second]), Err(PlanError::OverlappingCut));
    }
    assert_eq!(plan(&[span(0, 5), span(5, 10)]), plan(&[]));
}

#[test]
fn exhaustive_complements_and_prefixes() {
    // Every removal pattern over ten samples, including adjacent candidates.
    for mask in 0..1024_u32 {
        let cuts: Vec<_> = (0..10)
            .filter(|&i| mask & (1 << i) != 0)
            .map(|i| span(i, i + 1))
            .collect();
        let plan = EditPlan::from_detected_cuts(index(10), &cuts).unwrap();
        assert!(
            plan.cuts()
                .windows(2)
                .all(|pair| pair[0].end < pair[1].start)
        );
        let mut output = 0;
        for i in 0..10 {
            let keep = mask == 1023 || mask & (1 << i) == 0;
            assert_eq!(plan.source_to_output(index(i)), Some(index(output)));
            assert_eq!(plan.cuts().iter().any(|cut| cut.contains(&i)), !keep);
            let interval = plan
                .intervals()
                .iter()
                .find(|k| k.source().start() <= index(i) && index(i) < k.source().end());
            assert_eq!(interval.is_some(), keep);
            if let Some(k) = interval {
                assert_eq!(
                    k.output_start().as_u64() + (i - k.source().start().as_u64()),
                    output
                );
                output += 1;
            }
        }
        assert_eq!(plan.kept_samples(), output);
        assert_eq!(plan.source_to_output(index(10)), Some(index(output)));
        assert_eq!(plan.source_to_output(index(11)), None);
    }
}

#[test]
fn shared_clock_preserves_offsets_and_floors_only_once() {
    let p =
        EditPlan::from_detected_cuts(index(100), &[span(0, 1), span(2, 3), span(90, 100)]).unwrap();
    let clock = TimeBase::new(1, 90_000).unwrap();
    // One sample is 1.875 ticks. Two removed samples shift by 3.75 ticks.
    for (relative, mapped) in [(-15, -15), (1, 0), (4, 1), (15, 11), (180, 165), (210, 187)] {
        for origin in [-500, 100] {
            assert_eq!(
                p.map_presentation(origin + relative, origin, clock),
                Some(origin + mapped)
            );
        }
    }
    assert_eq!(
        p.map_presentation(i64::MIN, i64::MAX, clock),
        Some(i64::MIN)
    );
    assert_eq!(
        p.map_presentation(i64::MAX, i64::MIN, clock),
        Some(i64::MAX - 23)
    );
}

#[test]
fn cut_budget_is_checked_during_detection_and_planning() {
    let mut d = Detector::new(SilencePolicy::new(-38.0, 1, 0).unwrap());
    d.consume(&[1.0; 480]).unwrap();
    for i in 1..=EditPlan::MAX_CUTS {
        d.consume(&[0.0; 48]).unwrap();
        d.discontinuity(480 + i as u64 * 49).unwrap();
    }
    d.consume(&[0.0; 48]).unwrap();
    assert_eq!(d.finish(), Err(AnalysisError::Cuts));
    let cuts: Vec<_> = (0..=EditPlan::MAX_CUTS as u64)
        .map(|n| span(2 * n, 2 * n + 1))
        .collect();
    let end = index(MAX_SOURCE_SAMPLES);
    assert_eq!(
        EditPlan::from_detected_cuts(end, &cuts),
        Err(PlanError::TooManyCuts)
    );
    let p = EditPlan::from_detected_cuts(end, &cuts[..EditPlan::MAX_CUTS]).unwrap();
    assert_eq!(
        p.source_to_output(end),
        Some(index(MAX_SOURCE_SAMPLES - 100_000))
    );
}
