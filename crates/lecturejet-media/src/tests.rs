use super::*;
use crate::audio::scan_samples;
use crate::domain::{PresentationOffset, TimestampMapper};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use lecturejet_core::SAMPLE_RATE;

#[test]
fn timestamp_mapping_preserves_offsets_and_rounds_later_on_ties() {
    let mapper = TimestampMapper::new(PresentationOffset::from_nanos(1_000_000_000));
    assert_eq!(mapper.map(1_250_000_000), Some(250_000_000));
    assert_eq!(mapper.sample_index(1_250_000_000), Some(12_000));
    assert_eq!(mapper.sample_index(999_999_999), None);
    assert_eq!(
        TimestampMapper::new(PresentationOffset::from_nanos(0)).sample_index(10_416_666),
        Some(500)
    );
}

#[test]
fn cancel_token_is_signal_only() {
    let token = CancelToken::new();
    assert!(!token.is_cancelled());
    token.cancel();
    assert!(token.is_cancelled());
}

struct RecordedChunk {
    start: lecturejet_core::SampleIndex48k,
    len: usize,
    discont: bool,
}

#[derive(Default)]
struct Collector {
    chunks: Vec<RecordedChunk>,
}
impl PcmConsumer for Collector {
    fn consume(&mut self, chunk: AudioChunk<'_>) -> Result<(), MediaError> {
        self.chunks.push(RecordedChunk {
            start: chunk.start(),
            len: chunk.samples().len(),
            discont: chunk.is_discontinuous(),
        });
        Ok(())
    }
}

#[test]
fn real_wav_discovery_and_bounded_scan_preserve_sample_identity() {
    let path = std::env::temp_dir().join(format!("lecturejet-media-{}.wav", std::process::id()));
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36u32 + 960).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&960u32.to_le_bytes());
    for i in 0..480u16 {
        bytes.extend_from_slice(&i.to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    let runtime = Runtime::initialize().unwrap();
    let discovery = runtime.discover(&path).unwrap();
    assert_eq!(discovery.audio.len(), 1);
    assert_eq!(discovery.video_streams, 0);
    let token = CancelToken::new();
    let mut collector = Collector::default();
    let receipt = runtime
        .scan_audio(&discovery, AudioMode::Mono, &token, &mut collector)
        .unwrap();
    assert_eq!(receipt.samples, 480);
    assert!(receipt.buffers > 0);
    assert_eq!(collector.chunks.first().unwrap().start.as_u64(), 0);
    assert_eq!(
        collector.chunks.iter().map(|c| c.len as u64).sum::<u64>(),
        480
    );

    let token = CancelToken::new();
    let mut denoised = Collector::default();
    let denoise = runtime.scan_audio(&discovery, AudioMode::DenoisedMono, &token, &mut denoised);
    if gst::ElementFactory::find("audiornnoise").is_some() {
        let receipt = denoise.unwrap();
        assert_eq!(receipt.samples, 480);
        assert_eq!(
            denoised.chunks.iter().map(|c| c.len as u64).sum::<u64>(),
            480
        );
        assert_eq!(denoised.chunks.first().unwrap().start.as_u64(), 0);
    } else {
        assert_eq!(denoise, Err(MediaError::RequestedDenoiserUnavailable));
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn contiguous_container_pts_jitter_snaps_without_breaking_real_discontinuities() {
    use crate::audio::align_audio_sample_start;

    // Matroska 1 ms quantization on 1024-sample AAC frames (21.333 ms -> 21 ms = 1008 samples).
    assert_eq!(
        align_audio_sample_start(Some(1_008), 1_024, false),
        Ok(1_024)
    );
    assert_eq!(
        align_audio_sample_start(Some(1_040), 1_024, false),
        Ok(1_024)
    );
    // Real forward gap beyond jitter tolerance is preserved.
    assert_eq!(
        align_audio_sample_start(Some(1_500), 1_024, false),
        Ok(1_500)
    );
    // Real backward jump beyond jitter tolerance or on DISCONT is rejected.
    assert_eq!(
        align_audio_sample_start(Some(500), 1_024, false),
        Err(MediaError::TimestampDiscontinuity)
    );
    assert_eq!(
        align_audio_sample_start(Some(1_008), 1_024, true),
        Err(MediaError::TimestampDiscontinuity)
    );
    // Missing intermediate PTS stays contiguous.
    assert_eq!(align_audio_sample_start(None, 1_024, true), Ok(1_024));
}

#[test]
fn normalized_gap_is_reported_without_joining_sample_runs() {
    gst::init().unwrap();
    let pipeline = gst::Pipeline::new();
    let source = gst::ElementFactory::make("appsrc")
        .property("format", gst::Format::Time)
        .build()
        .unwrap();
    let sink = gst::ElementFactory::make("appsink")
        .property("emit-signals", false)
        .property("max-buffers", 8u32)
        .property("drop", false)
        .build()
        .unwrap();
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("layout", "interleaved")
        .field("rate", SAMPLE_RATE as i32)
        .field("channels", 1i32)
        .build();
    source.set_property("caps", &caps);
    pipeline.add_many([&source, &sink]).unwrap();
    source.link(&sink).unwrap();
    let appsrc = source.downcast::<gst_app::AppSrc>().unwrap();
    let appsink = sink.downcast::<gst_app::AppSink>().unwrap();
    pipeline.set_state(gst::State::Playing).unwrap();
    for (pts, discont) in [(0u64, false), (20_000_000, true)] {
        let mut buffer = gst::Buffer::with_size(480 * 4).unwrap();
        {
            let buffer = buffer.get_mut().unwrap();
            buffer.set_pts(gst::ClockTime::from_nseconds(pts));
            if discont {
                buffer.set_flags(gst::BufferFlags::DISCONT);
            }
            let mut map = buffer.map_writable().unwrap();
            map.as_mut_slice().fill(0);
        }
        appsrc.push_buffer(buffer).unwrap();
    }
    appsrc.end_of_stream().unwrap();
    let mut collector = Collector::default();
    let receipt = scan_samples(
        &pipeline,
        &appsink,
        &CancelToken::new(),
        &mut collector,
        None,
    )
    .unwrap();
    assert_eq!(receipt.samples, 1_440);
    assert_eq!(collector.chunks.len(), 2);
    assert_eq!(collector.chunks[0].start.as_u64(), 0);
    assert!(collector.chunks[1].discont);
    assert_eq!(collector.chunks[1].start.as_u64(), 960);
    let _ = pipeline.set_state(gst::State::Null);
}
