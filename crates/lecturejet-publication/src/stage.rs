#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use rustix::fs::{AtFlags, CWD, Mode, OFlags, linkat, mkdirat, openat, renameat, unlinkat};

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
    parent_dir: File,
    #[cfg(unix)]
    output_mode: u32,
    #[cfg(not(unix))]
    stage_dir: PathBuf,
    #[cfg(unix)]
    stage_name: String,
    #[cfg(unix)]
    stage_dir_file: File,
    transferred: bool,
}

#[cfg(unix)]
fn open_directory(path: &Path) -> io::Result<File> {
    let mut current = File::from(openat(
        CWD,
        if path.is_absolute() {
            Path::new("/")
        } else {
            Path::new(".")
        },
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    for component in path.components() {
        let name = match component {
            std::path::Component::RootDir | std::path::Component::CurDir => continue,
            std::path::Component::Normal(name) => name,
            std::path::Component::ParentDir => std::ffi::OsStr::new(".."),
            std::path::Component::Prefix(_) => continue,
        };
        current = File::from(openat(
            &current,
            name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
    }
    Ok(current)
}

#[cfg(unix)]
fn create_stage_directory(parent: &File, name: &str) -> io::Result<File> {
    mkdirat(parent, name, Mode::from(0o700))?;
    let fd = openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    Ok(File::from(fd))
}

#[cfg(unix)]
fn create_stage_output(stage_dir: &File) -> io::Result<File> {
    let fd = openat(
        stage_dir,
        "output",
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
        Mode::from(0o600),
    )?;
    Ok(File::from(fd))
}

#[cfg(unix)]
fn cleanup_stage(parent: &File, stage_dir: &File, stage_name: &str) {
    let _ = unlinkat(stage_dir, "output", AtFlags::empty());
    let _ = unlinkat(parent, stage_name, AtFlags::REMOVEDIR);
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
    for _ in 0..64 {
        let id = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let probe = dir.join(format!(".lecturejet-probe-{}-{id}", std::process::id()));
        match PreparedDestination::prepare(&probe, PublishMode::NoReplace).and_then(|p| p.stage()) {
            Ok(_staged) => return Ok(()),
            Err(PublicationError::DestinationExists) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(PublicationError::Io(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique probe name",
    )))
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
        #[cfg(unix)]
        let parent_dir = open_directory(&parent).map_err(PublicationError::Io)?;
        #[cfg(not(unix))]
        let mut stage_dir = None;
        #[cfg(unix)]
        let mut stage_name = None;
        #[cfg(unix)]
        let mut stage_dir_file = None;
        for _ in 0..64 {
            let id = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let name = format!(".lecturejet-stage-{}-{id}", std::process::id());
            #[cfg(unix)]
            let result = create_stage_directory(&parent_dir, &name);
            #[cfg(not(unix))]
            let result = {
                let candidate = parent.join(&name);
                let mut builder = fs::DirBuilder::new();
                match builder.create(&candidate) {
                    Ok(()) => Ok(()),
                    Err(error) => Err(error),
                }
            };
            match result {
                #[cfg(unix)]
                Ok(dir_file) => {
                    stage_name = Some(name);
                    stage_dir_file = Some(dir_file);
                    break;
                }
                #[cfg(not(unix))]
                Ok(()) => {
                    stage_dir = Some(parent.join(&name));
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(PublicationError::Io(error)),
            }
        }
        #[cfg(not(unix))]
        let stage_dir = stage_dir.ok_or_else(|| {
            PublicationError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate unique staging directory",
            ))
        })?;
        #[cfg(unix)]
        let (stage_name, stage_dir_file) = (
            stage_name.ok_or(PublicationError::InvalidDestination)?,
            stage_dir_file.ok_or(PublicationError::InvalidDestination)?,
        );
        Ok(Self {
            parent,
            leaf,
            mode,
            #[cfg(unix)]
            parent_dir,
            #[cfg(unix)]
            output_mode,
            #[cfg(not(unix))]
            stage_dir,
            #[cfg(unix)]
            stage_name,
            #[cfg(unix)]
            stage_dir_file,
            transferred: false,
        })
    }

    pub fn stage(mut self) -> Result<StagedOutput, PublicationError> {
        #[cfg(not(unix))]
        #[cfg(not(unix))]
        let path = self.stage_dir.join("output");
        #[cfg(unix)]
        let file = create_stage_output(&self.stage_dir_file).map_err(PublicationError::Io)?;
        #[cfg(not(unix))]
        let file = {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            options.open(&path)?
        };
        self.transferred = true;
        Ok(StagedOutput {
            parent: self.parent.clone(),
            leaf: self.leaf.clone(),
            mode: self.mode,
            #[cfg(unix)]
            output_mode: self.output_mode,
            #[cfg(not(unix))]
            stage_dir: self.stage_dir.clone(),
            #[cfg(unix)]
            stage_name: self.stage_name.clone(),
            #[cfg(unix)]
            parent_dir: self.parent_dir.try_clone()?,
            #[cfg(unix)]
            stage_dir_file: self.stage_dir_file.try_clone()?,
            #[cfg(not(unix))]
            path,
            file: Some(file),
            transferred: false,
        })
    }
}

impl Drop for PreparedDestination {
    fn drop(&mut self) {
        if !self.transferred {
            #[cfg(unix)]
            {
                let _ = unlinkat(&self.parent_dir, &*self.stage_name, AtFlags::REMOVEDIR);
            }
            #[cfg(not(unix))]
            {
                let _ = fs::remove_dir(&self.stage_dir);
            }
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
    #[cfg(not(unix))]
    stage_dir: PathBuf,
    #[cfg(unix)]
    stage_name: String,
    #[cfg(unix)]
    parent_dir: File,
    #[cfg(unix)]
    stage_dir_file: File,
    #[cfg(not(unix))]
    path: PathBuf,
    file: Option<File>,
    transferred: bool,
}

#[derive(Debug)]
pub struct SealedOutput {
    parent: PathBuf,
    leaf: String,
    mode: PublishMode,
    #[cfg(not(unix))]
    stage_dir: PathBuf,
    #[cfg(unix)]
    stage_name: String,
    #[cfg(unix)]
    parent_dir: File,
    #[cfg(unix)]
    stage_dir_file: File,
    #[cfg(not(unix))]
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
        #[cfg(unix)]
        self.stage_dir_file.sync_all()?;
        #[cfg(not(unix))]
        File::open(&self.stage_dir)?.sync_all()?;
        self.transferred = true;
        Ok(SealedOutput {
            parent: self.parent.clone(),
            leaf: self.leaf.clone(),
            mode: self.mode,
            #[cfg(not(unix))]
            stage_dir: self.stage_dir.clone(),
            #[cfg(unix)]
            stage_name: self.stage_name.clone(),
            #[cfg(unix)]
            parent_dir: self.parent_dir.try_clone()?,
            #[cfg(unix)]
            stage_dir_file: self.stage_dir_file.try_clone()?,
            #[cfg(not(unix))]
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
        #[cfg(unix)]
        cleanup_stage(&self.parent_dir, &self.stage_dir_file, &self.stage_name);
        #[cfg(not(unix))]
        {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_dir(&self.stage_dir);
        }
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
        self,
        gate: &CommitGate,
        cancel: &CancelToken,
    ) -> Result<PublicationOutcome, PublicationError> {
        self.publish_checked(None, gate, cancel)
    }

    pub fn publish_if_unchanged(
        self,
        input: &crate::OpenedInput,
        gate: &CommitGate,
        cancel: &CancelToken,
    ) -> Result<PublicationOutcome, PublicationError> {
        self.publish_checked(Some(input), gate, cancel)
    }

    fn publish_checked(
        mut self,
        input: Option<&crate::OpenedInput>,
        gate: &CommitGate,
        cancel: &CancelToken,
    ) -> Result<PublicationOutcome, PublicationError> {
        if let Some(input) = input
            && !input.unchanged()?
        {
            self.consumed = true;
            self.cleanup();
            return Err(PublicationError::InputChanged);
        }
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
                #[cfg(unix)]
                let result = renameat(&self.stage_dir_file, "output", &self.parent_dir, &self.leaf);
                #[cfg(not(unix))]
                let result = fs::rename(&self.path, &destination);
                if let Err(error) = result {
                    self.consumed = true;
                    self.cleanup();
                    return Err(PublicationError::Io(error.into()));
                }
            }
            PublishMode::NoReplace => {
                #[cfg(unix)]
                let result = linkat(
                    &self.stage_dir_file,
                    "output",
                    &self.parent_dir,
                    &*self.leaf,
                    AtFlags::empty(),
                );
                #[cfg(not(unix))]
                let result = fs::hard_link(&self.path, &destination);
                if let Err(error) = result {
                    let error: io::Error = error.into();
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
                #[cfg(unix)]
                let remove_output = unlinkat(&self.stage_dir_file, "output", AtFlags::empty());
                #[cfg(not(unix))]
                let remove_output = fs::remove_file(&self.path);
                if remove_output.is_err() {
                    visible_warning = true;
                }
            }
        }
        #[cfg(unix)]
        let stage_sync = self.stage_dir_file.sync_all();
        #[cfg(not(unix))]
        let stage_sync = File::open(&self.stage_dir).and_then(|dir| dir.sync_all());
        #[cfg(unix)]
        let remove_stage = unlinkat(&self.parent_dir, &*self.stage_name, AtFlags::REMOVEDIR);
        #[cfg(not(unix))]
        let remove_stage = fs::remove_dir(&self.stage_dir);
        #[cfg(unix)]
        let parent_sync = self.parent_dir.sync_all();
        #[cfg(not(unix))]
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
        #[cfg(unix)]
        cleanup_stage(&self.parent_dir, &self.stage_dir_file, &self.stage_name);
        #[cfg(not(unix))]
        {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_dir(&self.stage_dir);
        }
    }
}

impl Drop for SealedOutput {
    fn drop(&mut self) {
        if !self.consumed {
            self.cleanup();
        }
    }
}
