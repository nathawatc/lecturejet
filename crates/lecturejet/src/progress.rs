use crate::cli::Progress;
use dialoguer::console::{Term, style};
use indicatif::{FormattedDuration, ProgressBar, ProgressState, ProgressStyle};
use lecturejet_core::{Analysis, SAMPLE_RATE};
use lecturejet_media::{RenderProgress, ResolvedProfile};
use std::{
    fmt::Write as _,
    io::{self, IsTerminal, Write as _},
    time::{Duration, Instant},
};

fn live_style(determinate: bool) -> ProgressStyle {
    let template = if !determinate {
        "lecturejet: {prefix:.bold} {spinner:.cyan}\n{msg}"
    } else if Term::stderr().size().1 >= 120 {
        "lecturejet: {prefix:.bold} [{wide_bar:.cyan/blue}] {pct:>5}% ({msg})"
    } else {
        "lecturejet: {prefix:.bold} [{wide_bar:.cyan/blue}] {pct:>5}%\n{msg}"
    };
    ProgressStyle::with_template(template)
        .expect("valid progress template")
        .with_key(
            "pct",
            |state: &ProgressState, out: &mut dyn std::fmt::Write| {
                let _ = write!(out, "{:.1}", state.fraction() * 100.0);
            },
        )
        .progress_chars("━╸─")
        .tick_chars("⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ")
}

fn media_time(samples: u64) -> FormattedDuration {
    FormattedDuration(Duration::from_secs(samples / SAMPLE_RATE))
}

pub fn analysis_summary(analysis: &Analysis) -> String {
    let original = analysis.samples();
    let removed = analysis.removed();
    let kept = original - removed;
    let time = |n| {
        format!(
            "{}.{:03}",
            media_time(n),
            n % SAMPLE_RATE * 1000 / SAMPLE_RATE
        )
    };
    let percent = |n| n as f64 * 100.0 / original as f64;
    let portion = |n| format!("{} ({:.2}%)", time(n), percent(n));
    format!(
        "\n┌─ {} ────────────────────┐\n\
         │  Original:  {:<30}│\n\
         │  Kept:      {:<30}│\n\
         │  Removed:   {:<30}│\n\
         │  Cuts:      {:<30}│\n\
         └───────────────────────────────────────────┘\n",
        style("Silence Cut Analysis").bold().cyan(),
        time(original),
        portion(kept),
        portion(removed),
        analysis.cuts().len()
    )
}

fn codec(encoder: &'static str) -> &'static str {
    match encoder {
        "hevc_vaapi" => "hevc",
        "h264_vaapi" => "h264",
        "libx264" => "h264 sw",
        "libvpx" => "vp8",
        "libvpx-vp9" => "vp9",
        other => other,
    }
}

enum Target {
    Live(ProgressBar),
    Plain,
    Off,
}

pub struct Display {
    target: Target,
    terminal_text: bool,
    started: Instant,
    last_draw: Option<Instant>,
}

impl Display {
    pub fn new(mode: Progress, json: bool, terminal_text: bool) -> Self {
        let target = match mode {
            _ if json => Target::Off,
            Progress::Auto if io::stderr().is_terminal() => {
                Target::Live(ProgressBar::new_spinner().with_style(live_style(false)))
            }
            Progress::Plain => Target::Plain,
            Progress::Auto | Progress::Off => Target::Off,
        };
        Self {
            target,
            terminal_text,
            started: Instant::now(),
            last_draw: None,
        }
    }

    pub fn analyze(&mut self, samples: u64, estimate: Option<u64>, cuts: usize) {
        // Preserve the plain progress protocol; only live bars use advisory durations.
        let total = estimate.filter(|_| matches!(self.target, Target::Live(_)));
        self.update(samples, total, cuts, None);
    }

    fn update(
        &mut self,
        samples: u64,
        total: Option<u64>,
        cuts: usize,
        render: Option<(&Analysis, &ResolvedProfile)>,
    ) {
        let interval = match self.target {
            Target::Off => return,
            Target::Live(_) => Duration::from_millis(100),
            Target::Plain => Duration::from_secs(1),
        };
        let now = Instant::now();
        if self
            .last_draw
            .is_some_and(|last| now.duration_since(last) < interval)
        {
            return;
        }
        self.last_draw = Some(now);
        let phase = if render.is_some() {
            "render"
        } else {
            "analyze"
        };
        let seconds = samples as f64 / SAMPLE_RATE as f64;
        let total = total.filter(|&end| end > 0 && samples <= end);
        let elapsed = now.duration_since(self.started);
        let rate = (samples > 0 && !elapsed.is_zero()).then_some(seconds / elapsed.as_secs_f64());
        let eta = total
            .zip(rate)
            .map(|(end, rate)| (end - samples) as f64 / SAMPLE_RATE as f64 / rate);
        match &self.target {
            Target::Live(bar) => {
                let mut line = format!("{} media", media_time(samples));
                if let Some(rate) = rate {
                    let _ = write!(line, " • {rate:.1}x speed");
                }
                let separator = if Term::stderr().size().1 < 75 {
                    "\n"
                } else {
                    " • "
                };
                let _ = write!(line, "{separator}{} / ETA ", FormattedDuration(elapsed));
                if let Some(eta) = eta {
                    let _ = write!(
                        line,
                        "{}",
                        FormattedDuration(Duration::from_secs(eta.ceil() as u64))
                    );
                } else {
                    line.push_str("--");
                }
                let prefix = if let Some((analysis, profile)) = render {
                    let completed = analysis.cuts().partition_point(|cut| cut.end <= samples);
                    let _ = write!(line, " • {completed}/{cuts} cuts");
                    format!("render ({})", codec(profile.video))
                } else {
                    let _ = write!(line, " • {cuts} cuts");
                    phase.to_owned()
                };
                draw_live(bar, prefix, line, samples, total);
            }
            Target::Plain => {
                let mut line = format!("{phase} {seconds:.1}s");
                if let Some(end) = total {
                    let percent = u128::from(samples) * 100 / u128::from(end);
                    let _ = write!(line, "/{:.1}s {percent}%", end as f64 / SAMPLE_RATE as f64);
                }
                if let Some(rate) = rate {
                    let _ = write!(line, " {rate:.1}x");
                }
                if let Some(eta) = eta {
                    let _ = write!(line, " ETA {eta:.0}s");
                }
                let _ = writeln!(io::stderr().lock(), "{line} cuts={cuts}");
            }
            Target::Off => unreachable!(),
        }
    }

    pub fn finish(&mut self) {
        if let Target::Live(bar) = &self.target {
            bar.finish_and_clear();
        }
        self.target = Target::Off;
    }
}

impl RenderProgress for &mut Display {
    fn analyzing(&mut self, samples: u64, estimate: Option<u64>, cuts: usize) {
        self.analyze(samples, estimate, cuts);
    }

    fn analyzed(&mut self, analysis: &Analysis) {
        if let Target::Live(bar) = &mut self.target {
            bar.finish_and_clear();
            *bar = ProgressBar::new_spinner().with_style(live_style(false));
        }
        if self.terminal_text {
            eprintln!("{}", analysis_summary(analysis));
        }
        // The phase clock restarts, but the draw budget spans both phases.
        self.started = Instant::now();
    }

    fn rendering(&mut self, samples: u64, analysis: &Analysis, profile: &ResolvedProfile) {
        self.update(
            samples,
            Some(analysis.extent()),
            analysis.cuts().len(),
            Some((analysis, profile)),
        );
    }
}

fn draw_live(bar: &ProgressBar, phase: String, line: String, samples: u64, total: Option<u64>) {
    // Builder setters share the bar without triggering intermediate redraws.
    let bar = bar
        .clone()
        .with_prefix(phase)
        .with_message(line)
        .with_position(samples);
    if bar.length() == total {
        bar.tick();
    } else {
        bar.set_style(live_style(total.is_some()));
        match total {
            Some(end) => bar.set_length(end),
            None => bar.unset_length(),
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.finish();
    }
}

#[test]
fn live_progress_falls_back_when_audio_outlasts_the_estimate() {
    let bar = ProgressBar::hidden();
    let mut display = Display {
        target: Target::Live(bar.clone()),
        terminal_text: false,
        started: Instant::now() - Duration::from_secs(1),
        last_draw: None,
    };
    let end = 90 * SAMPLE_RATE;
    display.analyze(end / 2, Some(end), 3);
    assert_eq!(bar.length(), Some(end));
    assert_eq!(bar.position(), end / 2);
    assert!(bar.message().contains("x speed"));
    display.last_draw = None;
    display.analyze(end + 1, Some(end), 4);
    assert_eq!(bar.length(), None);
    assert!(bar.message().contains("ETA --"));
}

#[test]
fn summary_and_render_use_observed_audio_and_completed_cuts() {
    let mut detector = lecturejet_core::Detector::default();
    for value in [0.5, 0.0, 0.5] {
        detector
            .consume(&vec![value; SAMPLE_RATE as usize])
            .unwrap();
    }
    let analysis = detector.finish().unwrap();
    let summary = analysis_summary(&analysis);
    assert!(summary.contains("00:00:02.300 (76.67%)"));
    assert!(summary.contains("00:00:00.700 (23.33%)"));
    let profile = ResolvedProfile {
        format: "mp4",
        video: "libx264",
        audio: "aac",
        device: None,
        tag: None,
    };
    let bar = ProgressBar::hidden();
    let mut display = Display {
        target: Target::Live(bar.clone()),
        terminal_text: false,
        started: Instant::now(),
        last_draw: None,
    };
    let end = analysis.cuts()[0].end;
    for (position, expected) in [(end - 1, "0/1 cuts"), (end, "1/1 cuts")] {
        display.last_draw = None;
        (&mut display).rendering(position, &analysis, &profile);
        assert_eq!(bar.prefix(), "render (h264 sw)");
        assert!(bar.message().ends_with(expected));
    }
}
