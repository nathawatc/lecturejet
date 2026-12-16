# FFmpeg Software Compatibility — 2026-12-16

Locked `ffmpeg-next` 9.1.0 and `ffmpeg-sys-next` 9.1.1, Linux x86-64,
Rust 1.100.1. Each build used a separate Cargo target directory. For older
releases, `PKG_CONFIG_LIBDIR` and `LD_LIBRARY_PATH` pointed to the matching
shared library prefix; `ldd` verified linkage. System FFmpeg n9.1 generated
and independently decoded the fixtures. No tests were ignored.

| Linked FFmpeg | All-target check | Workspace tests |
| --- | --- | --- |
| 6.1.7 | Pass | 81/81 |
| 7.1.6 | Pass | 81/81 |
| 8.1.4 | Pass | 81/81 |
| n9.1 | Pass | 81/81 |

Commands: `cargo check --workspace --all-targets --locked --offline` and
`cargo test --workspace --locked --offline --no-fail-fast`. Older upstream
builds enabled AAC, ALAC, H.264 and PCM S16LE decoding and AAC, libx264,
libvpx VP8/VP9 and libopus encoding. These results do not qualify older
VAAPI drivers, other distro builds or other releases.

## Resolved Output Failures

The default millisecond MP4 movie clock lost 14 samples in two partial-tail
fixtures. A 720000 Hz clock represents both video ticks and audio samples.
Older AAC encoders reported the valid final duration (590 of 1024 samples
in one fixture) without skip side data. Passing the remaining 434 samples
as discard padding to Matroska when side data is absent restored the exact
decoded length. All seven software render tests pass on all four builds.

## Unresolved MP4/MOV AAC Input

Run `cargo test --locked -p lecturejet-media --test analyze non_default_track_resamples_and_drains`.
Before correction on 6–8 the selected 44.1 kHz stream yields 96967 normalized samples rather
than 96000. This changes the observed extent and the trailing cut. A
single-track reproducer isolates the native behavior from stream selection:

```sh
ffmpeg -v error -f lavfi -i 'sine=d=1:r=44100,apad=pad_dur=1' -c:a aac tail.m4a
```

Reading that same file with `av_read_frame` and inspecting the last packet
with `av_packet_get_side_data(AV_PKT_DATA_SKIP_SAMPLES)` gave the following
values in 1/44100 units. All versions reported stream duration 88200.

| FFmpeg | Final PTS | Packet duration | Discard samples |
| --- | ---: | ---: | ---: |
| 6.1.7 | 88064 | 136 | No side data |
| 7.1.6 | 88064 | 136 | No side data |
| 8.1.4 | 88064 | 1024 | No side data |
| n9.1 | 88064 | 1024 | 888 |

In particular, 8.1.4 does not expose the trim in either the packet duration
or discard metadata. A generic short-packet rule cannot solve this. Capping
PCM at probe duration risks truncating speech on inaccurate metadata and
violates DESIGN §4.2. The approved compatibility path instead uses `mp4-atom` 0.17.1
(MIT OR Apache-2.0, Rust 1.88) for header and leaf decoding. On the older
libraries it walks the pinned file by box size, matches `tkhd` to the
selected stream ID, and reads only bounded leaves. It supports one unit-rate
media edit with an optional leading empty edit. FFmpeg handles the start;
the application checks the observed origin and intersects decoded PCM with
the presentation edit before resampling, rounding to nearest input sample.
It never extends decoded audio. Complex edit lists fail explicitly. Native
staged playback verification does not use this correction.

The selected-track test now yields 96000 samples. An independently generated
48137-sample AAC fixture preserves peaks at samples 123 and 48076 on all four
versions. On real lecture 3.3 all four returned stream 1, origin 0, 42544128
observed samples, 13274880 removed samples and 245 cuts. This is a correctness
comparison, not a timing comparison. The locked workspace also passed on
Rust 1.92.0 with system FFmpeg n9.1.
