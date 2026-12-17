# LectureJet

Preserve quiet speech and intentional pauses before optimizing cut duration or throughput.
[README.md](README.md) owns user-facing behavior and build prerequisites. `Cargo.toml` owns the
edition and MSRV. Keep `Cargo.lock` tracked and update dependencies explicitly.

## Workspace Boundaries

- `crates/lecturejet-core`: pure Rust detection, sample clock, edit plans and timeline mapping.
  No filesystem, CLI types or FFmpeg. Test independently of native libraries.
- `crates/lecturejet-media`: probing, decoding, resampling, RNNoise, rendering, VAAPI and muxing.
  Use `ffmpeg-next` and its generated bindings, not production subprocesses. Deny `unsafe` except
  in narrow FFI adapters with explicit ownership and lifetime rules.
- `crates/lecturejet`: Clap, configuration, wizard, progress, cancellation and publication.
  Keep diagnostics off stdout. Never prompt in JSON or non-interactive runs.

## Correctness and Resource Limits

- Pin the regular input file and give each reader an independent cursor. After discovery, analyze
  only the selected audio stream. Propagate read errors; never treat an error as EOF.
- Use half-open intervals on the 48 kHz clock. Anchor 480-sample RMS windows to the signal, not
  decoder buffers. Preserve deterministic f64 accumulation across partitions. Unknown gaps are
  not silence. Keep the seven-day extent and 100,000-cut limits.
- Account for priming, padding, resampling and RNNoise delay exactly once. Drain at EOF. Check
  onset and tail, not just length. Never truncate PCM to advisory probe duration. Apply validated
  MOV edit trimming before resampling, never to native playback checks of staged output.
  Reject delayed AAC MP4 if timing fails verification; recommend MKV instead of adding silence.
- Keep audio continuous through cuts. Map both lanes through the same kept-prefix clock. Select
  video by presentation interval overlap, not frame index or DTS. Keep the CLI linear until
  seeking matches linear output and shows a repeatable benefit on real lectures.
- Preflight the actual codec and device. Honor explicit selections; never switch encoders during
  rendering. Distinguish software upload from resident decode. Stream bounded chunks and reuse
  buffers. Only native container indexes may grow with packet count; measure their RSS cost.
- Stage privately beside the destination. Check trailer, flush, close, sync and input identity
  before atomic publication. Require explicit replacement authorization; otherwise use atomic
  no-replace. Arbitrate cancellation once at commit and report post-commit durability failures.

## Verification

Use [format-code](.agents/skills/format-code/SKILL.md) for style and
[verify-changes](.agents/skills/verify-changes/SKILL.md) for tests and performance comparisons.
[GitHub Actions](.github/workflows/ci.yml) defines the automated checks.

Historical software tests passed with **linked** FFmpeg 6.1.7, 7.1.6, 8.1.4 and 9.1. The fixture
**tools** were always 9.1. This does not qualify older tools, other releases or hardware drivers.
Run VAAPI tests only with explicit approval on a single-GPU host, never in CI.
Resident frames do not prove physical zero-copy.

## Performance Baseline

These historical measurements used three real lectures, not permanent test fixtures. For future
comparisons, run both Rust revisions on the same available recordings with identical settings.
Do not use these times as CI thresholds.

Release `f650689` ran on Linux x86-64 with a Ryzen 7 7735HS, Rust 1.100.1 and FFmpeg n9.1.
Default `analyze` used the sole stereo 48 kHz AAC track (absolute index 1) with RNNoise off.

| Observed audio (s) | Cuts | Median analysis time (s) |
| ---: | ---: | ---: |
| 886.336 | 245 | 0.9483 |
| 3457.451 | 974 | 3.5737 |
| 5933.952 | 1555 | 6.1483 |

All three and the audio-only, 44.1 kHz AAC and Opus controls met the migration budget of 1.10×
Go/C `ea5e2a6` wall time. Go reset RMS windows every 8192
samples, so its cuts are not the correctness oracle.

On the shortest recording, analysis with RNNoise took 5.1413 s. Resident HEVC VAAPI MP4
(`hev1`, CQP 28, one reference, no B-frames, four-second GOP, async depth four, mono AAC
96 kb/s) took 44.479 s with RNNoise off and 42.168 s with it on. The renders encoded 18,510
and 12,878 frames respectively, so the difference does not establish a speedup.

On the longest recording, the resident render peaked at 159,796 KiB RSS and 13 descriptors.
For raw measurements and input hashes, see `git show 1a47302:benchmarks/release.md` and the
adjacent `release.csv` in Git history.
