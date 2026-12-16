use crate::{
    Error, Input, Report,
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

#[derive(Clone, Copy, Debug)]
pub enum Profile {
    Mp4,
    Matroska,
    Vp8,
    Vp9,
}

impl Profile {
    pub fn names(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Mp4 => ("mp4", "libx264", "aac"),
            Self::Matroska => ("matroska", "libx264", "aac"),
            Self::Vp8 => ("webm", "libvpx", "libopus"),
            Self::Vp9 => ("webm", "libvpx-vp9", "libopus"),
        }
    }
}

pub struct Receipt {
    pub identity: (u64, u64, u64),
    pub report: Report,
    pub frames: u64,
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
    stream: Option<usize>,
    rnnoise: bool,
    cancel: Arc<AtomicBool>,
) -> Result<Receipt, Error> {
    let source = Input::pinned(Some(path.to_owned()), pinned.try_clone()?)?;
    let (report, selection) = scan(
        &source,
        stream,
        rnnoise,
        &cancel,
        Instant::now(),
        |_| Ok(()),
    )?;
    let index = report
        .video
        .ok_or(Error::Invalid("render requires video"))?;
    let plan = report.analysis.plan();
    let (format, vcodec, acodec) = profile.names();
    let mut input = source.demux(cancel.clone())?;
    selection.validate(&input)?;
    let images = source.demux(cancel.clone())?;
    selection.validate(&images)?;
    let (num, den) = report.time_base;
    let audio_origin = TimeBase::new(num as u32, den as u32)
        .and_then(|tb| tb.rescale_floor(report.origin_pts, TimeBase::new(1, 720_000)?))
        .ok_or(Error::Invalid("audio origin overflow"))?;
    let mut video = Video::new(
        images,
        index,
        plan,
        audio_origin,
        vcodec,
        true,
        cancel.clone(),
    )?;
    let common = audio_origin.min(video.first_pts());
    video.set_origin(common);
    // Round once to the nearest audio sample. All subsequent audio PTS are sample counts.
    let offset = i64::try_from((i128::from(audio_origin) - i128::from(common) + 7) / 15)
        .map_err(|_| Error::Invalid("invalid audio start"))?;
    let mut audio = Audio::new(acodec, offset)?;
    let verify = (format == "mp4" && offset != 0)
        .then(|| writer.try_clone())
        .transpose()?;
    let mut mux = Mux::new(
        writer,
        format,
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
    let (pts, _, decoder, _) = stream_pcm(
        &mut input,
        &selection,
        rnnoise,
        &cancel,
        Instant::now(),
        |chunk| trim.consume(plan, chunk, &cancel, |pcm| audio.push(pcm, &mut schedule)),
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
    drop((video, audio, input));
    let identity = mux.finish()?;
    if let Some(file) = verify {
        verify_delayed_audio(file, offset, samples, &cancel)?;
    }
    source.verify()?;
    Ok(Receipt {
        identity,
        report,
        frames,
        samples,
    })
}
