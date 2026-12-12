#![doc = "Terminal interaction and bounded progress presentation ownership."]

use std::io::{self, IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Color, ResetColor, SetAttribute, SetForegroundColor};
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

pub fn stderr_is_terminal() -> bool {
    io::stderr().is_terminal()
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

const BAR_WIDTH: usize = 24;

/// A deliberately sparse progress presenter. It never writes more often than 10 Hz
/// within a stage, emits OSC 9;4 terminal progress sequences on TTY stderr, and
/// ignores stderr write failures so media completion is unaffected.
#[derive(Debug)]
pub struct Progress {
    mode: ProgressMode,
    last: Instant,
    last_stage: Option<&'static str>,
    last_message: String,
    last_osc: Option<(u8, u8)>,
    tty_line_active: bool,
    finished: bool,
}

impl Progress {
    pub fn new(mode: ProgressMode) -> Self {
        Self {
            mode,
            last: Instant::now() - Duration::from_secs(1),
            last_stage: None,
            last_message: String::new(),
            last_osc: None,
            tty_line_active: false,
            finished: false,
        }
    }

    pub fn phase(&mut self, phase: &'static str) {
        if self.mode == ProgressMode::Off || self.finished {
            return;
        }
        self.last_stage = Some(phase);
        self.emit_with_osc(format!("{phase}..."), Some((3, 0)), true);
    }

    pub fn snapshot(&mut self, message: impl Into<String>) {
        if self.mode == ProgressMode::Off || self.finished {
            return;
        }
        self.emit_with_osc(message.into(), None, false);
    }

    /// Renders a bounded dashboard snapshot with optional overall OSC 9;4 percentage.
    /// Counters are caller-owned so the UI never retains per-frame state or grows
    /// with the media duration.
    pub fn dashboard(
        &mut self,
        stage: &'static str,
        completed: u64,
        total: Option<u64>,
        detail: &str,
    ) {
        self.dashboard_with_osc(stage, completed, total, detail, None);
    }

    /// Renders a bounded dashboard snapshot, allowing the caller to supply an overall
    /// workflow OSC 9;4 percentage (`0..=99`) distinct from the per-stage percentage.
    pub fn dashboard_with_osc(
        &mut self,
        stage: &'static str,
        completed: u64,
        total: Option<u64>,
        detail: &str,
        osc_override: Option<u8>,
    ) {
        if self.mode == ProgressMode::Off || self.finished {
            return;
        }
        let (line, osc) = match total.filter(|total| *total > 0) {
            Some(total) => {
                let ratio = (completed as f64 / total as f64).clamp(0.0, 0.999);
                let pct = ratio * 100.0;
                let osc_pct = osc_override.unwrap_or(pct as u8).min(99);
                let bar = render_bar(ratio);
                let line = if detail.is_empty() {
                    format!("{stage} [{bar}] {pct:5.1}%")
                } else {
                    format!("{stage} [{bar}] {pct:5.1}% ({detail})")
                };
                (line, Some((1, osc_pct)))
            }
            None => {
                let line = if detail.is_empty() {
                    format!("{stage}...")
                } else {
                    format!("{stage}... ({detail})")
                };
                (line, Some((3, 0)))
            }
        };
        let stage_changed = self.last_stage != Some(stage);
        self.last_stage = Some(stage);
        self.emit_with_osc(line, osc, stage_changed);
    }

    /// Clears the current TTY progress line without ending the session or resetting OSC 9;4,
    /// allowing stdout summaries or stderr notices to print cleanly between stages.
    pub fn clear_line(&mut self) {
        if self.use_tty() && self.tty_line_active {
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
            self.tty_line_active = false;
        }
    }

    /// Clears the active progress line and resets OSC 9;4 progress on success.
    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.mode == ProgressMode::Off {
            return;
        }
        if self.use_tty() {
            let mut stderr = io::stderr().lock();
            if self.tty_line_active {
                let _ = write!(stderr, "\r\x1b[2K");
                self.tty_line_active = false;
            }
            if self.last_osc.is_some() {
                let _ = write!(stderr, "\x1b]9;4;0;0\x1b\\");
                self.last_osc = None;
            }
            let _ = stderr.flush();
        }
    }

    /// Clears the active progress line and signals an OSC 9;4 error state so any
    /// subsequent error message prints cleanly on its own line.
    pub fn fail(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.mode == ProgressMode::Off {
            return;
        }
        if self.use_tty() {
            let mut stderr = io::stderr().lock();
            if self.tty_line_active {
                let _ = write!(stderr, "\r\x1b[2K");
                self.tty_line_active = false;
            }
            let _ = write!(stderr, "\x1b]9;4;2;0\x1b\\");
            self.last_osc = Some((2, 0));
            let _ = stderr.flush();
        }
    }

    fn use_tty(&self) -> bool {
        self.mode == ProgressMode::Auto && stderr_is_terminal()
    }

    fn emit_with_osc(&mut self, message: String, osc: Option<(u8, u8)>, force: bool) {
        if !force && self.last.elapsed() < Duration::from_millis(100) {
            return;
        }
        if !force && message == self.last_message && osc == self.last_osc {
            return;
        }
        self.last = Instant::now();
        self.last_message = message.clone();
        let mut stderr = io::stderr().lock();
        if self.use_tty() {
            if let Some((state, value)) = osc
                && self.last_osc != Some((state, value))
            {
                let _ = write!(stderr, "\x1b]9;4;{state};{value}\x1b\\");
                self.last_osc = Some((state, value));
            }
            let _ = write!(stderr, "\r\x1b[2Klecturejet: {message}");
            self.tty_line_active = true;
            let _ = stderr.flush();
        } else {
            let _ = writeln!(stderr, "lecturejet: {message}");
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if !self.finished && (self.tty_line_active || self.last_osc.is_some()) {
            self.fail();
        }
    }
}

fn render_bar(ratio: f64) -> String {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = ((clamped * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
    let empty = BAR_WIDTH - filled;
    format!("{}{}", "━".repeat(filled), "─".repeat(empty))
}

struct RawModeGuard;

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Interactive single-choice selector on `stderr` with arrow/vim navigation.
/// Starts with `default_index` pre-selected and highlights the active item in
/// bold + terminal highlight color.
pub fn select_option(prompt: &str, options: &[&str], default_index: usize) -> io::Result<usize> {
    if options.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "select_option requires at least one option",
        ));
    }
    if !terminals_usable() {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "stdin and stderr must be terminals",
        ));
    }
    let mut selected = default_index.min(options.len() - 1);
    let _raw = RawModeGuard::enter()?;
    let _cursor = TerminalGuard::enter()?;
    draw_select_menu(prompt, options, selected, false)?;

    loop {
        if let Event::Key(key) = event::read()? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    selected = if selected == 0 {
                        options.len() - 1
                    } else {
                        selected - 1
                    };
                    draw_select_menu(prompt, options, selected, true)?;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    selected = (selected + 1) % options.len();
                    draw_select_menu(prompt, options, selected, true)?;
                }
                KeyCode::Enter => {
                    clear_select_menu(options.len() + 1)?;
                    let mut stderr = io::stderr().lock();
                    crossterm::execute!(
                        stderr,
                        SetForegroundColor(Color::Green),
                        SetAttribute(Attribute::Bold)
                    )
                    .map_err(io::Error::other)?;
                    write!(stderr, "✓ ")?;
                    crossterm::execute!(stderr, SetAttribute(Attribute::Reset), ResetColor)
                        .map_err(io::Error::other)?;
                    write!(stderr, "{prompt}: ")?;
                    crossterm::execute!(
                        stderr,
                        SetForegroundColor(Color::Cyan),
                        SetAttribute(Attribute::Bold)
                    )
                    .map_err(io::Error::other)?;
                    write!(stderr, "{}\r\n", options[selected])?;
                    crossterm::execute!(stderr, SetAttribute(Attribute::Reset), ResetColor)
                        .map_err(io::Error::other)?;
                    stderr.flush()?;
                    return Ok(selected);
                }
                KeyCode::Esc => {
                    clear_select_menu(options.len() + 1)?;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    clear_select_menu(options.len() + 1)?;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
                _ => {}
            }
        }
    }
}

fn draw_select_menu(
    prompt: &str,
    options: &[&str],
    selected: usize,
    redraw: bool,
) -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    if redraw {
        let lines = (options.len() + 1) as u16;
        crossterm::execute!(stderr, crossterm::cursor::MoveUp(lines)).map_err(io::Error::other)?;
    }
    write!(stderr, "\r\x1b[2K")?;
    crossterm::execute!(stderr, SetAttribute(Attribute::Bold)).map_err(io::Error::other)?;
    write!(stderr, "{prompt}")?;
    crossterm::execute!(stderr, SetAttribute(Attribute::Reset)).map_err(io::Error::other)?;
    write!(stderr, " (↑/↓ move, Enter select)\r\n")?;
    for (index, option) in options.iter().enumerate() {
        write!(stderr, "\r\x1b[2K")?;
        if index == selected {
            crossterm::execute!(
                stderr,
                SetAttribute(Attribute::Bold),
                SetForegroundColor(Color::Cyan),
                SetAttribute(Attribute::Reverse)
            )
            .map_err(io::Error::other)?;
            write!(stderr, " ❯ {option} ")?;
            crossterm::execute!(stderr, SetAttribute(Attribute::Reset), ResetColor)
                .map_err(io::Error::other)?;
            write!(stderr, "\r\n")?;
        } else {
            write!(stderr, "   {option}\r\n")?;
        }
    }
    stderr.flush()
}

fn clear_select_menu(lines: usize) -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    crossterm::execute!(stderr, crossterm::cursor::MoveUp(lines as u16))
        .map_err(io::Error::other)?;
    for _ in 0..lines {
        write!(stderr, "\r\x1b[2K\r\n")?;
    }
    crossterm::execute!(stderr, crossterm::cursor::MoveUp(lines as u16))
        .map_err(io::Error::other)?;
    stderr.flush()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_bar_clamps_endpoints() {
        assert_eq!(render_bar(-0.5), "─".repeat(BAR_WIDTH));
        assert_eq!(render_bar(0.0), "─".repeat(BAR_WIDTH));
        assert_eq!(render_bar(0.5).chars().filter(|&c| c == '━').count(), 12);
        assert_eq!(render_bar(1.5), "━".repeat(BAR_WIDTH));
    }
}
