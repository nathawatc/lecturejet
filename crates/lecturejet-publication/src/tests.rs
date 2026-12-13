use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use lecturejet_core::{CancelToken, CommitGate};

use crate::{
    OpenedInput, PreparedDestination, PublicationDisposition, PublicationError, PublishMode,
    preflight_destination, same_file_identity,
};

fn temp_dir(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("lecturejet-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn stages_seals_and_publishes_without_replacing() {
    let root = temp_dir("pub");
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
    let root = temp_dir("pub-race");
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
    let root = temp_dir("pub-pre");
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
    let root = temp_dir("pub-cancel");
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
    let root = temp_dir("pub-atomic-replace");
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
    let root = temp_dir("pub-drop");
    let destination = root.join("output.mp4");
    {
        let _prepared = PreparedDestination::prepare(&destination, PublishMode::NoReplace).unwrap();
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
fn publish_if_unchanged_rejects_mutation_before_commit() {
    let root = temp_dir("pub-input-check");
    let input = root.join("input");
    let destination = root.join("output.mp4");
    fs::write(&input, b"before").unwrap();
    let opened = OpenedInput::open(&input).unwrap();
    let sealed = PreparedDestination::prepare(&destination, PublishMode::NoReplace)
        .unwrap()
        .stage()
        .unwrap()
        .write_and_seal(|mut file| {
            file.write_all(b"complete")?;
            Ok(file)
        })
        .unwrap();
    fs::write(&input, b"after!").unwrap();
    assert!(matches!(
        sealed.publish_if_unchanged(&opened, &CommitGate::new(), &CancelToken::new()),
        Err(PublicationError::InputChanged)
    ));
    assert!(!destination.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn no_replace_publish_race_returns_destination_exists_and_cleans_stage() {
    let root = temp_dir("pub-noreplace");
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
fn symlinked_destination_parent_is_rejected() {
    let root = temp_dir("pub-parent-symlink");
    let real = root.join("real");
    let redirected = root.join("redirected");
    fs::create_dir(&real).unwrap();
    fs::create_dir(&redirected).unwrap();
    std::os::unix::fs::symlink(&redirected, root.join("alias")).unwrap();
    assert!(matches!(
        PreparedDestination::prepare(&root.join("alias/output.mp4"), PublishMode::NoReplace),
        Err(PublicationError::Io(_))
    ));
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn intermediate_symlinked_destination_parent_is_rejected() {
    let root = temp_dir("pub-intermediate-symlink");
    let real = root.join("real");
    let nested = real.join("nested");
    fs::create_dir_all(&nested).unwrap();
    std::os::unix::fs::symlink(&real, root.join("alias")).unwrap();
    assert!(matches!(
        PreparedDestination::prepare(
            &root.join("alias/nested/output.mp4"),
            PublishMode::NoReplace
        ),
        Err(PublicationError::Io(_))
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn probe_ignores_stale_legacy_probe_name() {
    let root = temp_dir("pub-probe");
    let legacy = root.join(format!(".lecturejet-probe-{}", std::process::id()));
    fs::write(&legacy, b"stale").unwrap();
    crate::probe_stage_dir(&root).unwrap();
    assert!(legacy.exists());
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn fifo_input_is_rejected_without_blocking() {
    let root = temp_dir("pub-fifo");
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
    let root = temp_dir("pub-perms");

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
    assert_eq!(fresh_mode, 0o644 & !crate::stage::process_umask());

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
