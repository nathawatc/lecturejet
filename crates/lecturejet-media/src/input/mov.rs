//! libavformat 60–62 applies MOV start edits but can omit the final discard.
//! Read only the selected track's presentation edit, never the sample tables.
use super::{Cursor, Error, Input, Ordering, Seek, SeekFrom, ff};
use mp4_atom::{Elst, Header, Mvhd, ReadFrom, Tkhd};
use std::{ops::Range, sync::atomic::AtomicBool};

const INVALID: Error = Error::Invalid("invalid MOV edit metadata");

struct Atoms<'a> {
    reader: Cursor,
    cancel: &'a AtomicBool,
}

impl Atoms<'_> {
    fn find(&mut self, mut range: Range<u64>, kind: &[u8; 4]) -> Result<Option<Range<u64>>, Error> {
        while range.start < range.end {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            self.reader.seek(SeekFrom::Start(range.start))?;
            let header = Header::read_from(&mut self.reader).map_err(|_| INVALID)?;
            let body = self.reader.offset;
            let end = match header.size {
                Some(size) => body.checked_add(size as u64).ok_or(INVALID)?,
                None => range.end,
            };
            if body > end || end > range.end {
                return Err(INVALID);
            }
            if header.kind == kind.into() {
                return Ok(Some(range.start..end));
            }
            range.start = end;
        }
        Ok(None)
    }

    fn children(&mut self, range: Range<u64>) -> Result<Range<u64>, Error> {
        self.reader.seek(SeekFrom::Start(range.start))?;
        Header::read_from(&mut self.reader).map_err(|_| INVALID)?;
        Ok(self.reader.offset..range.end)
    }

    fn leaf<T: ReadFrom>(&mut self, parent: Range<u64>, kind: &[u8; 4]) -> Result<T, Error> {
        use std::io::Read;
        let span = self.find(parent, kind)?.ok_or(INVALID)?;
        let len = span.end - span.start;
        // Fixed-size mvhd/tkhd and at most two elst entries, including v1.
        if len > 256 {
            return Err(INVALID);
        }
        self.reader.seek(SeekFrom::Start(span.start))?;
        T::read_from(&mut self.reader.by_ref().take(len)).map_err(|_| INVALID)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Edit {
    scale: u32,
    delay: u64,
    duration: u64,
}

impl Edit {
    fn parse(scale: u32, list: Elst) -> Result<Self, Error> {
        let (delay, media) = match list.entries.as_slice() {
            [media] => (0, media),
            [empty, media] if empty.media_time.is_none() => (empty.segment_duration, media),
            _ => return Err(Error::Invalid("unsupported MOV audio edit sequence")),
        };
        if scale == 0
            || media.media_time.is_none()
            || media.segment_duration == 0
            || media.media_rate != 1.into()
        {
            return Err(INVALID);
        }
        Ok(Self {
            scale,
            delay,
            duration: media.segment_duration,
        })
    }

    // FFmpeg already applied media_time. Validate the presentation origin and
    // intersect only the last decoded frame, before resampler delay or RNNoise.
    pub fn retained(
        self,
        first: i64,
        pts: i64,
        tb: ff::Rational,
        rate: u32,
        count: usize,
    ) -> Result<usize, Error> {
        let scale = i128::from(self.scale);
        let tick = i128::from(tb.0) * scale;
        let den = i128::from(tb.1);
        if (i128::from(first) * tick - i128::from(self.delay) * den).abs() >= tick {
            return Err(Error::Invalid("MOV audio edit onset mismatch"));
        }
        let remaining =
            i128::from(self.duration) * den - (i128::from(pts) - i128::from(first)) * tick;
        if remaining <= 0 {
            return Err(Error::Invalid("audio beyond MOV presentation edit"));
        }
        let divisor = scale * den;
        let samples = remaining
            .checked_mul(i128::from(rate))
            .and_then(|n| n.checked_add(divisor / 2))
            .ok_or(INVALID)?
            / divisor;
        if samples == 0 {
            return Err(INVALID);
        }
        Ok(samples.min(count as i128) as usize)
    }
}

impl Input {
    pub(crate) fn audio_edit(
        &self,
        input: &ff::format::context::Input,
        track: &ff::Stream<'_>,
        cancel: &AtomicBool,
    ) -> Result<Option<Edit>, Error> {
        if ff::format::version() >> 16 >= 63
            || track.parameters().id() != ff::codec::Id::AAC
            || !input.format().name().split(',').any(|name| name == "mov")
        {
            return Ok(None);
        }
        let mut atoms = Atoms {
            reader: self.cursor(),
            cancel,
        };
        let movie = atoms.find(0..self.identity.size, b"moov")?.ok_or(INVALID)?;
        let movie = atoms.children(movie)?;
        let header: Mvhd = atoms.leaf(movie.clone(), b"mvhd")?;
        let mut rest = movie;
        while let Some(span) = atoms.find(rest.clone(), b"trak")? {
            rest.start = span.end;
            let body = atoms.children(span)?;
            let tkhd: Tkhd = atoms.leaf(body.clone(), b"tkhd")?;
            if tkhd.track_id != track.id() as u32 {
                continue;
            }
            let Some(edts) = atoms.find(body, b"edts")? else {
                return Ok(None);
            };
            let edits = atoms.children(edts)?;
            return Edit::parse(header.timescale, atoms.leaf(edits, b"elst")?).map(Some);
        }
        Err(Error::Invalid("selected MOV audio track not found"))
    }
}
