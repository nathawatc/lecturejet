#[allow(unsafe_code)]
mod vaapi;

use crate::Error;
use std::{
    fs, io,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
};
pub(crate) use vaapi::{Device, Pool};

const DRI: &str = "/dev/dri";

fn render_node(path: &Path) -> bool {
    path.parent() == Some(Path::new(DRI))
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("renderD"))
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn select(requested: Option<&Path>) -> Result<Vec<PathBuf>, Error> {
    let Some(path) = requested else {
        return Ok(devices());
    };
    let diagnostic = |e: io::Error| {
        io::Error::new(
            e.kind(),
            format!("requested VAAPI device {}: {e}", path.display()),
        )
    };
    let node = path.canonicalize().map_err(diagnostic)?;
    if !render_node(&node)
        || !node
            .symlink_metadata()
            .map_err(diagnostic)?
            .file_type()
            .is_char_device()
    {
        return Err(diagnostic(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a DRM render node under /dev/dri",
        ))
        .into());
    }
    Device::open(&node)?;
    Ok(vec![node])
}

/// Render nodes for which FFmpeg can create a VAAPI device. Codec/profile
/// support is qualified separately when opening each video lane.
pub fn devices() -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(DRI) else {
        return Vec::new();
    };
    let mut nodes: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            (render_node(&path) && entry.file_type().ok()?.is_char_device()).then_some(path)
        })
        .collect();
    nodes.sort_unstable();
    nodes.retain(|path| Device::open(path).is_ok());
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_drm_render_node_names() {
        assert!(render_node(Path::new("/dev/dri/renderD129")));
        for path in [
            "/dev/dri/card0",
            "/tmp/renderD128",
            "/dev/dri/renderD",
            "/dev/dri/renderD1x",
        ] {
            assert!(!render_node(Path::new(path)));
        }
    }

    #[test]
    fn explicit_device_errors_identify_the_request() {
        for (path, kind) in [
            ("/dev/null", io::ErrorKind::InvalidInput),
            (
                "/proc/self/lecturejet-missing-render-node",
                io::ErrorKind::NotFound,
            ),
        ] {
            let Error::Io(e) = select(Some(Path::new(path))).unwrap_err() else {
                panic!("expected device diagnostic")
            };
            assert_eq!(e.kind(), kind);
            assert!(e.to_string().contains("VAAPI"));
            assert!(e.to_string().contains(path));
        }
    }
}
