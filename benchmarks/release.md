# Rust Release Qualification

Tested source `f650689d274f0dbd0da2dc25b8842096de805685` against Go/C
`ea5e2a693bc660536d758fbe3358a1cb8ab9baa0` on Linux x86-64 7.4.0-rc7-1-cachyos-rc,
Ryzen 7 7735HS, AMDGPU PCI 0000:76:00.0, Rust 1.100.1, Go 1.27.5, FFmpeg n9.1.
[Raw process measurements](release.csv) include warm-ups. CPU is user plus system time;
RSS is the process high-water mark from `wait4`. No other test/build workloads ran during
measurements. AC online, powersave governor with dynamic performance preference, no fixed
frequency. Thermal zone 0 read 77 °C before Gate 0 and 76 °C afterward. Hashing, probing and
warm-ups prime the cache. No cache flush. Private inputs and path-bearing logs are not in Git.

## Reproduction

Use a full Git checkout, Go with CGO and the original native build dependencies, plus the
[Rust prerequisites](../README.md). Replace `3.3.mp4`, `3.2.mp4`, `3.1.mp4` with the actual
local paths. The archive builder refuses to overwrite existing artifacts. Use fresh output
folders. Run GPU commands manually only on an approved single-GPU machine.

```sh
scripts/build_go_baseline.sh
make test-core verify wizard
python3 scripts/qualify_vaapi.py --run
cargo build --locked --release
python3 -B scripts/gate0.py 3.3.mp4 3.2.mp4 3.1.mp4 --out build/gate0-energy
python3 -B scripts/render_bench.py 3.3.mp4 --vaapi-device /dev/dri/renderD128 \
  --video-codec hevc --out build/render-energy
python3 -B scripts/render_bench.py 3.3.mp4 --vaapi-device /dev/dri/renderD128 \
  --video-codec hevc --rnnoise --out build/render-energy-rnnoise
cargo build --locked --release -p lecturejet-media --examples
python3 -B scripts/listen.py --benchmark 3.3.mp4 build/energy-listen 0 380 875
```

SHA-256 identifiers, not redistribution of the recordings:

```text
3.3     af390cf688f211be6b98c09fa67f2c28afe04c9ea738883fd840cb67201498da
3.2     820b3b7d8e876bfaea51626817d491cb7e9acc3165d2e7759ae7515d563383ed
3.1     ae14bd34431f5e371cef02d0cb154cadf2548054dfeadfad53619bded27f1fd0
Go      54adfc03e5c332c23e2ff07432f3d4b8134f9e200856e8d1ddc163730d97d9fd
Rust    318280f95e9b4e052ea7fe62b1a52c586d9a46686dbfd94100bbbfdd98e15b64
Oracle  f5d79bf15f6a79591137530897c354a7b771e6380c8d57a92ffd7a3e1209af18
Lock    f657f5f29861397592b0ad7a5d99dcfc23a6c46bff6041b980ff0cb5b0f5eb33
```

## Analyze

Each engine had one warm-up then seven alternating pairs. The originals use absolute stream
1, single-thread native AAC, stereo to mono 48 kHz. Controls derive from 3.3, stream 0, native
AAC or Opus. Default −38 dBFS, 450 ms minimum, 150 ms margins, RNNoise off. Observed seconds
exclude metadata-only tails. Times are process wall medians in seconds.

| CSV case | Source seconds | Go | Rust | Rust/Go | Rust realtime |
| --- | ---: | ---: | ---: | ---: | ---: |
| lecture (3.3) | 886.336 | 0.8970 | 0.9483 | 1.057 | 934.66× |
| copy | 886.336 | 0.8552 | 0.9081 | 1.062 | 976.02× |
| aac44100 | 886.336 | 0.5836 | 0.6140 | 1.052 | 1443.59× |
| opus | 886.336 | 0.9639 | 1.0202 | 1.058 | 868.82× |
| lecture2 (3.2) | 3457.451 | 3.3271 | 3.5737 | 1.074 | 967.46× |
| lecture3 (3.1) | 5933.952 | 5.7079 | 6.1483 | 1.077 | 965.13× |

All six observed sample counts and ordered cut lists matched the continuous-window Go oracle.
The unmodified Go application resets windows every 8192 samples: 271/1063/1632 cuts versus
245/974/1555 for Rust on 3.3/3.2/3.1. The speed gate compares actual executables, not an
assertion that the two policies are identical. `prior-` rows preserve the failed `f58979d`
run (up to 1.106). Four fixed window-relative f64 sums reduced median detector cost on 3.1
from 394923 to 261029 µs. Floating-point grouping changed, not buffer partition semantics.
The new 3.1 medians were 27441 µs probe and 5823525 µs decode including demux/resampling.
`perf` was unavailable. GDB on 3.3, breaking on `avcodec_open2` after returning from
`avformat_find_stream_info`, observed just one decoder open, AAC. Discovery is not excluded
from total process time and may itself inspect video.

On 3.3, Rust `analyze` with stderr attached to an xterm PTY took 0.9443 s by default versus
0.9324 s with `--progress off` (one warm-up, seven alternating pairs). With RNNoise enabled,
Go took 5.2360 s and Rust 5.1413 s. See [model and listening limits](rnnoise.md).

## Render

Same source 3.3, `/dev/dri/renderD128`, HEVC VAAPI `hev1`, CQP 28, one reference, B=0,
four-second GOP, async depth four, mono AAC 96 kb/s. One warm-up then seven alternating pairs.
Rust reported resident input in all runs. Go was pinned to the device but does not report
frame provenance. The table gives medians. MAE compares area-scaled 320×180 gray images at
five shared retained source times; it is not a full-reference speech or readability test.

```text
Engine  RNNoise  wall s   CPU s   RSS KiB  frames    bytes      video s   audio s   MAE
Go      off      45.375  15.991   123136    19365   15453109    645.506   645.525   1.847
Rust    off      44.479  15.733    99124    18510   14122676    609.807   609.776   0.606
Go      on       37.148  19.877   122260    12804   10487638    426.897   426.901   1.856
Rust    on       42.168  20.783    99624    12878   10116248    422.647   422.616   0.623
```

**Not an equal-work speedup.** RNNoise off used 271 vs 245 cuts, on used 213 vs 215 with
Go `std.rnnn` strength 100 vs Rust `nnnoiseless` 0.5.2. Rust was slower with denoising.
A separate `--no-cut --tone-control` attempt on `32cec91` was rejected at Go warm-up:
26591 video packets but only 26590 decoded frames vs 26591 source frames. No timing ratio
is accepted from that experiment. Neither the baseline nor the matching criterion was changed.

For the software differential, use a fresh private directory and distinct outputs per run:

```sh
target/release/examples/seek linear 3.3.mp4 build/private/linear.mp4
target/release/examples/seek seek 3.3.mp4 build/private/seek.mp4
cmp build/private/linear.mp4 build/private/seek.mp4
```

One warm-up and three alternating measured pairs: 113.283 s linear vs 112.439 s seeking.
Eight verified restarts vs zero, 18510 frames, 29269248 samples, 245 cuts. All eight MP4s
had SHA-256 `05676f11b48b68feab8812c28e06b08aea6f8cc992d11ede6828c6fed32b2066`.
The difference is too small to establish a reliable benefit. CLI remains linear. Only indexed
software AVC `avc1` with four-byte NAL lengths is eligible; uncertain restarts fail privately.
The demux proxy ran `ffprobe -v error -count_packets -show_entries stream=index,nb_read_packets`
with `-of compact 3.3.mp4`, once vs twice serially: 0.0719 vs 0.1451 s including process and
probe overhead. This is a read-cost proxy, not a benchmark of a shared production scheduler.

## Resource and Failure Checks

The approved hardware scope is one GPU, not multi-GPU or physical zero-copy. The manual script
verified resident H.264 decode and FFV1 upload to H.264/HEVC, MP4/MKV, both HEVC MP4 tags,
invalid combinations, missing device and active cancellation. Auto chose resident HEVC.
`LIBVA_DRIVER_NAME=lecturejet_nonexistent` and Landlock denying device write-open both failed
without publication under `--hardware require`. Three SIGINTs after the stage exceeded 64 KiB
on 3.3 exited 130 in 16.55, 17.04 and 16.42 ms, with no stage left; not a hard latency bound.
Returning failure from `av_write_trailer` or either pre-rename `fsync` in GDB preserved the old
file (exit 1). Failing either post-rename sync left the new file visible (exit 3).

```sh
target/release/lecturejet render 3.1.mp4 build/long.mp4 --hardware require \
  --vaapi-device /dev/dri/renderD128 --video-codec hevc --json
ffmpeg -v error -xerror -i build/long.mp4 -fps_mode passthrough -enc_time_base:v demux -f null -
```

This resident render took 319.556 s, 141047 frames, 223401696 samples and 122531204 bytes.
The independent decode passed. Sampling `/proc/PID/status` and `fdinfo` every 0.5 s gave
639 readings, at most 13 FDs, VRAM 119340 KiB and GTT 80244 KiB. GPU counters returned to zero
before exit. Decoded pools are 32–64 surfaces; upload pools use 16. The scheduler retains one
video packet, one image lookahead, up to 16 submitted display records, an encoder audio frame
and one second of mux interleave skew. No duration-sized PCM or decoded frame queue.

**Native container indexes are exempt from the constant-memory requirement by explicit scope
decision.** RSS grew from 132168 KiB around 45 s to 159796 KiB peak. FFmpeg MOV readers keep
per-track indexes; conventional MP4 output retains per-packet entries until trailer. GDB on
3.3 observed 47 `av_realloc_array` calls for 72-byte entries in 1024-entry steps, ending at
19456 and 28672. For 3.1 the same policy implies 24.75 MiB for 141047 video and 218167 audio
packets. This is an estimate of output index capacity, not attribution of every RSS byte.
