use super::*;
use std::fs::{self as disk, Permissions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, symlink};
use std::sync::Barrier;
use tempfile::{TempDir, tempdir};

struct Fixture {
    root: TempDir,
    input: PathBuf,
    output: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let input = root.path().join("input");
        let output = root.path().join("output");
        disk::write(&input, b"before").unwrap();
        Self {
            root,
            input,
            output,
        }
    }

    fn stage(&self, mode: Mode) -> Stage {
        Stage::prepare(&self.input, &self.output, mode).unwrap()
    }

    fn sealed(&self, mode: Mode) -> Sealed {
        seal(self.stage(mode), b"complete")
    }

    fn clean(&self) {
        assert!(!disk::read_dir(self.root.path()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .as_bytes()
                .starts_with(b".lecturejet-stage-")
        }));
    }

    fn private(&self) -> PathBuf {
        disk::read_dir(self.root.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.is_dir())
            .unwrap()
    }
}

fn write(stage: &Stage, data: &[u8]) -> (u64, u64, u64) {
    let mut file = stage.writer().unwrap();
    file.write_all(data).unwrap();
    let meta = file.metadata().unwrap();
    (meta.dev(), meta.ino(), meta.len())
}

fn seal(stage: Stage, data: &[u8]) -> Sealed {
    let receipt = write(&stage, data);
    stage.seal(receipt).unwrap()
}

fn publish(sealed: Sealed) -> Result<Outcome, Error> {
    sealed.publish(&AtomicBool::new(false))
}

#[test]
fn close_failure_preserves_original_and_cleans_stage() {
    let f = Fixture::new();
    let stage = Stage::prepare(&f.input, &f.input, Mode::InPlace).unwrap();
    let receipt = write(&stage, b"after");
    let result = stage.seal_with_close(receipt, |file| {
        close_writer(file).unwrap();
        Err(Errno::IO)
    });
    assert!(
        matches!(result, Err(Error::Io(e)) if e.raw_os_error() == Some(Errno::IO.raw_os_error()))
    );
    assert_eq!(disk::read(&f.input).unwrap(), b"before");
    f.clean();
}

#[test]
fn private_until_commit_and_replacement_preserves_permissions() {
    let f = Fixture::new();
    let stage = f.stage(Mode::NoReplace);
    let dir = f.private();
    assert_eq!(disk::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        disk::metadata(dir.join(OUTPUT)).unwrap().mode() & 0o777,
        0o600
    );
    let sealed = seal(stage, b"first");
    assert!(!f.output.exists());
    assert_eq!(publish(sealed).unwrap(), Outcome::Durable);
    assert_eq!(disk::read(&f.output).unwrap(), b"first");
    assert!(matches!(
        Stage::prepare(&f.input, &f.output, Mode::NoReplace),
        Err(Error::Exists)
    ));
    disk::set_permissions(&f.output, Permissions::from_mode(0o640)).unwrap();
    let sealed = f.sealed(Mode::Force);
    assert_eq!(disk::read(&f.output).unwrap(), b"first");
    assert_eq!(publish(sealed).unwrap(), Outcome::Durable);
    assert_eq!(disk::metadata(&f.output).unwrap().mode() & 0o777, 0o640);
    assert_eq!(disk::read(&f.output).unwrap(), b"complete");
    f.clean();
}

#[test]
fn only_explicit_in_place_can_replace_input() {
    let f = Fixture::new();
    assert!(matches!(
        Stage::prepare(&f.input, &f.output, Mode::InPlace),
        Err(Error::Alias)
    ));
    disk::hard_link(&f.input, &f.output).unwrap();
    for mode in [Mode::Force, Mode::NoReplace] {
        for path in [&f.input, &f.output] {
            assert!(matches!(
                Stage::prepare(&f.input, path, mode),
                Err(Error::Alias)
            ));
        }
    }
    let stage = Stage::prepare(&f.input, &f.input, Mode::InPlace).unwrap();
    assert_eq!(publish(seal(stage, b"new")).unwrap(), Outcome::Durable);
    assert_eq!(disk::read(&f.input).unwrap(), b"new");
    assert_eq!(disk::read(&f.output).unwrap(), b"before");
    f.clean();
}

#[test]
fn rejects_symlinks_at_every_destination_level_and_special_files() {
    let f = Fixture::new();
    let alias = f.root.path().join("alias");
    symlink(f.root.path(), &alias).unwrap();
    disk::create_dir(f.root.path().join("real")).unwrap();
    symlink("missing", &f.output).unwrap();
    for path in [
        alias.join("out"),
        alias.join("real/out"),
        f.output.clone(),
        f.root.path().join("real"),
        f.root.path().join("name/"),
        f.root.path().join("name/."),
    ] {
        assert!(Stage::prepare(&f.input, &path, Mode::Force).is_err());
    }
    let fifo = f.root.path().join("pipe");
    fs::mkfifoat(CWD, &fifo, fs::Mode::RWXU).unwrap();
    assert!(matches!(
        Stage::prepare(&fifo, &f.output, Mode::Force),
        Err(Error::NotRegular)
    ));
    assert!(matches!(
        Stage::prepare(&f.input, &fifo, Mode::Force),
        Err(Error::InvalidDestination)
    ));
    f.clean();
}

#[test]
fn publication_stays_with_pinned_parent_after_redirection() {
    let f = Fixture::new();
    let parent = f.root.path().join("parent");
    let moved = f.root.path().join("moved");
    disk::create_dir(&parent).unwrap();
    let stage = Stage::prepare(&f.input, &parent.join("output"), Mode::Force).unwrap();
    disk::rename(&parent, &moved).unwrap();
    symlink(f.root.path(), &parent).unwrap();
    assert_eq!(publish(seal(stage, b"safe")).unwrap(), Outcome::Durable);
    assert_eq!(disk::read(moved.join("output")).unwrap(), b"safe");
    assert!(!f.output.exists());
    assert_eq!(disk::read_dir(moved).unwrap().count(), 1);
}

#[test]
fn detects_same_size_edit_atomic_replacement_and_missing_input() {
    for change in 0..3 {
        let f = Fixture::new();
        let sealed = f.sealed(Mode::NoReplace);
        match change {
            0 => {
                disk::write(&f.input, b"after!").unwrap();
                File::options()
                    .write(true)
                    .open(&f.input)
                    .unwrap()
                    .set_modified(std::time::UNIX_EPOCH)
                    .unwrap();
            }
            1 => {
                let new = f.root.path().join("new");
                disk::write(&new, b"before").unwrap();
                disk::rename(new, &f.input).unwrap();
                assert_eq!(sealed.stage.input().metadata().unwrap().nlink(), 0);
            }
            _ => disk::remove_file(&f.input).unwrap(),
        }
        assert!(matches!(publish(sealed), Err(Error::InputChanged)));
        assert!(!f.output.exists());
        f.clean();
    }
}

#[test]
fn force_rechecks_type_and_input_alias() {
    for hardlink in [false, true] {
        let f = Fixture::new();
        let sealed = f.sealed(Mode::Force);
        if hardlink {
            disk::hard_link(&f.input, &f.output).unwrap();
            assert!(matches!(publish(sealed), Err(Error::Alias)));
        } else {
            symlink(&f.input, &f.output).unwrap();
            assert!(matches!(publish(sealed), Err(Error::InvalidDestination)));
        }
        assert_eq!(disk::read(&f.output).unwrap(), b"before");
        f.clean();
    }
}

#[test]
fn no_replace_competing_publishers_have_one_winner() {
    let f = Fixture::new();
    let a = seal(f.stage(Mode::NoReplace), b"a");
    let b = seal(f.stage(Mode::NoReplace), b"b");
    let start = Barrier::new(2);
    let (left, right) = std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            start.wait();
            publish(a)
        });
        start.wait();
        let right = publish(b);
        (other.join().unwrap(), right)
    });
    let expected = match (left, right) {
        (Ok(Outcome::Durable), Err(Error::Exists)) => b"a",
        (Err(Error::Exists), Ok(Outcome::Durable)) => b"b",
        other => panic!("unexpected results: {other:?}"),
    };
    assert_eq!(disk::read(&f.output).unwrap(), expected);
    f.clean();
}

#[test]
fn abandoned_writers_and_bad_receipts_preserve_existing_output() {
    let f = Fixture::new();
    disk::write(&f.output, b"old").unwrap();
    let stage = f.stage(Mode::Force);
    write(&stage, b"partial");
    drop(stage);
    drop(f.sealed(Mode::Force));
    for i in 0..4 {
        let stage = f.stage(Mode::Force);
        let (d, n, len) = write(&stage, if i == 3 { b"" } else { b"data" });
        let receipt = [
            (d + 1, n, len),
            (d, n + 1, len),
            (d, n, len + 1),
            (d, n, len),
        ][i];
        assert!(matches!(stage.seal(receipt), Err(Error::StageChanged)));
    }
    assert_eq!(disk::read(&f.output).unwrap(), b"old");
    f.clean();
}

#[test]
fn stage_substitution_is_neither_published_nor_unlinked() {
    let f = Fixture::new();
    let sealed = f.sealed(Mode::NoReplace);
    let path = f.private().join(OUTPUT);
    disk::remove_file(&path).unwrap();
    disk::write(&path, b"intruder").unwrap();
    assert!(matches!(publish(sealed), Err(Error::StageChanged)));
    assert_eq!(disk::read(path).unwrap(), b"intruder");
    assert!(!f.output.exists());
}

#[test]
fn cancellation_preserves_in_place_and_foreign_stage_directory() {
    let f = Fixture::new();
    let sealed = seal(
        Stage::prepare(&f.input, &f.input, Mode::InPlace).unwrap(),
        b"new",
    );
    let path = f.private();
    let moved = f.root.path().join("moved");
    disk::rename(&path, &moved).unwrap();
    disk::create_dir(&path).unwrap();
    assert!(matches!(
        sealed.publish(&AtomicBool::new(true)),
        Err(Error::Cancelled)
    ));
    assert_eq!(disk::read(&f.input).unwrap(), b"before");
    assert!(path.is_dir());
    assert_eq!(disk::read_dir(moved).unwrap().count(), 0);
}

#[test]
fn cancellation_and_commit_report_only_the_winning_state() {
    for pre_cancel in [true, false] {
        let f = Fixture::new();
        disk::write(&f.output, b"old").unwrap();
        let sealed = f.sealed(Mode::Force);
        let cancel = AtomicBool::new(pre_cancel);
        let start = Barrier::new(2);
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                cancel.store(true, Ordering::SeqCst);
            });
            start.wait();
            sealed.publish(&cancel)
        });
        assert!(cancel.load(Ordering::SeqCst));
        match result {
            Err(Error::Cancelled) => assert_eq!(disk::read(&f.output).unwrap(), b"old"),
            Ok(Outcome::Durable) if !pre_cancel => {
                assert_eq!(disk::read(&f.output).unwrap(), b"complete")
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
        f.clean();
    }
}

// O_PATH supports descriptor-relative lookups and rename, but not fsync.
fn unsyncable(dir: &File) -> File {
    fs::openat(
        dir,
        ".",
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        fs::Mode::empty(),
    )
    .unwrap()
    .into()
}

#[test]
fn parent_sync_failure_does_not_undo_in_place_commit() {
    let f = Fixture::new();
    let stage = Stage::prepare(&f.input, &f.input, Mode::InPlace).unwrap();
    let mut sealed = seal(stage, b"new");
    let dest = &mut sealed.stage.dir.dest;
    dest.parent = unsyncable(&dest.parent);
    let Outcome::VisibleWarning(message) = publish(sealed).unwrap() else {
        panic!("lost warning")
    };
    assert!(message.contains("sync destination parent"));
    assert_eq!(disk::read(&f.input).unwrap(), b"new");
    f.clean();
}

#[test]
fn changed_sealed_file_cannot_replace_input() {
    let f = Fixture::new();
    let stage = Stage::prepare(&f.input, &f.input, Mode::InPlace).unwrap();
    let sealed = seal(stage, b"complete");
    disk::write(f.private().join(OUTPUT), b"short").unwrap();
    assert!(matches!(publish(sealed), Err(Error::StageChanged)));
    assert_eq!(disk::read(&f.input).unwrap(), b"before");
    f.clean();
}

#[test]
fn failed_stage_sync_prevents_commit() {
    let f = Fixture::new();
    let mut stage = f.stage(Mode::NoReplace);
    stage.dir.fd = unsyncable(&stage.dir.fd);
    let receipt = write(&stage, b"data");
    assert!(matches!(stage.seal(receipt), Err(Error::Io(_))));
    assert!(!f.output.exists());
    f.clean();
}

#[test]
fn sync_and_cleanup_errors_after_rename_are_visible_warnings() {
    let f = Fixture::new();
    let mut sealed = f.sealed(Mode::NoReplace);
    sealed.stage.dir.fd = unsyncable(&sealed.stage.dir.fd);
    let extra = f.private().join("unowned");
    disk::write(&extra, b"keep").unwrap();
    let Outcome::VisibleWarning(message) = publish(sealed).unwrap() else {
        panic!("lost warning")
    };
    assert!(message.contains("sync stage"));
    assert!(message.contains("remove stage"));
    assert_eq!(disk::read(&f.output).unwrap(), b"complete");
    assert_eq!(disk::read(extra).unwrap(), b"keep");
}
