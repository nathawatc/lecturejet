use crate::{Discovery, MediaError, Runtime, StreamIdentity, StreamInfo};
use gstreamer as gst;

use gstreamer_pbutils::{self as pbutils, prelude::DiscovererStreamInfoExt};
use lecturejet_core::{MAX_SOURCE_NANOS, SourceTime};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::path::Path;

impl Runtime {
    pub fn discover(&self, path: &Path) -> Result<Discovery, MediaError> {
        let metadata = std::fs::metadata(path).map_err(|e| MediaError::Discovery(e.to_string()))?;
        if !metadata.is_file() {
            return Err(MediaError::NotRegularFile);
        }
        let absolute =
            std::path::absolute(path).map_err(|e| MediaError::Discovery(e.to_string()))?;
        let uri = gst::glib::filename_to_uri(&absolute, None)
            .map_err(|e| MediaError::Discovery(e.to_string()))?
            .to_string();
        self.discover_uri(uri)
    }
    #[cfg(unix)]
    pub fn discover_file(&self, file: &std::fs::File) -> Result<Discovery, MediaError> {
        let metadata = file
            .metadata()
            .map_err(|e| MediaError::Discovery(e.to_string()))?;
        if !metadata.is_file() {
            return Err(MediaError::NotRegularFile);
        }
        let fd_path = Path::new(&format!("/proc/self/fd/{}", file.as_raw_fd())).to_owned();
        let uri = gst::glib::filename_to_uri(&fd_path, None)
            .map_err(|e| MediaError::Discovery(e.to_string()))?
            .to_string();
        self.discover_uri(uri)
    }
    fn discover_uri(&self, uri: String) -> Result<Discovery, MediaError> {
        let discoverer = pbutils::Discoverer::new(gst::ClockTime::from_seconds(30))
            .map_err(|e| MediaError::Discovery(e.to_string()))?;
        let info = discoverer
            .discover_uri(&uri)
            .map_err(|e| MediaError::Discovery(e.to_string()))?;
        let missing_plugins = info
            .missing_elements_installer_details()
            .into_iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>();
        let audio = info
            .audio_streams()
            .into_iter()
            .enumerate()
            .map(|(ordinal, stream)| StreamInfo {
                ordinal,
                stream_id: stream.stream_id().map(|v| v.to_string()),
                channels: Some(stream.channels()),
                rate: Some(stream.sample_rate()),
                caps: stream.caps().map(|c| c.to_string()).unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        if audio.is_empty() {
            return Err(MediaError::NoAudioStream);
        }
        let mut ids = std::collections::HashSet::with_capacity(audio.len());
        for stream in &audio {
            let Some(id) = &stream.stream_id else {
                return Err(MediaError::AmbiguousStreamBinding);
            };
            if !ids.insert(id) {
                return Err(MediaError::AmbiguousStreamBinding);
            };
            if stream.channels.unwrap_or(0) == 0 {
                return Err(MediaError::UnsupportedAudio(
                    "audio stream has no channels".into(),
                ));
            }
            if stream.rate.unwrap_or(0) == 0 {
                return Err(MediaError::UnsupportedAudio(
                    "audio stream has no sample rate".into(),
                ));
            }
        }
        let duration = match info.duration() {
            Some(duration) if duration.nseconds() > MAX_SOURCE_NANOS => {
                return Err(MediaError::SourceTooLong);
            }
            Some(duration) => SourceTime::from_nanos(duration.nseconds()),
            None => None,
        };
        let selected_audio_identity = StreamIdentity::from_info(&audio[0])?;
        Ok(Discovery {
            uri,
            duration,
            seekable: info.is_seekable(),
            audio,
            video_streams: info.video_streams().len(),
            selected_audio: 0,
            selected_audio_identity,
            missing_plugins,
        })
    }
}
