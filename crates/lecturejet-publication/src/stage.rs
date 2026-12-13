use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lecturejet_core::{CancelToken, CommitDecision, CommitGate};

use crate::error::PublicationError;

static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublishMode {
    NoReplace,
    Replace,
}

#[derive(Debug)]
pub struct PreparedDestination {
    parent: PathBuf,
    leaf: String,
    mode: PublishMode,
    #[cfg(unix)]
    output_mode: u32,
    stage_dir: PathBuf,
    transferred: bool,
}

fn split_destination(path: &Path) -> Result<(&Path, &str), PublicationError> {
    let parent = path.parent().ok_or(PublicationError::InvalidDestination)?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let leaf = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or(PublicationError::InvalidDestination)?;
    Ok((parent, leaf))
}

pub fn probe_stage_dir(dir: &Path) -> Result<(), PublicationError> {
    if !dir.is_dir() {
        return Err(PublicationError::InvalidDestination);
    }
    let probe = dir.join(format!(".lecturejet-probe-{}", std::process::id()));
    let _staged = PreparedDestination::prepare(&probe, PublishMode::NoReplace)?.stage()?;
    Ok(())
}

pub fn preflight_destination(path: &Path, mode: PublishMode) -> Result<(), PublicationError> {
    let (parent, _leaf) = split_destination(path)?;
    if !parent.is_dir() {
        return Err(PublicationError::InvalidDestination);
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(PublicationError::DestinationHasUnsupportedType);
            }
            if mode == PublishMode::NoReplace {
                return Err(PublicationError::DestinationExists);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(PublicationError::Io(error)),
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn process_umask() -> u32 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                let raw = line.strip_prefix("Umask:")?.trim();
                u32::from_str_radix(raw, 8).ok()
            })
        })
        .unwrap_or(0o022)
}

#[cfg(unix)]
fn target_file_mode(path: &Path, mode: PublishMode) -> u32 {
    if mode == PublishMode::Replace
        && let Ok(metadata) = fs::symlink_metadata(path)
        && metadata.is_file()
    {
        return metadata.permissions().mode() & 0o777;
    }
    0o644 & !process_umask()
}

impl PreparedDestination {
    pub fn prepare(path: &Path, mode: PublishMode) -> Result<Self, PublicationError> {
        preflight_destination(path, mode)?;
        #[cfg(unix)]
        let output_mode = target_file_mode(path, mode);
        let (parent, leaf) = split_destination(path)?;
        let parent = parent.to_owned();
        let leaf = leaf.to_owned();
        let mut stage_dir = None;
        for _ in 0..64 {
            let id = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".lecturejet-stage-{}-{id}", std::process::id()));
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            match builder.create(&candidate) {
                Ok(()) => {
                    stage_dir = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(PublicationError::Io(error)),
            }
        }
        let stage_dir = stage_dir.ok_or_else(|| {
            PublicationError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate unique staging directory",
            ))
        })?;
        Ok(Self {
            parent,
            leaf,
            mode,
            #[cfg(unix)]
            output_mode,
            stage_dir,
            transferred: false,
        })
    }

    pub fn stage(mut self) -> Result<StagedOutput, PublicationError> {
        let path = self.stage_dir.join("output");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&path)?;
        self.transferred = true;
        Ok(StagedOutput {
            parent: self.parent.clone(),
            leaf: self.leaf.clone(),
            mode: self.mode,
            #[cfg(unix)]
            output_mode: self.output_mode,
            stage_dir: self.stage_dir.clone(),
            path,
            file: Some(file),
            transferred: false,
        })
    }
}

impl Drop for PreparedDestination {
    fn drop(&mut self) {
        if !self.transferred {
            let _ = fs::remove_dir(&self.stage_dir);
        }
    }
}

#[derive(Debug)]
pub struct StagedOutput {
    parent: PathBuf,
    leaf: String,
    mode: PublishMode,
    #[cfg(unix)]
    output_mode: u32,
    stage_dir: PathBuf,
    path: PathBuf,
    file: Option<File>,
    transferred: bool,
}

#[derive(Debug)]
pub struct SealedOutput {
    parent: PathBuf,
    leaf: String,
    mode: PublishMode,
    stage_dir: PathBuf,
    path: PathBuf,
    consumed: bool,
}

impl StagedOutput {
    pub fn write_and_seal<F>(mut self, writer: F) -> Result<SealedOutput, PublicationError>
    where
        F: FnOnce(File) -> Result<File, PublicationError>,
    {
        let file = self.file.take().ok_or(PublicationError::Writer(
            "stage writer already consumed".into(),
        ))?;
        let mut file = writer(file)?;
        file.flush()?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(self.output_mode))?;
        file.sync_all()?;
        drop(file);
        let dir = File::open(&self.stage_dir)?;
        dir.sync_all()?;
        self.transferred = true;
        Ok(SealedOutput {
            parent: self.parent.clone(),
            leaf: self.leaf.clone(),
            mode: self.mode,
            stage_dir: self.stage_dir.clone(),
            path: self.path.clone(),
            consumed: false,
        })
    }
}

impl Drop for StagedOutput {
    fn drop(&mut self) {
        if self.transferred {
            return;
        }
        let _ = self.file.take();
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.stage_dir);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationDisposition {
    PublishedDurable,
    PublishedWithWarning,
}

#[derive(Debug)]
pub struct PublicationOutcome {
    pub disposition: PublicationDisposition,
    pub path: PathBuf,
}

impl SealedOutput {
    pub fn discard(mut self) {
        self.consumed = true;
        self.cleanup();
    }

    pub fn publish(
        mut self,
        gate: &CommitGate,
        cancel: &CancelToken,
    ) -> Result<PublicationOutcome, PublicationError> {
        match gate.try_commit(cancel) {
            CommitDecision::Commit => {}
            CommitDecision::Cancelled => {
                self.consumed = true;
                self.cleanup();
                return Err(PublicationError::Cancelled);
            }
            CommitDecision::AlreadyConsumed => {
                self.consumed = true;
                self.cleanup();
                return Err(PublicationError::AlreadyCommitted);
            }
        }
        let destination = self.parent.join(&self.leaf);
        let mut visible_warning = false;
        match self.mode {
            PublishMode::Replace => {
                if let Err(error) = fs::rename(&self.path, &destination) {
                    self.consumed = true;
                    self.cleanup();
                    return Err(PublicationError::Io(error));
                }
            }
            PublishMode::NoReplace => {
                if let Err(error) = fs::hard_link(&self.path, &destination) {
                    self.consumed = true;
                    self.cleanup();
                    return Err(if error.kind() == io::ErrorKind::AlreadyExists {
                        PublicationError::DestinationExists
                    } else {
                        PublicationError::Io(error)
                    });
                }
                // The destination is visible after hard_link. A later cleanup failure must
                // not turn that observable publication into an ordinary failed attempt.
                if fs::remove_file(&self.path).is_err() {
                    visible_warning = true;
                }
            }
        }
        let stage_sync = File::open(&self.stage_dir).and_then(|dir| dir.sync_all());
        let remove_stage = fs::remove_dir(&self.stage_dir);
        let parent_sync = File::open(&self.parent).and_then(|dir| dir.sync_all());
        let disposition = if !visible_warning
            && stage_sync.is_ok()
            && remove_stage.is_ok()
            && parent_sync.is_ok()
        {
            PublicationDisposition::PublishedDurable
        } else {
            PublicationDisposition::PublishedWithWarning
        };
        self.consumed = true;
        Ok(PublicationOutcome {
            disposition,
            path: destination,
        })
    }

    fn cleanup(&self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.stage_dir);
    }
}

impl Drop for SealedOutput {
    fn drop(&mut self) {
        if !self.consumed {
            self.cleanup();
        }
    }
}
