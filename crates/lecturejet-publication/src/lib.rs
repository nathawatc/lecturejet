#![doc = "Descriptor-backed input identity and typed atomic publication ownership."]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lecturejet_core::{CancelToken, CommitDecision, CommitGate};

#[cfg(unix)]
use rustix::fs::{CWD, Mode, OFlags, openat};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InputIdentity {
    pub device: u64,
    pub inode: u64,
}

impl InputIdentity {
    fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            Self {
                device: metadata.dev(),
                inode: metadata.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                device: 0,
                inode: 0,
            }
        }
    }
}

#[derive(Debug)]
pub enum PublicationError {
    Io(io::Error),
    NotRegularInput,
    DestinationExists,
    DestinationHasUnsupportedType,
    InputChanged,
    Cancelled,
    AlreadyCommitted,
    InvalidDestination,
    Writer(String),
}

impl std::fmt::Display for PublicationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PublicationError {}
impl From<io::Error> for PublicationError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Debug)]
pub struct OpenedInput {
    file: File,
    path: PathBuf,
    identity: InputIdentity,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl OpenedInput {
    pub fn open(path: &Path) -> Result<Self, PublicationError> {
        #[cfg(unix)]
        let file = {
            // O_NONBLOCK prevents blocking indefinitely if `path` is a FIFO/named pipe
            // before we check `metadata.is_file()`; it has no effect on regular file reads.
            let fd = openat(
                CWD,
                path,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io::Error::from)?;
            File::from(fd)
        };
        #[cfg(not(unix))]
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(PublicationError::NotRegularInput);
        }
        Ok(Self {
            file,
            path: path.to_owned(),
            identity: InputIdentity::from_metadata(&metadata),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
    pub fn identity(&self) -> InputIdentity {
        self.identity
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn unchanged(&self) -> Result<bool, PublicationError> {
        let fd_meta = self.file.metadata()?;
        let path_meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(PublicationError::Io(error)),
        };
        let matches = |metadata: &std::fs::Metadata| {
            metadata.is_file()
                && InputIdentity::from_metadata(metadata) == self.identity
                && metadata.len() == self.len
                && metadata.modified().ok() == self.modified
        };
        Ok(matches(&fd_meta) && matches(&path_meta))
    }
}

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

pub fn same_file_identity(input: &Path, destination: &Path) -> Result<bool, PublicationError> {
    let input_meta = fs::metadata(input)?;
    let dest_meta = match fs::metadata(destination) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(PublicationError::Io(error)),
    };
    Ok(InputIdentity::from_metadata(&input_meta) == InputIdentity::from_metadata(&dest_meta))
}

fn normalized_parent(path: &Path) -> Result<&Path, PublicationError> {
    let parent = path.parent().ok_or(PublicationError::InvalidDestination)?;
    if parent.as_os_str().is_empty() {
        Ok(Path::new("."))
    } else {
        Ok(parent)
    }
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
    let parent = normalized_parent(path)?;
    let _leaf = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or(PublicationError::InvalidDestination)?;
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
fn process_umask() -> u32 {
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
        let parent = normalized_parent(path)?.to_owned();
        let leaf = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(PublicationError::InvalidDestination)?
            .to_owned();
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
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn stages_seals_and_publishes_without_replacing() {
        let root = std::env::temp_dir().join(format!("lecturejet-pub-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("output.mp4");
        let prepared = PreparedDestination::prepare(&destination, PublishMode::NoReplace).unwrap();
        let staged = prepared.stage().unwrap();
        let sealed = staged
            .write_and_seal(|mut file| {
                file.write_all(b"complete")?;
                Ok(file)
            })
            .unwrap();
        let outcome = sealed
            .publish(&CommitGate::new(), &CancelToken::new())
            .unwrap();
        assert_eq!(
            outcome.disposition,
            PublicationDisposition::PublishedDurable
        );
        assert_eq!(fs::read(&destination).unwrap(), b"complete");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn same_size_input_mutation_is_rejected() {
        let root = std::env::temp_dir().join(format!("lecturejet-pub-race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let input = root.join("input");
        fs::write(&input, b"before").unwrap();
        let opened = OpenedInput::open(&input).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::write(&input, b"after!").unwrap();
        assert!(!opened.unchanged().unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preflight_rejects_existing_destination_in_no_replace_mode() {
        let root = std::env::temp_dir().join(format!("lecturejet-pub-pre-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("existing.mp4");
        fs::write(&destination, b"existing").unwrap();
        assert!(matches!(
            preflight_destination(&destination, PublishMode::NoReplace),
            Err(PublicationError::DestinationExists)
        ));
        assert!(preflight_destination(&destination, PublishMode::Replace).is_ok());
        assert!(same_file_identity(&destination, &destination).unwrap());
        assert!(!same_file_identity(&destination, &root.join("missing.mp4")).unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn cancellation_never_publishes() {
        let root =
            std::env::temp_dir().join(format!("lecturejet-pub-cancel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("output.mp4");
        let sealed = PreparedDestination::prepare(&destination, PublishMode::NoReplace)
            .unwrap()
            .stage()
            .unwrap()
            .write_and_seal(Ok)
            .unwrap();
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(matches!(
            sealed.publish(&CommitGate::new(), &cancel),
            Err(PublicationError::Cancelled)
        ));
        assert!(!destination.exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn atomic_input_replacement_is_rejected() {
        let root = std::env::temp_dir().join(format!(
            "lecturejet-pub-atomic-replace-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let input = root.join("input");
        let replacement = root.join("replacement");
        fs::write(&input, b"before").unwrap();
        let opened = OpenedInput::open(&input).unwrap();
        fs::write(&replacement, b"before").unwrap();
        fs::rename(&replacement, &input).unwrap();
        assert!(!opened.unchanged().unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dropping_prepared_and_sealed_outputs_cleans_up_stage_dirs() {
        let root = std::env::temp_dir().join(format!("lecturejet-pub-drop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("output.mp4");
        {
            let _prepared =
                PreparedDestination::prepare(&destination, PublishMode::NoReplace).unwrap();
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        {
            let _sealed = PreparedDestination::prepare(&destination, PublishMode::NoReplace)
                .unwrap()
                .stage()
                .unwrap()
                .write_and_seal(|mut file| {
                    file.write_all(b"partial")?;
                    Ok(file)
                })
                .unwrap();
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn no_replace_publish_race_returns_destination_exists_and_cleans_stage() {
        let root =
            std::env::temp_dir().join(format!("lecturejet-pub-noreplace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("output.mp4");
        let sealed = PreparedDestination::prepare(&destination, PublishMode::NoReplace)
            .unwrap()
            .stage()
            .unwrap()
            .write_and_seal(Ok)
            .unwrap();
        fs::write(&destination, b"raced").unwrap();
        assert!(matches!(
            sealed.publish(&CommitGate::new(), &CancelToken::new()),
            Err(PublicationError::DestinationExists)
        ));
        assert_eq!(fs::read(&destination).unwrap(), b"raced");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_input_is_rejected_without_blocking() {
        let root = std::env::temp_dir().join(format!("lecturejet-pub-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let fifo = root.join("pipe.mp4");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(matches!(
            OpenedInput::open(&fifo),
            Err(PublicationError::NotRegularInput)
        ));
        assert!(matches!(
            preflight_destination(&fifo, PublishMode::Replace),
            Err(PublicationError::DestinationHasUnsupportedType)
        ));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn publish_applies_umask_and_preserves_replaced_file_mode() {
        let root =
            std::env::temp_dir().join(format!("lecturejet-pub-perms-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let fresh = root.join("fresh.mp4");
        PreparedDestination::prepare(&fresh, PublishMode::NoReplace)
            .unwrap()
            .stage()
            .unwrap()
            .write_and_seal(|mut f| {
                f.write_all(b"new")?;
                Ok(f)
            })
            .unwrap()
            .publish(&CommitGate::new(), &CancelToken::new())
            .unwrap();
        let fresh_mode = fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(fresh_mode, 0o644 & !process_umask());

        let existing = root.join("existing.mp4");
        fs::write(&existing, b"old").unwrap();
        fs::set_permissions(&existing, fs::Permissions::from_mode(0o640)).unwrap();
        PreparedDestination::prepare(&existing, PublishMode::Replace)
            .unwrap()
            .stage()
            .unwrap()
            .write_and_seal(|mut f| {
                f.write_all(b"replaced")?;
                Ok(f)
            })
            .unwrap()
            .publish(&CommitGate::new(), &CancelToken::new())
            .unwrap();
        let replaced_mode = fs::metadata(&existing).unwrap().permissions().mode() & 0o777;
        assert_eq!(replaced_mode, 0o640);
        let _ = fs::remove_dir_all(root);
    }
}
