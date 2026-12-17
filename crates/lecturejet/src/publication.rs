//! Linux publication on local filesystems. Pinned descriptors prevent redirection,
//! not hostile directory writers: metadata checks and rename are not one CAS.
//! A crash can leave a private stage. Never sweep by name alone.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{self, AtFlags, CWD, FileType, OFlags, RenameFlags, Stat};
use rustix::io::Errno;

mod private;
use private::{OUTPUT, PrivateDir};
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    NoReplace,
    Force,
    InPlace,
}

#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub enum Outcome {
    Durable,
    VisibleWarning(String),
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("publication cancelled before commit")]
    Cancelled,
    #[error("input must be a regular file")]
    NotRegular,
    #[error("input changed during processing")]
    InputChanged,
    #[error("invalid destination or non-regular destination file")]
    InvalidDestination,
    #[error("destination already exists")]
    Exists,
    #[error("input and output must be the same file only in in-place mode")]
    Alias,
    #[error("staged output changed or does not match the media receipt")]
    StageChanged,
    #[error("publication filesystem operation failed: {0}")]
    Io(#[from] io::Error),
}

impl From<Errno> for Error {
    fn from(err: Errno) -> Self {
        Self::Io(err.into())
    }
}

fn id(s: &Stat) -> (u64, u64) {
    (s.st_dev, s.st_ino)
}

fn unchanged(a: &Stat, b: &Stat) -> bool {
    id(a) == id(b)
        && a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
}

fn regular(s: &Stat) -> bool {
    FileType::from_raw_mode(s.st_mode) == FileType::RegularFile
}

fn open_parent(path: &Path) -> io::Result<File> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::RDONLY;
    let root = if path.is_absolute() { "/" } else { "." };
    let mut dir = fs::open(root, flags, fs::Mode::empty())?;
    for part in path.components() {
        if matches!(
            part,
            std::path::Component::Normal(_) | std::path::Component::ParentDir
        ) {
            dir = fs::openat(&dir, part.as_os_str(), flags, fs::Mode::empty())?;
        }
    }
    Ok(dir.into())
}

struct Destination {
    parent: File,
    leaf: OsString,
    mode: Mode,
}

impl Destination {
    fn check(&self, input: &Stat) -> Result<Option<u32>, Error> {
        let target = match fs::statat(&self.parent, &self.leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(s) if regular(&s) => s,
            Ok(_) => return Err(Error::InvalidDestination),
            Err(Errno::NOENT) if self.mode == Mode::InPlace => return Err(Error::Alias),
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if (id(&target) == id(input)) != (self.mode == Mode::InPlace) {
            return Err(Error::Alias);
        }
        if self.mode == Mode::NoReplace {
            return Err(Error::Exists);
        }
        Ok(Some(target.st_mode & 0o777))
    }
}

#[allow(unsafe_code)]
fn close_writer(file: File) -> rustix::io::Result<()> {
    // SAFETY: into_raw_fd transfers ownership. Linux releases the descriptor
    // even on a close error; retrying could close a reused descriptor.
    unsafe { rustix::io::try_close(file.into_raw_fd()) }
}

pub struct Stage {
    input: File,
    original: PathBuf,
    snapshot: Stat,
    dir: PrivateDir,
    file: File,
}

impl Stage {
    pub fn prepare(input: &Path, output: &Path, mode: Mode) -> Result<Self, Error> {
        let file = File::from(fs::open(
            input,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
            fs::Mode::empty(),
        )?);
        let snapshot = fs::fstat(&file)?;
        if !regular(&snapshot) {
            return Err(Error::NotRegular);
        }
        // Path::file_name normalizes a trailing slash or '/.'; don't silently
        // turn a directory request into replacement of a regular file.
        let leaf = output.file_name().ok_or(Error::InvalidDestination)?;
        let raw = output.as_os_str().as_bytes();
        if raw.ends_with(b"/") || raw.ends_with(b"/.") {
            return Err(Error::InvalidDestination);
        }
        let dest = Destination {
            parent: open_parent(output.parent().ok_or(Error::InvalidDestination)?)?,
            leaf: leaf.to_owned(),
            mode,
        };
        dest.check(&snapshot)?;
        let (dir, staged) = PrivateDir::create(dest)?;
        Ok(Self {
            input: file,
            original: input.to_owned(),
            snapshot,
            dir,
            file: staged,
        })
    }

    /// For descriptor-backed media reads; never reopen the original path.
    pub fn input(&self) -> &File {
        &self.input
    }

    /// Shares a seek position with the stage. Drop all writers before sealing.
    pub fn writer(&self) -> Result<File, Error> {
        Ok(self.file.try_clone()?)
    }

    fn verify_file(&self) -> Result<Stat, Error> {
        let pinned = fs::fstat(&self.file)?;
        let named = fs::statat(&self.dir.fd, OUTPUT, AtFlags::SYMLINK_NOFOLLOW)?;
        if !regular(&pinned) || pinned.st_nlink != 1 || !unchanged(&pinned, &named) {
            return Err(Error::StageChanged);
        }
        Ok(pinned)
    }

    /// Requires a successful media receipt (device, inode, final byte length)
    /// after all native owners and writer clones have been dropped.
    pub fn seal(self, identity: (u64, u64, u64)) -> Result<Sealed, Error> {
        self.seal_with_close(identity, close_writer)
    }

    fn seal_with_close(
        mut self,
        identity: (u64, u64, u64),
        close: impl FnOnce(File) -> rustix::io::Result<()>,
    ) -> Result<Sealed, Error> {
        let staged = self.verify_file()?;
        if staged.st_size <= 0 || (staged.st_dev, staged.st_ino, staged.st_size as u64) != identity
        {
            return Err(Error::StageChanged);
        }
        let permissions = self.dir.dest.check(&self.snapshot)?;
        let mode = match permissions {
            Some(mode) => mode,
            None => {
                // Reading procfs avoids changing the process-wide umask.
                let status = std::fs::read_to_string("/proc/self/status")?;
                let mask = status
                    .lines()
                    .find_map(|line| line.strip_prefix("Umask:"))
                    .and_then(|s| u32::from_str_radix(s.trim(), 8).ok())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "missing process umask")
                    })?;
                0o644 & !mask
            }
        };
        self.file
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
        // Keep the inode pinned through rename even for write-only destinations.
        let pin = fs::openat(
            &self.dir.fd,
            OUTPUT,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            fs::Mode::empty(),
        )?;
        if id(&fs::fstat(&pin)?) != id(&staged) {
            return Err(Error::StageChanged);
        }
        self.file.sync_all()?;
        close(std::mem::replace(&mut self.file, pin.into()))?;
        self.dir.fd.sync_all()?;
        Ok(Sealed {
            stage: self,
            staged,
            permissions,
        })
    }
}

pub struct Sealed {
    stage: Stage,
    staged: Stat,
    permissions: Option<u32>,
}

impl Sealed {
    pub fn publish(mut self, cancel: &AtomicBool) -> Result<Outcome, Error> {
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        let stage = &mut self.stage;
        let dest = &stage.dir.dest;
        if !unchanged(&self.staged, &stage.verify_file()?) {
            return Err(Error::StageChanged);
        }
        let named = match fs::statat(CWD, &stage.original, AtFlags::empty()) {
            Err(Errno::NOENT) => return Err(Error::InputChanged),
            result => result?,
        };
        if !unchanged(&stage.snapshot, &fs::fstat(&stage.input)?)
            || !unchanged(&stage.snapshot, &named)
        {
            return Err(Error::InputChanged);
        }
        if dest.check(&stage.snapshot)? != self.permissions {
            return Err(Error::InvalidDestination);
        }
        // Consuming self supplies exclusivity. This RMW orders acceptance against
        // the signal handler's store without clearing a pending cancellation.
        cancel
            .compare_exchange(false, false, Ordering::SeqCst, Ordering::SeqCst)
            .map_err(|_| Error::Cancelled)?;
        let result = if dest.mode == Mode::NoReplace {
            fs::renameat_with(
                &stage.dir.fd,
                OUTPUT,
                &dest.parent,
                &dest.leaf,
                RenameFlags::NOREPLACE,
            )
        } else {
            fs::renameat(&stage.dir.fd, OUTPUT, &dest.parent, &dest.leaf)
        };
        match result {
            Err(Errno::EXIST) => return Err(Error::Exists),
            Err(e) => return Err(e.into()),
            Ok(()) => (),
        }
        Ok(stage.dir.finish())
    }
}
