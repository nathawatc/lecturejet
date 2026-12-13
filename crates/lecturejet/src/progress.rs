use std::time::{Duration, Instant};

use lecturejet_app::ProgressSink;
use lecturejet_cli::{AnalysisReport, OutputFormat, ProgressMode};
use lecturejet_ui::{Progress, ProgressMode as UiProgressMode};

pub(crate) struct WorkflowProgress<'a> {
    progress: &'a mut Progress,
    analyze_total: Option<u64>,
    render_total: Option<u64>,
    render_stage: &'static str,
    render_workflow: bool,
    cut_ends: Vec<u64>,
    stage_start: Instant,
    last_update: Instant,
    last_media_secs: f64,
    smoothed_speed: f64,
}

impl<'a> WorkflowProgress<'a> {
    pub(crate) fn new(progress: &'a mut Progress, render_workflow: bool) -> Self {
        let now = Instant::now();
        Self {
            progress,
            analyze_total: None,
            render_total: None,
            render_stage: "render",
            render_workflow,
            cut_ends: Vec::new(),
            stage_start: now,
            last_update: now,
            last_media_secs: 0.0,
            smoothed_speed: 0.0,
        }
    }

    pub(crate) fn start_render_stage(
        &mut self,
        stage: &'static str,
        total_samples: u64,
        cut_ends: Vec<u64>,
    ) {
        let now = Instant::now();
        self.render_stage = stage;
        self.render_total = (total_samples > 0).then_some(total_samples);
        self.cut_ends = cut_ends;
        self.stage_start = now;
        self.last_update = now;
        self.last_media_secs = 0.0;
        self.smoothed_speed = 0.0;
    }

    fn update_speed(&mut self, media_secs: f64) -> (f64, Duration) {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.stage_start);
        if media_secs > self.last_media_secs {
            let dt = now
                .saturating_duration_since(self.last_update)
                .as_secs_f64();
            let d_media = media_secs - self.last_media_secs;
            if dt >= 0.05 && d_media > 0.0 {
                let instant = d_media / dt;
                self.smoothed_speed = if self.smoothed_speed <= 0.0 {
                    instant
                } else {
                    0.15 * instant + 0.85 * self.smoothed_speed
                };
                self.last_media_secs = media_secs;
                self.last_update = now;
            }
        }
        let speed = if self.smoothed_speed > 0.0 {
            self.smoothed_speed
        } else if elapsed.as_secs_f64() > 0.1 && media_secs > 0.0 {
            media_secs / elapsed.as_secs_f64()
        } else {
            0.0
        };
        (speed, elapsed)
    }
}

impl ProgressSink for WorkflowProgress<'_> {
    fn discovery_duration(&mut self, total_samples: Option<u64>) {
        let now = Instant::now();
        self.analyze_total = total_samples.filter(|total| *total > 0);
        self.stage_start = now;
        self.last_update = now;
        self.last_media_secs = 0.0;
        self.smoothed_speed = 0.0;
        self.progress.phase("analyze");
    }

    fn audio_samples(&mut self, decoded_samples: u64) {
        let osc = self.analyze_total.map(|total| {
            let ratio = (decoded_samples as f64 / total as f64).clamp(0.0, 1.0);
            if self.render_workflow {
                (ratio * 20.0) as u8
            } else {
                (ratio * 99.0) as u8
            }
        });
        let media_secs = decoded_samples as f64 / lecturejet_core::SAMPLE_RATE as f64;
        let (speed, elapsed) = self.update_speed(media_secs);
        let detail = format!("{speed:.1}x speed • {}", format_hms(elapsed.as_secs()));
        self.progress.dashboard_with_osc(
            "analyze",
            decoded_samples,
            self.analyze_total,
            &detail,
            osc,
        );
    }

    fn render_progress(&mut self, source_samples: u64, _kept_samples: u64, _video_frames: u64) {
        let osc = self.render_total.map(|total| {
            let ratio = (source_samples as f64 / total as f64).clamp(0.0, 1.0);
            (20.0 + ratio * 79.0).min(99.0) as u8
        });
        let media_secs = source_samples as f64 / lecturejet_core::SAMPLE_RATE as f64;
        let (speed, elapsed) = self.update_speed(media_secs);
        let eta = match self.render_total {
            Some(total) if speed > 0.05 && total > source_samples => {
                let rem_media =
                    (total - source_samples) as f64 / lecturejet_core::SAMPLE_RATE as f64;
                format_hms((rem_media / speed).round() as u64)
            }
            _ => "--:--:--".to_owned(),
        };
        let total_cuts = self.cut_ends.len();
        let cuts_detail = if total_cuts > 0 {
            let passed = self.cut_ends.partition_point(|&end| end <= source_samples);
            format!("{passed}/{total_cuts} cuts")
        } else {
            "0 cuts".to_owned()
        };
        let detail = format!(
            "{speed:.1}x speed • {} / ETA {eta} • {cuts_detail}",
            format_hms(elapsed.as_secs())
        );
        self.progress.dashboard_with_osc(
            self.render_stage,
            source_samples,
            self.render_total,
            &detail,
            osc,
        );
    }
}

fn format_hms(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

fn format_samples_hms_ms(samples: u64) -> String {
    let total_ms = (samples as u128 * 1_000 / lecturejet_core::SAMPLE_RATE as u128) as u64;
    let ms = total_ms % 1_000;
    let total_secs = total_ms / 1_000;
    let seconds = total_secs % 60;
    let total_mins = total_secs / 60;
    let minutes = total_mins % 60;
    let hours = total_mins / 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{ms:03}")
}

pub(crate) fn print_analysis_summary(report: &AnalysisReport) {
    let total = report.observed_samples as f64;
    let (kept_pct, removed_pct) = if total > 0.0 {
        (
            report.kept_samples as f64 * 100.0 / total,
            report.removed_samples as f64 * 100.0 / total,
        )
    } else {
        (0.0, 0.0)
    };
    let original_str = format_samples_hms_ms(report.observed_samples);
    let kept_str = format!(
        "{} ({kept_pct:.2}%)",
        format_samples_hms_ms(report.kept_samples)
    );
    let removed_str = format!(
        "{} ({removed_pct:.2}%)",
        format_samples_hms_ms(report.removed_samples)
    );
    let cuts_str = if report.all_silent {
        format!("{} (all silent; kept original)", report.cuts)
    } else {
        report.cuts.to_string()
    };
    println!();
    println!("┌─ Silence Cut Analysis ──────────────────────────────────┐");
    println!("│  {:<55}│", format!("Original:  {original_str}"));
    println!("│  {:<55}│", format!("Kept:      {kept_str}"));
    println!("│  {:<55}│", format!("Removed:   {removed_str}"));
    println!("│  {:<55}│", format!("Cuts:      {cuts_str}"));
    println!("└─────────────────────────────────────────────────────────┘");
    println!();
}

pub(crate) fn ui_progress_mode(progress: ProgressMode, format: OutputFormat) -> UiProgressMode {
    if format == OutputFormat::Json && progress == ProgressMode::Auto {
        return UiProgressMode::Off;
    }
    match progress {
        ProgressMode::Auto => UiProgressMode::Auto,
        ProgressMode::Plain => UiProgressMode::Plain,
        ProgressMode::Off => UiProgressMode::Off,
    }
}
