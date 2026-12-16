use crate::cli::Progress;
use indicatif::ProgressBar;
use lecturejet_core::SAMPLE_RATE;
use std::{
    fmt::Write as _,
    io::{self, IsTerminal, Write as _},
    time::{Duration, Instant},
};

enum Target {
    Live(ProgressBar),
    Plain,
    Off,
}

pub struct Display {
    target: Target,
    rendering: bool,
    started: Instant,
    last_draw: Option<Instant>,
}

impl Display {
    pub fn new(mode: Progress, json: bool) -> Self {
        let target = match mode {
            _ if json => Target::Off,
            Progress::Auto if io::stderr().is_terminal() => {
                Target::Live(ProgressBar::new_spinner())
            }
            Progress::Plain => Target::Plain,
            Progress::Auto | Progress::Off => Target::Off,
        };
        Self {
            target,
            rendering: false,
            started: Instant::now(),
            last_draw: None,
        }
    }

    pub fn update(&mut self, rendering: bool, samples: u64, total: Option<u64>, cuts: usize) {
        let interval = match self.target {
            Target::Off => return,
            Target::Live(_) => Duration::from_millis(100),
            Target::Plain => Duration::from_secs(1),
        };
        let now = Instant::now();
        // The source clock restarts for render, but the draw budget spans both phases.
        if rendering != self.rendering {
            self.rendering = rendering;
            self.started = now;
        }
        if self
            .last_draw
            .is_some_and(|last| now.duration_since(last) < interval)
        {
            return;
        }
        self.last_draw = Some(now);

        let phase = if rendering { "render" } else { "analyze" };
        let seconds = samples as f64 / SAMPLE_RATE as f64;
        let mut line = format!("{phase} {seconds:.1}s");
        let total = total.filter(|&end| end > 0 && samples <= end);
        if let Some(end) = total {
            let percent = u128::from(samples) * 100 / u128::from(end);
            let _ = write!(line, "/{:.1}s {percent}%", end as f64 / SAMPLE_RATE as f64);
        }
        let elapsed = now.duration_since(self.started).as_secs_f64();
        if samples > 0 && elapsed > 0.0 {
            let _ = write!(line, " {:.1}x", seconds / elapsed);
            if let Some(end) = total {
                let remaining = (end - samples) as f64 * elapsed / samples as f64;
                let _ = write!(line, " ETA {remaining:.0}s");
            }
        }
        let _ = write!(line, " cuts={cuts}");
        match &self.target {
            Target::Live(bar) => bar.set_message(line),
            Target::Plain => {
                let _ = writeln!(io::stderr().lock(), "{line}");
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

impl Drop for Display {
    fn drop(&mut self) {
        self.finish();
    }
}
