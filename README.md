# LectureJet

LectureJet is a Rust CLI for Linux that shortens recorded lectures by removing long quiet
intervals. It leaves a margin around speech and applies the same cuts to audio and video.
Use `analyze` to review cuts before rendering. See [DESIGN.md](DESIGN.md) for the design contract.

## Build and Run

Use Rust 1.92 or newer with Cargo, a C compiler and linker, `pkg-config`, Clang/libclang for
bindgen, and matching FFmpeg development headers and shared libraries: `libavformat`,
`libavcodec`, `libavutil`, `libswresample` and `libswscale`. Rendering uses Linux procfs.
VAAPI is optional and needs a working driver and access to a DRM render node.

```sh
cargo build --release --locked
./target/release/lecturejet doctor
./target/release/lecturejet probe lecture.mp4
./target/release/lecturejet analyze lecture.mp4 --dump-cuts
./target/release/lecturejet render lecture.mp4
```

`doctor` reports the linked FFmpeg version, encoders, VAAPI contexts and denoiser. A listed
encoder does not guarantee that a device can use it. LectureJet calls FFmpeg libraries directly;
the workspace tests also need `ffmpeg` and `ffprobe` on `PATH`.

```sh
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
```

## Controls and Scripting

`render` starts a wizard when stdin, stdout and stderr are terminals in text mode. It asks only
about unresolved choices: container, codec, hardware, device and RNNoise. The device menu appears
only for multiple eligible nodes. WebM skips hardware questions. `analyze` prompts only with
`--interactive`. Use `--non-interactive` for scripts. JSON and piped runs never prompt.

```sh
./target/release/lecturejet analyze lecture.mp4 --json --dump-cuts --progress off
./target/release/lecturejet render lecture.mp4 short.mkv --non-interactive --hardware off
./target/release/lecturejet render --help
./target/release/lecturejet completions bash
```

- `--audio-stream` takes an absolute container stream index, not an audio-track ordinal.
- Defaults: `--threshold=-38` dBFS, `--min-silence 450` ms and `--margin 150` ms per side.
  `--rnnoise` enables noise suppression (off by default). It can change which intervals are cut.
- CLI options override `--config FILE`, then wizard choices, then defaults. Use flat TOML with
  `version = 1` and keys such as `video-codec = "h264"`. Replacement flags are CLI-only.
- Results go to stdout (`--json` for schema-versioned JSON). Prompts, diagnostics and progress
  go to stderr. Choose `--progress auto|plain|off`.

## Media and Output Profiles

Use local regular files, not URLs, pipes or playlists. Inputs include MP4/MOV, Matroska, WebM,
MPEG-TS and WAV. Analysis needs audio only. Rendering requires video and audio and writes one
video stream and one 48 kHz mono audio stream. Available codecs depend on the linked FFmpeg build.

| Output | `--video-codec` | Video encoder | Audio encoder |
| --- | --- | --- | --- |
| MP4, MKV | `h264` | `h264_vaapi` or `libx264` | `aac` |
| MP4, MKV | `hevc` | `hevc_vaapi` only | `aac` |
| WebM | `auto` or `vp8` | `libvpx` | `libopus` |
| WebM | `vp9` | `libvpx-vp9` | `libopus` |

For MP4 and MKV, `--video-codec auto --hardware prefer` tries VAAPI HEVC, VAAPI H.264,
then software H.264. `require` excludes software encoding; `off` excludes VAAPI.
`--vaapi-device` pins a device and rules out software encoding. VAAPI encoding may use
GPU-resident frames or software decoding with upload. WebM is software-only.
`--hevc-tag hev1|hvc1` requires explicit MP4 HEVC; the default tag is `hev1`.

## Publication and Cancellation

Without an output path, `render` writes `<stem>.out.<extension>` beside the input (default MP4).
An explicit `.mp4`, `.mkv` or `.webm` suffix selects the container and must agree with
`--container`. Use `--force` to replace a different file. To replace the input, use `--in-place`
without an output path or `--force`. Interactive in-place renders require confirmation.

LectureJet finalizes and syncs a private stage beside the destination, rechecks the input and
publishes by atomic rename. SIGINT and SIGTERM request cooperative cancellation; native calls
may delay it. Cancellation before commit leaves the destination unchanged. Once commit wins,
LectureJet finishes cleanup and reports the outcome. Crashes can leave private stages behind.
Avoid concurrent edits to the input or destination.

Exit codes: `0` success, `1` workflow or media error, `2` usage or configuration error,
`3` **output visible** with a sync or cleanup warning, `130` cancelled or declined.

## Qualification and Limitations

- [FFmpeg software tests](benchmarks/ffmpeg.md): linked versions 6.1.7, 7.1.6, 8.1.4 and n9.1
  each passed 81/81 tests on Linux x86-64. System n9.1 tools generated and independently decoded
  the fixtures. These results do not qualify other builds or drivers.
- Hardware qualification is limited to a single GPU. **Multi-GPU selection is unverified.**
- CLI renders decode video linearly. Gap seeking is opt-in through the media API only.
- The older FFmpeg AAC correction rejects complex MP4/MOV edit lists. If delayed MP4 audio
  fails playback verification, try MKV instead.
- [Release measurements and commands](benchmarks/release.md) compare the pinned Go baseline,
  Rust, and linear versus opt-in seeking. See also the [prototype gate](benchmarks/gate0.md)
  and [RNNoise listening evidence](benchmarks/rnnoise.md).
- Frame pools and application queues are bounded. FFmpeg's native container indexes can grow
  with packet count, especially for conventional MP4; total process RSS is not constant.

## Licensing

LectureJet is released under the [Unlicense](LICENSE). Dependencies retain their own licenses.
`mp4-atom` 0.17.1 (MIT OR Apache-2.0) reads MP4/MOV edit metadata for older FFmpeg versions.
Before redistributing binaries, review the Rust dependencies and the exact dynamically linked
[FFmpeg build](https://ffmpeg.org/legal.html). FFmpeg licensing depends on configuration;
GPL components such as `libx264` change the applicable terms.
