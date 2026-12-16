use crate::cli::{Error, ErrorKind};
use clap::ValueEnum;
use dialoguer::{Confirm, Select};
use std::path::PathBuf;

fn answer<T>(result: dialoguer::Result<Option<T>>) -> Result<T, Error> {
    result
        .map_err(|e| Error::new(ErrorKind::Workflow, false, e))?
        .ok_or_else(cancelled)
}

#[cfg(test)]
#[test]
fn escape_is_not_a_negative_noise_answer() {
    assert!(!answer(Ok(Some(false))).unwrap());
    let err = answer::<bool>(Ok(None)).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert_eq!(err.exit_code(), 130);
}

fn cancelled() -> Error {
    Error::new(ErrorKind::Cancelled, false, "cancelled")
}

fn select(prompt: &str, labels: &[String]) -> Result<usize, Error> {
    answer(
        Select::new()
            .with_prompt(prompt)
            .items(labels)
            .default(0)
            .clear(true)
            .report(true)
            .interact_opt(),
    )
}

pub(crate) fn choose<T: ValueEnum + Copy>(prompt: &str, choices: &[T]) -> Result<T, Error> {
    let labels: Vec<_> = choices
        .iter()
        .map(|v| v.to_possible_value().unwrap().get_name().to_owned())
        .collect();
    Ok(choices[select(prompt, &labels)?])
}

pub(crate) fn device() -> Result<Option<PathBuf>, Error> {
    let devices = lecturejet_media::devices();
    if devices.len() < 2 {
        // Leave automatic selection unpinned, including software fallback under prefer.
        return Ok(None);
    }
    let labels: Vec<_> = devices.iter().map(|p| p.display().to_string()).collect();
    Ok(Some(devices[select("VAAPI device", &labels)?].clone()))
}

pub(crate) fn noise() -> Result<bool, Error> {
    answer(
        Confirm::new()
            .with_prompt("Enable RNNoise noise suppression?")
            .default(false)
            .interact_opt(),
    )
}

pub(crate) fn confirm_replace() -> Result<(), Error> {
    if answer(
        Confirm::new()
            .with_prompt("Replace the original input file?")
            .default(false)
            .interact_opt(),
    )? {
        Ok(())
    } else {
        Err(cancelled())
    }
}
