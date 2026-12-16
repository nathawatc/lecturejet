use std::fs::File;
use std::io::{self, Write};

use rustix::fs::{self, AtFlags, Mode, OFlags};
use rustix::io::Errno;
use rustix::rand::{GetRandomFlags, getrandom};

use super::{Destination, Outcome, id};

pub(super) const OUTPUT: &str = "output";

pub(super) struct PrivateDir {
    pub(super) fd: File,
    pub(super) dest: Destination,
    name: String,
    output: Option<(u64, u64)>,
    finished: bool,
}

impl PrivateDir {
    pub(super) fn create(dest: Destination) -> io::Result<(Self, File)> {
        let parent = &dest.parent;
        let mut bytes = [0; 16];
        if getrandom(&mut bytes[..], GetRandomFlags::empty())? != bytes.len() {
            return Err(io::Error::other("short random stage name"));
        }
        let name = format!(".lecturejet-stage-{:032x}", u128::from_ne_bytes(bytes));
        fs::mkdirat(parent, &name, Mode::RWXU)?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = fs::openat(parent, &name, flags, Mode::empty()).map_err(|e| {
            // Without a pinned directory we cannot safely remove by name.
            io::Error::other(format!("cannot pin new stage {name}; it may remain: {e}"))
        })?;
        let mut dir = Self {
            fd: fd.into(),
            dest,
            name,
            output: None,
            finished: false,
        };
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let file = File::from(fs::openat(&dir.fd, OUTPUT, flags, Mode::RUSR | Mode::WUSR)?);
        dir.output = Some(id(&fs::fstat(&file)?));
        Ok((dir, file))
    }

    fn remove_dir(&self) -> io::Result<()> {
        let named = fs::statat(&self.dest.parent, &self.name, AtFlags::SYMLINK_NOFOLLOW)?;
        if id(&named) != id(&fs::fstat(&self.fd)?) {
            return Err(io::Error::other("stage directory was replaced"));
        }
        Ok(fs::unlinkat(
            &self.dest.parent,
            &self.name,
            AtFlags::REMOVEDIR,
        )?)
    }

    fn discard(&self) -> io::Result<()> {
        if let Some(expected) = self.output {
            match fs::statat(&self.fd, OUTPUT, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(s) if id(&s) == expected => fs::unlinkat(&self.fd, OUTPUT, AtFlags::empty())?,
                Ok(_) => return Err(io::Error::other("stage file was replaced")),
                Err(Errno::NOENT) => (),
                Err(e) => return Err(e.into()),
            }
        }
        self.remove_dir()
    }

    /// Rename succeeded. Nothing below can roll back visibility or retry commit.
    pub(super) fn finish(&mut self) -> Outcome {
        self.finished = true;
        let mut warnings = Vec::new();
        for (operation, result) in [
            ("sync stage", self.fd.sync_all()),
            ("remove stage", self.remove_dir()),
            ("sync destination parent", self.dest.parent.sync_all()),
        ] {
            if let Err(e) = result {
                warnings.push(format!("{operation}: {e}"));
            }
        }
        if warnings.is_empty() {
            Outcome::Durable
        } else {
            Outcome::VisibleWarning(format!(
                "output visible (stage {}): {}",
                self.name,
                warnings.join("; ")
            ))
        }
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        if !self.finished
            && let Err(err) = self.discard()
        {
            // Drop cannot return a second error or replace Error::Cancelled.
            let _ = writeln!(
                io::stderr().lock(),
                "cannot clean stage {}: {err}",
                self.name
            );
        }
    }
}
