use crate::{
    AnalyzeOptions, Error, Input, Profile, Report, ResolvedProfile,
    encode::{Audio, Trim},
    ff,
    mux::Mux,
    scan, stream_pcm,
    video::Video,
};
use lecturejet_core::{Analysis, TimeBase};
use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub struct Receipt {
    pub identity: (u64, u64, u64),
    pub profile: ResolvedProfile,
    pub resident: bool,
    pub report: Report,
    pub frames: u64,
    pub video_seeks: u64,
    pub samples: u64,
}

// FFmpeg 9.1 can lose discard padding when a leading empty edit is
// combined with a short AAC tail. Check the actual staged presentation.
fn verify_delayed_audio(
    file: File,
    offset: i64,
    samples: u64,
    cancel: &Arc<AtomicBool>,
) -> Result<(), Error> {
    let staged = Input::pinned(None, file)?;
    let mut input = staged.demux(cancel.clone())?;
    let selection = crate::Selection::probe(&input, None)?;
    let mut observed = 0u64;
    let mismatch =
        || Error::Invalid("delayed MP4 audio does not round-trip exactly; use MKV instead");
    let (pts, tb, _, _) = stream_pcm(
        None, // Verify native playback, without input edit corrections.
        &mut input,
        &selection,
        false,
        cancel,
        Instant::now(),
        |chunk| {
            match chunk {
                crate::audio::Chunk::Samples(pcm) => observed += pcm.len() as u64,
                crate::audio::Chunk::Boundary(_) => return Err(mismatch()),
            }
            Ok(())
        },
    )?;
    if observed != samples
        || i128::from(pts) * i128::from(tb.0) * 48_000 != i128::from(offset) * i128::from(tb.1)
    {
        return Err(mismatch());
    }
    Ok(())
}

/// Borrow the completed plan and opened encoder for progress reporting only.
pub trait RenderProgress {
    fn analyzing(&mut self, samples: u64, estimate: Option<u64>, cuts: usize);
    fn analyzed(&mut self, analysis: &Analysis);
    fn rendering(&mut self, samples: u64, analysis: &Analysis, profile: &ResolvedProfile);
}

impl<F: FnMut(bool, u64, Option<u64>, usize)> RenderProgress for F {
    fn analyzing(&mut self, samples: u64, estimate: Option<u64>, cuts: usize) {
        self(false, samples, estimate, cuts);
    }

    fn analyzed(&mut self, analysis: &Analysis) {
        self(true, 0, Some(analysis.extent()), analysis.cuts().len());
    }

    fn rendering(&mut self, samples: u64, analysis: &Analysis, _: &ResolvedProfile) {
        if samples != 0 {
            self(
                true,
                samples,
                Some(analysis.extent()),
                analysis.cuts().len(),
            );
        }
    }
}

pub fn render(
    path: &Path,
    pinned: &File,
    writer: File,
    profile: Profile,
    options: AnalyzeOptions,
    cancel: Arc<AtomicBool>,
    progress: impl RenderProgress,
) -> Result<Receipt, Error> {
    render_impl::<false>(path, pinned, writer, profile, options, cancel, progress)
}

impl Receipt {
    /// Experimental counterpart of `render`. Only eligible video gaps are sought;
    /// audio stays continuous. Discard the staged file on any error.
    pub fn render_with_video_seeking(
        path: &Path,
        pinned: &File,
        writer: File,
        profile: Profile,
        options: AnalyzeOptions,
        cancel: Arc<AtomicBool>,
        progress: impl FnMut(bool, u64, Option<u64>, usize),
    ) -> Result<Self, Error> {
        render_impl::<true>(path, pinned, writer, profile, options, cancel, progress)
    }
}

fn render_impl<const SEEK: bool>(
    path: &Path,
    pinned: &File,
    writer: File,
    profile: Profile,
    options: AnalyzeOptions,
    cancel: Arc<AtomicBool>,
    mut progress: impl RenderProgress,
) -> Result<Receipt, Error> {
    let input = pinned.metadata()?;
    let output = writer.metadata()?;
    if (input.dev(), input.ino()) == (output.dev(), output.ino()) {
        return Err(Error::Invalid("render output aliases input"));
    }
    let source = Input::pinned(Some(path.to_owned()), pinned.try_clone()?)?;
    let (report, selection) = scan(
        &source,
        profile.preserve_container.then_some(profile.container),
        options,
        &cancel,
        Instant::now(),
        |_| Ok(()),
        |_, samples, estimate, cuts| progress.analyzing(samples, estimate, cuts),
    )?;
    let index = report
        .video
        .ok_or(Error::Invalid("render requires video"))?;
    let plan = report.analysis.plan();
    progress.analyzed(&report.analysis);
    let candidates = profile.candidates()?;
    let mut input = source.demux(cancel.clone())?;
    selection.validate(&input)?;

    let (num, den) = report.time_base;
    let audio_origin = TimeBase::new(num as u32, den as u32)
        .and_then(|tb| tb.rescale_floor(report.origin_pts, TimeBase::new(1, 720_000)?))
        .ok_or(Error::Invalid("audio origin overflow"))?;
    let mut attempt = Err(Error::Invalid("no compatible video encoder"));
    'profile: for candidate in candidates {
        for hardware_decode in [true, false] {
            if hardware_decode && candidate.device.is_none() {
                continue;
            }
            let images = source.demux(cancel.clone())?;
            selection.validate(&images)?;
            let config = crate::video::Config {
                encoder_name: candidate.video,
                // Only HEVC MP4 (both sample entries) needs packet-derived hvcC.
                global_header: candidate.tag.is_none(),
                device: candidate.device.as_deref(),
                hardware_decode,
                seek: SEEK,
            };
            match Video::new(images, index, plan, audio_origin, config, cancel.clone()) {
                Ok(video) => {
                    attempt = Ok((video, candidate));
                    break 'profile;
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => attempt = Err(e),
            }
        }
    }
    let (mut video, profile) = attempt?;
    let resident = video.resident();
    let common = audio_origin.min(video.first_pts());

    // Round once to the nearest audio sample. All subsequent audio PTS are sample counts.
    let offset = i64::try_from((i128::from(audio_origin) - i128::from(common) + 7) / 15)
        .map_err(|_| Error::Invalid("invalid audio start"))?;
    let mut audio = Audio::new(profile.audio, offset)?;
    let verify = (profile.format == "mp4" && offset != 0)
        .then(|| writer.try_clone())
        .transpose()?;
    let mut mux = Mux::new(
        writer,
        &profile,
        video.encoder(),
        &audio.encoder,
        cancel.clone(),
    )?;
    progress.rendering(0, &report.analysis, &profile);
    let mut trim = Trim::default();
    let mut frames = 0;
    let video_clock = mux.video_time_base();
    let mut next_packet = || video.next_packet(common, video_clock);
    let mut next = next_packet()?;
    if next.is_none() {
        return Err(Error::Invalid("no representable video frames"));
    }
    let mut schedule = |packet: ff::Packet| -> Result<(), Error> {
        let dts = i128::from(packet.dts().ok_or(Error::Invalid("missing audio DTS"))?) * 15;
        while let Some(v) = &next {
            if i128::from(v.dts().ok_or(Error::Invalid("missing video DTS"))?) > dts {
                break;
            }
            mux.write(true, next.take().unwrap())?;
            frames += 1;
            next = next_packet()?;
        }
        mux.write(false, packet)
    };
    let mut next_update = 4800;
    let (pts, _, decoder, _) = stream_pcm(
        Some(&source),
        &mut input,
        &selection,
        options.rnnoise,
        &cancel,
        Instant::now(),
        |chunk| {
            trim.consume(plan, chunk, &cancel, |pcm| {
                #[cfg(test)]
                crate::video::seek_tests::observe_pcm(pcm);
                audio.push(pcm, &mut schedule)
            })?;
            if trim.position >= next_update {
                progress.rendering(trim.position, &report.analysis, &profile);
                next_update = trim.position + 4800;
            }
            Ok(())
        },
    )?;
    audio.finish(&mut schedule)?;
    if pts != report.origin_pts
        || decoder != report.decoder
        || trim.observed != report.analysis.samples()
        || trim.position != report.analysis.extent()
        || audio.sent != plan.kept_samples()
    {
        return Err(Error::Invalid("render audio diverged from analysis"));
    }
    while let Some(packet) = next {
        mux.write(true, packet)?;
        frames += 1;
        next = next_packet()?;
    }
    let samples = audio.sent;
    let video_seeks = video.seeks();
    drop((video, audio, input));
    let identity = mux.finish()?;
    if let Some(file) = verify {
        verify_delayed_audio(file, offset, samples, &cancel)?;
    }
    source.verify()?;
    Ok(Receipt {
        identity,
        profile,
        resident,
        report,
        frames,
        video_seeks,
        samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Codec, Container, Hardware};
    use std::fs;

    fn check_alias(hard_link: bool) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        let contents = b"preserve these bytes";
        fs::write(&path, contents).unwrap();
        let pinned = File::open(&path).unwrap();
        let output = if hard_link {
            let alias = dir.path().join("alias");
            fs::hard_link(&path, &alias).unwrap();
            alias
        } else {
            path.clone()
        };

        for render in [render, Receipt::render_with_video_seeking] {
            let writer = File::options().write(true).open(&output).unwrap();
            let result = render(
                &path,
                &pinned,
                writer,
                Profile {
                    preserve_container: false,
                    container: Container::Mkv,
                    codec: Codec::Auto,
                    hardware: Hardware::Off,
                    device: None,
                    tag: None,
                },
                AnalyzeOptions::default(),
                Arc::new(AtomicBool::new(false)),
                |_, _, _, _| panic!("unexpected render progress"),
            );
            assert!(matches!(
                result,
                Err(Error::Invalid("render output aliases input"))
            ));
            assert_eq!(fs::read(&path).unwrap(), contents);
        }
    }

    #[test]
    fn rejects_direct_input_writer() {
        check_alias(false);
    }

    #[test]
    fn rejects_hard_link_input_writer() {
        check_alias(true);
    }
}
