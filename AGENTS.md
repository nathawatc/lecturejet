# LectureJet

LectureJet removes silence conservatively from recorded lectures on Linux. Follow
[DESIGN.md](DESIGN.md) for the implementation contract. Preserve quiet speech and intentional
pauses before optimizing cut duration or throughput.

## Workspace Ownership

- `crates/lecturejet-core`: pure Rust detector, sample clock, edit plan and timeline mapping.
  Keep this package testable without FFmpeg, filesystem access or CLI types.
- `crates/lecturejet-media`: native FFmpeg probing, decoding, resampling, RNNoise, rendering,
  VAAPI and muxing. Use `ffmpeg-next` and its generated bindings, not production subprocesses.
  Keep `unsafe` denied except in narrow, reviewed FFI adapters with explicit ownership rules.
- `crates/lecturejet`: Clap CLI, configuration, wizard, progress, workflow, cancellation and
  publication. Keep stdout for requested results and stderr for prompts, progress and errors.
  Never prompt in JSON or non-interactive runs.

## Invariants

- Pin the input identity. Give independent readers independent cursors. Analyze only the selected
  audio stream after probing. Stream bounded chunks, reuse buffers and propagate read errors.
- Use half-open intervals on the 48 kHz sample clock. Account for priming, padding, resampling
  and denoiser delay exactly once. Drain at EOF and test onset and tail, not just total duration.
- Keep audio continuous through cuts. Map both lanes through the same kept-prefix clock. Select
  video by presentation interval overlap, not frame index or DTS. Compare seeks against linear
  rendering before enabling them.
- Preflight the actual codec and device. Respect explicit selections and never silently switch
  encoders mid-render. Software upload is not GPU-resident decoding. Bound queues and frame pools.
- Stage privately beside the destination. Check trailer, flush, close, sync and input identity
  before atomic publication. Require explicit replacement authorization; otherwise use atomic
  no-replace. Arbitrate cancellation once at commit and report post-commit durability failures.

## Verification

Use Rust 2024 (MSRV 1.92). Keep `Cargo.lock` under version control and update dependencies
explicitly. Native builds need a C toolchain, pkg-config, libclang and FFmpeg development files
for avformat, avcodec, avutil, swresample and swscale.

- `make test-core` runs the independent core tests without FFmpeg.
- `make verify` runs all-target checks, workspace tests including media fixtures, formatting
  checks, Clippy with warnings denied, rumdl and the release build. `make fmt` applies rustfmt.
- `make wizard` builds `target/release/lecturejet` and runs `python3 scripts/qualify_wizard.py`
  on Linux pseudo-terminals. Use the default Cargo target directory for qualification scripts.
- **Manual only:** after `make build`, run `python3 scripts/qualify_vaapi.py --run` only with
  explicit user approval on a single-GPU host using `/dev/dri/renderD128`. Exit 77 is a skip,
  not a pass. Never run this in CI or infer multi-GPU or zero-copy qualification from it.
- Benchmark a fresh release build on representative lectures. Record commands, raw measurements,
  wall and CPU time, peak RSS, codec and device. Check speech and timing before accepting speedups.

[Software qualification](benchmarks/ffmpeg.md) covered **linked libraries** from FFmpeg 6.1.7,
7.1.6, 8.1.4 and 9.1. The **system 9.1** `ffmpeg` and `ffprobe` tools generated and inspected
fixtures throughout. Keep those tools on `PATH` even when testing older libraries. Isolate each
library build in a separate Cargo target directory and verify linkage with `ldd`. These results
do not qualify older fixture tools, other releases or hardware drivers.

Codeberg Woodpecker runs the core on the MSRV and the software checks on Arch Linux with the
9.1 fixture tools. It does not repeat the historical library matrix or hardware qualification.
