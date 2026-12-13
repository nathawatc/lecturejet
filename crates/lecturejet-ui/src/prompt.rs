use std::io::{self, Write};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Color, ResetColor, SetAttribute, SetForegroundColor};

use crate::terminal::{RawModeGuard, TerminalGuard, terminals_usable};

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

fn prompt_line(prompt: &str, default: Option<&str>) -> io::Result<String> {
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
