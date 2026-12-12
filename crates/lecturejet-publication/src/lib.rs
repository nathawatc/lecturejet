#![doc = "Descriptor-backed input identity and typed atomic publication ownership."]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lecturejet_core::{CancelToken, CommitDecision, CommitGate};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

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

pub fn identity_epoch(identity: InputIdentity) -> lecturejet_core::SourceTime {
    let _ = rustix::fs::CWD;
    lecturejet_core::SourceTime::from_nanos(identity.inode)
        .expect("inode identity is non-zero in production")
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
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc_free_flags())
            .open(path)?;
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
        let metadata = self.file.metadata()?;
        Ok(metadata.is_file()
            && InputIdentity::from_metadata(&metadata) == self.identity
            && metadata.len() == self.len
            && metadata.modified().ok() == self.modified)
    }
}

// O_APPEND is deliberately not used. The helper keeps the open policy in one place and avoids
// importing libc or exposing platform flags in the public API.
const fn libc_free_flags() -> i32 {
    0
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
    stage_dir: PathBuf,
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

pub fn preflight_destination(path: &Path, mode: PublishMode) -> Result<(), PublicationError> {
    let parent = normalized_parent(path)?;
    let _leaf = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or(PublicationError::InvalidDestination)?;
    if !parent.is_dir() {
        return Err(PublicationError::InvalidDestination);
    }
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || metadata.is_dir() {
            return Err(PublicationError::DestinationHasUnsupportedType);
        }
        if mode == PublishMode::NoReplace {
            return Err(PublicationError::DestinationExists);
        }
    }
    Ok(())
}

impl PreparedDestination {
    pub fn prepare(path: &Path, mode: PublishMode) -> Result<Self, PublicationError> {
        preflight_destination(path, mode)?;
        let parent = normalized_parent(path)?.to_owned();
        let leaf = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(PublicationError::InvalidDestination)?
            .to_owned();
        let id = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stage_dir = parent.join(format!(".lecturejet-stage-{}-{id}", std::process::id()));
        fs::create_dir(&stage_dir)?;
        Ok(Self {
            parent,
            leaf,
            mode,
            stage_dir,
        })
    }

    pub fn stage(self) -> Result<StagedOutput, PublicationError> {
        let path = self.stage_dir.join("output");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        Ok(StagedOutput {
            parent: self.parent,
            leaf: self.leaf,
            mode: self.mode,
            stage_dir: self.stage_dir,
            path,
            file: Some(file),
            transferred: false,
        })
    }
}

#[derive(Debug)]
pub struct StagedOutput {
    parent: PathBuf,
    leaf: String,
    mode: PublishMode,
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
    identity: InputIdentity,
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
        file.sync_all()?;
        let metadata = file.metadata()?;
        let identity = InputIdentity::from_metadata(&metadata);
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
            identity,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationDisposition {
    PublishedDurable,
    PublishedWithWarning,
    NotPublished,
    PublicationUncertain,
}

#[derive(Debug)]
pub struct PublicationOutcome {
    pub disposition: PublicationDisposition,
    pub path: PathBuf,
}

impl SealedOutput {
    pub fn discard(self) {
        self.cleanup();
    }

    pub fn publish(
        self,
        gate: &CommitGate,
        cancel: &CancelToken,
    ) -> Result<PublicationOutcome, PublicationError> {
        match gate.try_commit(cancel) {
            CommitDecision::Commit => {}
            CommitDecision::Cancelled => {
                self.cleanup();
                return Err(PublicationError::Cancelled);
            }
            CommitDecision::AlreadyConsumed => {
                self.cleanup();
                return Err(PublicationError::AlreadyCommitted);
            }
        }
        let destination = self.parent.join(&self.leaf);
        let mut visible_warning = false;
        match self.mode {
            PublishMode::Replace => {
                if let Err(error) = fs::rename(&self.path, &destination) {
                    self.cleanup();
                    return Err(PublicationError::Io(error));
                }
            }
            PublishMode::NoReplace => {
                if let Err(error) = fs::hard_link(&self.path, &destination) {
                    self.cleanup();
                    return Err(PublicationError::Io(error));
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
        let _ = self.identity;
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
}
