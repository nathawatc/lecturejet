use std::fs::{self, File};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use rustix::fs::{CWD, Mode, OFlags, openat};

use crate::error::PublicationError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InputIdentity {
    device: u64,
    inode: u64,
}

impl InputIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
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
        let matches = |metadata: &fs::Metadata| {
            metadata.is_file()
                && InputIdentity::from_metadata(metadata) == self.identity
                && metadata.len() == self.len
                && metadata.modified().ok() == self.modified
        };
        Ok(matches(&fd_meta) && matches(&path_meta))
    }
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
