# LectureJet

LectureJet is a Linux command-line tool that conservatively removes long silence from recorded lectures while preserving speech cadence. The production implementation is a Rust workspace with GStreamer as the sole media integration owner and a staged, durable publication workflow.

## Requirements

- Rust 1.92 or newer
- GStreamer 1.x with the tested base/good/bad plugin set
- Software output plugins for the selected container (`vp8enc`/`opusenc`/`webmmux` or `openh264enc`/`faac`/`mp4mux`)
- Optional `audiornnoise` for `--rnnoise`
- VAAPI is reported and selected only when the corresponding qualified route is available; software rendering remains the safe default

## Build

```bash
make build
./build/lecturejet --help
```

The legacy Go/FFmpeg/C implementation has been removed. The workspace dependency contract is checked by `make architecture-test`.

## Usage

```bash
# Create lecture.out.mp4 without replacing an existing file
lecturejet render lecture.mp4

# Analyze selected audio without creating output
lecturejet analyze lecture.mp4

# Use RNNoise when the GStreamer plugin is installed
lecturejet render lecture.mp4 lecture.mkv --container mkv --rnnoise

# Inspect streams and native plugin availability
lecturejet probe lecture.mp4
lecturejet doctor

# Machine-readable output and shell completion
lecturejet analyze lecture.mp4 --format json
lecturejet completions bash
```

The default detector uses 48 kHz, 10 ms windows, a `-38 dBFS` threshold, 450 ms minimum silence, and a 150 ms safety margin on both sides. Output is staged beside the destination, sealed and synced before publication. Existing destinations are never replaced unless `--force` is supplied; `--in-place` is the explicit source replacement mode.

## Verification

```bash
make architecture-test
make rust-check
make rust-test
make rust-vet
make fmt
```

The locked design and invariant register are in `docs/`. Runtime qualification claims remain dependent on the installed GStreamer/plugin/device tuple and are recorded there rather than inferred from a unit test alone.
