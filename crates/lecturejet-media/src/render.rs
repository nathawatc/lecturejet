use crate::{
    AnalyzeOptions, Error, Input, Profile, Report, ResolvedProfile,
    encode::{Audio, Trim},
    ff,
    mux::Mux,
    scan, stream_pcm,
    video::Video,
};
use lecturejet_core::TimeBase;
use std::{
    fs::File,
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

pub fn render(
    path: &Path,
    pinned: &File,
    writer: File,
    profile: Profile,
    options: AnalyzeOptions,
    cancel: Arc<AtomicBool>,
    progress: impl FnMut(bool, u64, Option<u64>, usize),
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
    mut progress: impl FnMut(bool, u64, Option<u64>, usize),
) -> Result<Receipt, Error> {
    let source = Input::pinned(Some(path.to_owned()), pinned.try_clone()?)?;
    let (report, selection) = scan(
        &source,
        options,
        &cancel,
        Instant::now(),
        |_| Ok(()),
        &mut progress,
    )?;
    let index = report
        .video
        .ok_or(Error::Invalid("render requires video"))?;
    let plan = report.analysis.plan();
    let candidates = profile.candidates()?;
    let total = report.analysis.extent();
    let cuts = report.analysis.cuts().len();
    progress(true, 0, Some(total), cuts);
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
    video.set_origin(common);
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
    let mut trim = Trim::default();
    let mut frames = 0;
    let mut next = video.next_packet()?;
    let mut schedule = |packet: ff::Packet| -> Result<(), Error> {
        let dts = i128::from(packet.dts().ok_or(Error::Invalid("missing audio DTS"))?) * 15;
        while let Some(v) = &next {
            if i128::from(v.dts().ok_or(Error::Invalid("missing video DTS"))?) > dts {
                break;
            }
            mux.write(true, next.take().unwrap())?;
            frames += 1;
            next = video.next_packet()?;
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
                progress(true, trim.position, Some(total), cuts);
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
        next = video.next_packet()?;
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
