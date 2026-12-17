# LectureJet

A Rust CLI for Linux that shortens recorded lectures by removing quiet intervals.

## Requirements

- Rust 1.92 or newer
- `pkg-config`
- Clang/libclang for bindgen
- Matching FFmpeg development headers and shared libraries:
  - `libavformat`
  - `libavcodec`
  - `libavutil`
  - `libswresample`
  - `libswscale`
  - Rendering uses Linux procfs
- VAAPI (optional)

### Build from Source

```sh
cargo build --release --locked
cargo test --workspace --locked
```

## Usage

```sh
lecturejet --help
lecturejet render --help
lecturejet analyze --help
```

CLI options override the configuration file. The wizard asks only about unresolved choices.
You can authorize file replacement only on the command line.

For scripts, use `--json` or `--non-interactive`. JSON and piped runs never prompt. Results go
to stdout; prompts, diagnostics and progress go to stderr. Render exit code `3` means the output
was published, but a durability, cleanup or reporting step failed. Inspect the output before
retrying, especially with `--in-place`.

## Media and Output Profiles

Use local regular files, not URLs, pipes or playlists. Inputs include MP4/MOV, Matroska, WebM,
MPEG-TS and WAV.

Analysis needs audio only. Rendering requires video and audio and writes one
video stream and one 48 kHz mono audio stream. Available codecs depend on the linked FFmpeg build.

| Output | `--video-codec` | Video encoder | Audio encoder |
| --- | --- | --- | --- |
| MP4, MKV | `h264` | `h264_vaapi` or `libx264` | `aac` |
| MP4, MKV | `hevc` | `hevc_vaapi` only | `aac` |
| WebM | `auto` or `vp8` | `libvpx` | `libopus` |
| WebM | `vp9` | `libvpx-vp9` | `libopus` |

## Licensing

LectureJet is released under the [Unlicense](LICENSE). Dependencies retain their own licenses.
`mp4-atom` 0.17.1 (MIT OR Apache-2.0) reads MP4/MOV edit metadata for older FFmpeg versions.
Before redistributing binaries, review the Rust dependencies and the exact dynamically linked
[FFmpeg build](https://ffmpeg.org/legal.html). FFmpeg licensing depends on configuration
