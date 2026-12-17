use crate::cli::{Codec, Container, Error, ErrorKind, Hardware};
use clap::ValueEnum;
use dialoguer::{
    Select,
    console::{Style, Term, style},
    theme::{ColorfulTheme, Theme},
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

fn answer(result: dialoguer::Result<Option<usize>>) -> Result<usize, Error> {
    result
        .map_err(|e| Error::new(ErrorKind::Workflow, false, e))?
        .ok_or_else(cancelled)
}

#[cfg(test)]
#[test]
fn escape_is_not_the_default_selection() {
    assert_eq!(answer(Ok(Some(0))).unwrap(), 0);
    let err = answer(Ok(None)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert_eq!(err.exit_code(), 130);
}

fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, false, "cancelled")
}

fn theme() -> ColorfulTheme {
    ColorfulTheme {
        prompt_suffix: style("(↑/↓, Enter)".to_owned()).for_stderr().dim(),
        success_prefix: style("✓".to_owned()).for_stderr().green(),
        values_style: Style::new().for_stderr().cyan().bold(),
        ..ColorfulTheme::default()
    }
}

pub(crate) fn resolved(prompt: &str, value: &str) {
    let mut line = String::new();
    theme()
        .format_select_prompt_selection(&mut line, prompt, value)
        .unwrap();
    eprintln!("{line}");
}

fn select(prompt: &str, labels: &[impl std::fmt::Display]) -> Result<usize, Error> {
    let cancel = crate::cancellation(false)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled());
    }
    let term = Term::stderr();
    let result = Select::with_theme(&theme())
        .with_prompt(prompt)
        .items(labels)
        .default(0)
        .interact_on_opt(&term);
    // Linux interrupts console's poll on external signals. Ctrl+C raises
    // SIGINT after restoring termios. Both bypass dialoguer's normal cleanup.
    if result.is_err() {
        let _ = term.show_cursor();
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled());
    }
    answer(result)
}

pub(crate) fn name(value: impl ValueEnum) -> String {
    value.to_possible_value().unwrap().get_name().to_owned()
}

pub(crate) fn codec(codec: Codec, container: Container, hardware: Option<Hardware>) -> String {
    match codec {
        Codec::Auto if container == Container::Webm => "auto (vp8)".into(),
        Codec::Auto if hardware == Some(Hardware::Off) => "auto (h264 software)".into(),
        Codec::Auto => "auto (prefer hevc, then h264)".into(),
        Codec::Hevc => "hevc (VAAPI only)".into(),
        _ => name(codec),
    }
}

pub(crate) fn hardware(policy: Hardware, pinned: Option<&Path>, devices: &[PathBuf]) -> String {
    if policy == Hardware::Off {
        return "off (software)".into();
    }
    let detail = match (pinned, devices) {
        (Some(node), _) => format!("requested VAAPI: {}", node.display()),
        (_, [node]) => format!("VAAPI candidate: {}", node.display()),

        (_, []) => "no VAAPI device detected".into(),
        _ => format!("{} VAAPI candidates", devices.len()),
    };
    format!("{} ({detail})", name(policy))
}

pub(crate) fn choose<T: Copy>(
    prompt: &str,
    choices: &[T],
    label: impl Fn(T) -> String,
) -> Result<T, Error> {
    if let [value] = choices {
        resolved(prompt, &label(*value));
        return Ok(*value);
    }
    let labels: Vec<_> = choices.iter().copied().map(label).collect();
    Ok(choices[select(prompt, &labels)?])
}

pub(crate) fn device(devices: &[PathBuf]) -> Result<PathBuf, Error> {
    let labels: Vec<_> = devices.iter().map(|p| p.display().to_string()).collect();
    Ok(devices[select("VAAPI device", &labels)?].clone())
}

pub(crate) fn noise() -> Result<bool, Error> {
    Ok(select("RNNoise denoising", &["Off", "On"])? == 1)
}

pub(crate) fn confirm_replace() -> Result<(), Error> {
    if select("Replace the original input file?", &["Cancel", "Replace"])? == 1 {
        Ok(())
    } else {
        Err(cancelled())
    }
}
