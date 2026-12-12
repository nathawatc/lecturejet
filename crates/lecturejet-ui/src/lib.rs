#![doc = "Terminal interaction and bounded progress presentation ownership."]

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::event::Event;
use lecturejet_core::OutputTime;

pub fn is_input_event(event: &Event) -> bool {
    matches!(event, Event::Key(_))
}

pub fn progress_origin() -> OutputTime {
    OutputTime::from_nanos(0)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressMode {
    Auto,
    Plain,
    Off,
}

pub fn terminals_usable() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

#[derive(Debug)]
pub struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    pub fn enter() -> io::Result<Self> {
        if !terminals_usable() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "stdin and stderr must be terminals",
            ));
        }
        let mut stderr = io::stderr().lock();
        crossterm::execute!(stderr, crossterm::cursor::Hide).map_err(io::Error::other)?;
        Ok(Self { active: true })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let mut stderr = io::stderr().lock();
            let _ = crossterm::execute!(stderr, crossterm::cursor::Show);
            let _ = stderr.flush();
        }
    }
}

/// A deliberately sparse progress presenter. It never writes more often than 10 Hz,
/// and failures in stderr are ignored so media completion is unaffected.
#[derive(Debug)]
pub struct Progress {
    mode: ProgressMode,
    last: Instant,
    phase: Option<&'static str>,
    last_message: String,
}

impl Progress {
    pub fn new(mode: ProgressMode) -> Self {
        Self {
            mode,
            last: Instant::now() - Duration::from_secs(1),
            phase: None,
            last_message: String::new(),
        }
    }

    pub fn phase(&mut self, phase: &'static str) {
        self.phase = Some(phase);
        self.emit(phase.to_owned());
    }

    pub fn snapshot(&mut self, message: impl Into<String>) {
        self.emit(message.into());
    }

    /// Renders a bounded dashboard snapshot. Counters are caller-owned so the UI
    /// never retains per-frame state or grows with the media duration.
    pub fn dashboard(
        &mut self,
        stage: &'static str,
        completed: u64,
        total: Option<u64>,
        detail: &str,
    ) {
        let progress = total
            .filter(|total| *total > 0)
            .map(|total| format!(" {:.1}%", (completed as f64 * 100.0) / total as f64))
            .unwrap_or_default();
        self.emit(format!("{stage}:{progress} {completed} {detail}"));
    }

    fn emit(&mut self, message: String) {
        if self.mode == ProgressMode::Off || self.last.elapsed() < Duration::from_millis(100) {
            return;
        }
        if message == self.last_message && self.phase.is_none() {
            return;
        }
        self.last = Instant::now();
        self.last_message = message.clone();
        let mut stderr = io::stderr().lock();
        match self.mode {
            ProgressMode::Plain => {
                let _ = writeln!(stderr, "lecturejet: {message}");
            }
            ProgressMode::Auto if terminals_usable() => {
                let _ = write!(stderr, "\rlecturejet: {message}   ");
                let _ = stderr.flush();
            }
            ProgressMode::Auto => {
                let _ = writeln!(stderr, "lecturejet: {message}");
            }
            ProgressMode::Off => {}
        }
        self.phase = None;
    }
}

pub fn prompt_line(prompt: &str, default: Option<&str>) -> io::Result<String> {
    let mut stderr = io::stderr().lock();
    match default {
        Some(value) => write!(stderr, "{prompt} [{value}] ")?,
        None => write!(stderr, "{prompt} ")?,
    }
    stderr.flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let value = line.trim();
    Ok(if value.is_empty() {
        default.unwrap_or("").to_owned()
    } else {
        value.to_owned()
    })
}

pub fn confirm(prompt: &str, default: bool) -> io::Result<bool> {
    let hint = if default { "Y/n" } else { "y/N" };
    let answer = prompt_line(&format!("{prompt} ({hint})"), None)?;
    if answer.is_empty() {
        return Ok(default);
    }
    Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
}
