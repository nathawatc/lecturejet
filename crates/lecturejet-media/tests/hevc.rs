use ffmpeg_next as ff;
use lecturejet_media::{Codec, Container, Hardware, HevcTag, Profile, render};
use mp4_atom::{Atom, Hvcc};
use std::{fs::File, path::Path, process::Command};

fn run(command: &mut Command) -> Vec<u8> {
    let output = command.output().unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn check_video(path: &Path, tag: HevcTag) -> (Vec<Vec<u8>>, Vec<u8>) {
    let name = run(Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_tag_string",
            "-of",
            "csv=p=0",
        ])
        .arg(path));
    assert_eq!(name, format!("{}\n", tag.name()).as_bytes());

    let mut input = ff::format::input(path).unwrap();
    let stream = input.streams().best(ff::media::Type::Video).unwrap();
    let index = stream.index();
    assert_eq!(stream.time_base(), ff::Rational(1, 720_000));
    let context = ff::codec::Context::from_parameters(stream.parameters()).unwrap();
    let config = Hvcc::decode_body(&mut context.extradata().unwrap()).unwrap();
    assert_eq!(config.configuration_version, 1);
    assert_eq!(config.length_size_minus_one, 3);
    let mut sets = Vec::new();
    for kind in 32..=34 {
        let array = config
            .arrays
            .iter()
            .find(|a| a.nal_unit_type == kind)
            .unwrap();
        if tag == HevcTag::Hvc1 {
            assert!(array.completeness);
        }
        assert!(!array.nalus.is_empty());
        for nal in &array.nalus {
            assert!(nal.len() > 2 && nal[0] >> 1 & 63 == kind);
            sets.push(nal.clone());
        }
    }

    // The first hev1 access unit is the independent source of actual VPS/SPS/PPS.
    let mut in_band = Vec::new();
    let mut frames = 0;
    loop {
        let mut packet = ff::Packet::empty();
        match packet.read(&mut input) {
            Err(ff::Error::Eof) => break,
            result => result.unwrap(),
        }
        if packet.stream() != index {
            continue;
        }
        assert_eq!(packet.pts(), Some(frames * 28_800));
        assert_eq!(packet.dts(), packet.pts());
        assert_eq!(packet.duration(), 28_800);
        if frames == 0 || tag == HevcTag::Hvc1 {
            let mut data = packet.data().unwrap();
            while !data.is_empty() {
                let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
                let nal = &data[4..4 + size];
                if matches!(nal[0] >> 1 & 63, 32..=34) {
                    in_band.push(nal.to_vec());
                }
                data = &data[4 + size..];
            }
        }
        frames += 1;
    }
    assert_eq!(frames, 125);
    match tag {
        HevcTag::Hev1 => assert_eq!(sets, in_band),
        HevcTag::Hvc1 => assert!(in_band.is_empty()),
    }
    let hashes = run(Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-hwaccel", "none", "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-enc_time_base:v",
            "demux",
            "-f",
            "framemd5",
            "-",
        ]));
    assert_eq!(
        std::str::from_utf8(&hashes)
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("0,"))
            .count(),
        125
    );
    (sets, hashes)
}

#[test]
#[ignore = "requires explicit approval on a single-GPU HEVC VAAPI host"]
fn hevc_mp4_uses_encoded_parameter_sets() {
    assert!(std::env::var_os("CI").is_none());
    let [device]: [_; 1] = lecturejet_media::devices().try_into().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("source.mp4");
    run(Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=25:duration=5",
            "-f",
            "lavfi",
            "-i",
            "sine=sample_rate=48000:duration=5",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
        ])
        .arg(&input));
    let encode = |tag: HevcTag| {
        let path = dir.path().join(format!("{}.mp4", tag.name()));
        let profile = Profile {
            container: Container::Mp4,
            preserve_container: false,
            codec: Codec::Hevc,
            hardware: Hardware::Require,
            device: Some(device.clone()),
            tag: Some(tag),
        };
        render(
            &input,
            &File::open(&input).unwrap(),
            File::create(&path).unwrap(),
            profile,
            Default::default(),
            Default::default(),
            |_, _, _, _| {},
        )
        .unwrap();
        check_video(&path, tag)
    };
    let (sets, frames) = encode(HevcTag::Hev1);
    let (other_sets, other_frames) = encode(HevcTag::Hvc1);
    assert_eq!(sets, other_sets);
    assert!(
        frames == other_frames,
        "decoded HEVC frames or timestamps differ"
    );
}
