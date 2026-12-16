#[allow(unsafe_code)]
mod vaapi;

use std::{fs, os::unix::fs::FileTypeExt, path::PathBuf};
pub(crate) use vaapi::{Device, Pool};

/// Render nodes for which FFmpeg can create a VAAPI device. Codec/profile
/// support is qualified separately when opening each video lane.
pub fn devices() -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut nodes: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let suffix = name.to_str()?.strip_prefix("renderD")?;
            if suffix.is_empty()
                || !suffix.bytes().all(|b| b.is_ascii_digit())
                || !entry.file_type().ok()?.is_char_device()
            {
                return None;
            }
            Some(entry.path())
        })
        .collect();
    nodes.sort_unstable();
    nodes.retain(|path| Device::open(path).is_ok());
    nodes
}
