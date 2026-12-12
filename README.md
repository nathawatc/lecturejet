# LectureJet

A Linux CLI tool that removes long silence from recorded lectures while preserving speech cadence.

## Requirements

- Rust 1.92 or newer
- GStreamer 1.x with the tested base/good/bad plugin set
- Software output plugins for the selected container (`vp8enc`/`opusenc`/`webmmux` or `openh264enc`/`faac`/`mp4mux`)
- Optional `audiornnoise` for `--rnnoise`
- Optional VAAPI for hardware-accelerated encoding

## Build

```sh
cargo build --release
```

## Usage

```sh
lecturejet --help
```

The default detector uses 48 kHz, 10 ms windows, a `-38 dBFS` threshold, 450 ms minimum silence, and
a 150 ms safety margin on both sides.

Output is staged beside the destination, sealed and synced before publication. Existing destinations
are never replaced unless `--force` is supplied; `--in-place` is the explicit source replacement
mode.
