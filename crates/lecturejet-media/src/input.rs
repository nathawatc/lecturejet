mod mov;
use crate::{Container, Error, ff};
pub(crate) use mov::Edit;
use rustix::fs::{Mode, OFlags, open};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,mpegts,wav";

#[derive(PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

impl Identity {
    fn read(metadata: Metadata) -> Result<Self, Error> {
        if !metadata.is_file() {
            return Err(Error::Invalid("expected a regular file"));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        })
    }
}

pub struct Input {
    path: Option<PathBuf>,
    file: Arc<File>,
    identity: Identity,
}

impl Input {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let path = std::path::absolute(path)?;
        let fd = open(
            &path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
            Mode::empty(),
        )
        .map_err(io::Error::from)?;
        Self::pinned(Some(path), File::from(fd))
    }

    pub fn pinned(path: Option<PathBuf>, file: File) -> Result<Self, Error> {
        let identity = Identity::read(file.metadata()?)?;
        Ok(Self {
            path,
            file: Arc::new(file),
            identity,
        })
    }

    fn check(&self, metadata: Metadata) -> Result<(), Error> {
        if Identity::read(metadata)? != self.identity {
            return Err(Error::Invalid("input replaced or modified"));
        }
        Ok(())
    }

    /// Recheck immediately before publication. Metadata cannot detect all in-place writes.
    pub fn verify(&self) -> Result<(), Error> {
        self.check(self.file.metadata()?)?;
        if let Some(path) = &self.path {
            self.check(fs::metadata(path)?)?;
        }
        Ok(())
    }

    fn cursor(&self) -> Cursor {
        Cursor {
            file: self.file.clone(),
            size: self.identity.size,
            offset: 0,
        }
    }

    pub fn check_container(
        &self,
        input: &ff::format::context::Input,
        expected: Container,
    ) -> Result<(), Error> {
        // FFmpeg groups MOV/MP4 and Matroska/WebM under shared demuxers.
        let format = input.format();
        let has = |name| format.name().split(',').any(|alias| alias == name);
        let detected = if has("mp4") {
            input
                .metadata()
                .get("major_brand")
                .filter(|brand| !matches!(*brand, "qt  " | "qt") && !brand.starts_with("3g"))
                .map(|_| Container::Mp4)
        } else if has("matroska") || has("webm") {
            let mut header = [0; 4096];
            let len = self.identity.size.min(header.len() as u64) as usize;
            self.cursor().read_exact(&mut header[..len])?;
            ebml_container(&header[..len])
        } else {
            None
        };
        if detected != Some(expected) {
            return Err(Error::Invalid(
                "input container does not match --in-place output; use a separate destination",
            ));
        }
        Ok(())
    }

    pub fn demux(&self, cancel: Arc<AtomicBool>) -> Result<ff::format::context::Input, Error> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        self.check(self.file.metadata()?)?;
        // ffmpeg-next 9.1 populates a global mutable error table on each init.
        static INIT: std::sync::OnceLock<Result<(), ff::Error>> = std::sync::OnceLock::new();
        (*INIT.get_or_init(|| {
            ff::init()?;
            ff::log::set_level(ff::log::Level::Warning);
            Ok(())
        }))?;
        let io = ff::format::context::StreamIo::from_read_seek(self.cursor())?;
        let mut options = ff::Dictionary::new();
        options.set("format_whitelist", FORMATS);
        // Custom AVIO needs no protocols. Use a nonempty list matching no protocol.
        options.set("protocol_whitelist", "lecturejet-no-protocols");
        let interrupted = cancel.clone();
        // ffmpeg-next mirrors this callback into StreamIo's read and seek callbacks.
        let result =
            ff::format::input_from_stream_with_interrupt(io, None, Some(options), move || {
                interrupted.load(Ordering::Relaxed)
            });
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let input = result?;
        crate::native::check_io(&input)?;
        Ok(input)
    }
}

// Read only the EBML header's DocType, not matching bytes inside other elements.
fn ebml_container(mut bytes: &[u8]) -> Option<Container> {
    fn element<'a>(bytes: &mut &'a [u8]) -> Option<(&'a [u8], &'a [u8])> {
        let id_len = bytes.first()?.leading_zeros() as usize + 1;
        let (id, rest) = bytes.split_at_checked(id_len)?;
        let zeros = rest.first()?.leading_zeros();
        let marker = 0x80u8.checked_shr(zeros)?;
        let (size, rest) = rest.split_at_checked(zeros as usize + 1)?;
        let mut len = usize::from(size[0] ^ marker);
        for &byte in &size[1..] {
            len = len.checked_mul(256)?.checked_add(usize::from(byte))?;
        }
        let (value, tail) = rest.split_at_checked(len)?;
        *bytes = tail;
        Some((id, value))
    }
    let (b"\x1a\x45\xdf\xa3", mut header) = element(&mut bytes)? else {
        return None;
    };
    loop {
        let (id, value) = element(&mut header)?;
        if id == b"\x42\x82" {
            return match value {
                b"matroska" => Some(Container::Mkv),
                b"webm" => Some(Container::Webm),
                _ => None,
            };
        }
    }
}

// Each AVIO owns its position, never the shared open-file-description offset.
struct Cursor {
    file: Arc<File>,
    size: u64,
    offset: u64,
}

impl Read for Cursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.size.saturating_sub(self.offset);
        let len = remaining.min(buf.len() as u64) as usize;
        if len == 0 {
            return Ok(0);
        }
        let n = self.file.read_at(&mut buf[..len], self.offset)?;
        if n == 0 {
            // StreamIo maps UnexpectedEof to clean EOF, but Other to EIO.
            return Err(io::Error::other("input truncated"));
        }
        self.offset += n as u64;
        Ok(n)
    }
}

impl Seek for Cursor {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
        };
        self.offset = next
            .filter(|&n| n <= i64::MAX as u64)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("lecturejet-{}-{name}", std::process::id()));
            let mut file = File::create_new(&path).unwrap();
            let fixture = Self(path);
            file.write_all(b"0123456789").unwrap();
            fixture
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn independent_cursors_survive_path_replacement() {
        let fixture = Fixture::new("cursors");
        let input = Input::open(&fixture.0).unwrap();
        input.verify().unwrap();
        let mut a = input.cursor();
        a.seek(SeekFrom::End(-2)).unwrap();
        let replacement = Fixture::new("replacement");
        fs::write(&replacement.0, b"abcdefghij").unwrap();
        fs::rename(&replacement.0, &fixture.0).unwrap();
        assert!(input.verify().is_err());
        let mut b = input.cursor();
        drop(input);
        let mut bytes = [0; 2];
        b.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"01");
        assert!(b.seek(SeekFrom::Current(-3)).is_err());
        a.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"89");
        assert_eq!(b.stream_position().unwrap(), 2);
    }

    #[test]
    fn demux_uses_pinned_wav_after_unlink() {
        let fixture = Fixture::new("wav");
        // 8 kHz, mono, 8-bit PCM, four samples.
        fs::write(&fixture.0, b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x04\0\0\0\x80\x81\x82\x83").unwrap();
        let input = Input::open(&fixture.0).unwrap();
        fs::remove_file(&fixture.0).unwrap();
        assert!(input.verify().is_err());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut first = input.demux(cancel.clone()).unwrap();
        let mut second = input.demux(cancel).unwrap();
        drop(input);
        for context in [&mut first, &mut second] {
            assert_eq!(context.format().name(), "wav");
            let mut packet = ff::Packet::empty();
            packet.read(context).unwrap();
            assert_eq!(packet.data().unwrap(), &[128, 129, 130, 131]);
        }
    }

    #[test]
    fn truncation_is_not_eof() {
        let fixture = Fixture::new("truncate");
        let input = Input::open(&fixture.0).unwrap();
        let stream = || ff::format::context::StreamIo::from_read_seek(input.cursor()).unwrap();
        let mut normal = stream();
        for byte in b"0123456789" {
            assert_eq!(crate::native::read_byte(&mut normal), Ok(*byte));
        }
        assert_eq!(crate::native::read_byte(&mut normal), Err(ff::Error::Eof));

        let mut truncated = stream();
        fs::write(&fixture.0, []).unwrap();
        assert!(input.verify().is_err());
        assert_eq!(
            crate::native::read_byte(&mut truncated),
            Err(ff::Error::Other {
                errno: ff::ffi::EIO
            })
        );
    }

    #[test]
    fn rejects_special_files_and_pre_cancelled_probe() {
        assert!(Input::open(Path::new("/dev/null")).is_err());
        assert!(Input::open(Path::new(".")).is_err());
        let fixture = Fixture::new("cancel");
        let input = Input::open(&fixture.0).unwrap();
        assert!(matches!(
            input.demux(Arc::new(AtomicBool::new(true))),
            Err(Error::Cancelled)
        ));
        assert!(input.demux(Arc::new(AtomicBool::new(false))).is_err());
    }
}
