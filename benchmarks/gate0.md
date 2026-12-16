# Analyze Prototype Measurements

Measured on 2026-12-16, not a release qualification. Go/C source `ea5e2a6` (Go 1.27.5,
CGO enabled, unchanged Go and native trees; untracked design present), Rust `b4b961d`
(Rust 1.100.1, release, locked), system FFmpeg n9.1, Linux x86-64 7.4.0-rc7-1-cachyos-rc,
Ryzen 7 7735HS. AC online, powersave governor, dynamic performance preference, thermal
zone 0 at 70 °C before the first pair and 75 °C after the last. Frequency was not fixed.

Build Go with `make build` at the Go revision, retain `build/lecturejet`, then on the
Rust revision run `cargo build --locked --release` and:

```sh
python3 scripts/gate0.py 3.3*.mp4 3.2*.mp4 3.1*.mp4 --out build/gate0-real
```

Supply the actual local paths. `lecture`, `lecture2`, `lecture3` correspond to 3.3, 3.2,
3.1 in that order. The other three cases derive from 3.3. See [raw runs](gate0.csv) for
hashes, warm-ups and seven alternating measured pairs per case. The private report and
per-run logs include local paths and remain in the output directory. Sequential hashing,
reference decoding and warm-ups prime the cache; no forced cache flush. No concurrent
build or test workload. Medians below are process wall times, including startup, not
isolated detector times. CPU seconds and peak RSS in KiB are per process from `wait4`.

```text
case        observed s   Go wall   Rust wall    Go CPU   Rust CPU    Go RSS  Rust RSS
lecture        886.336    0.8997      0.9546    0.9386     0.9537     66228     44816
copy           886.336    0.8693      0.9257    0.8969     0.9249     58884     38668
aac44100       886.336    0.5859      0.6306    0.6131     0.6261     60672     39496
opus           886.336    0.9774      1.0462    1.0253     1.0449     57668     37684
lecture2      3457.451    3.3245      3.6348    3.5130     3.6342     77644     54260
lecture3      5933.952    5.7133      6.2460    6.0852     6.2450     90748     64732
```

Native AAC, one thread, stream 1 on all originals, RNNoise off, mono 48 kHz, −38 dBFS,
450 ms minimum, 150 ms margins. Audio-only controls use stream 0; WebM uses native Opus.
Non-TTY, no Rust progress. Rust probe includes open and decoder setup; decode includes
demux, resampling, timing and routing but excludes timed detector calls. GDB on 3.3:
break on `avformat_find_stream_info`, finish it, then break on `avcodec_open2` and
continue to exit. Exactly one post-discovery open from `lecturejet_media::analyze`,
selecting AAC. This does not rule out video work inside stream discovery.

## Why the Original Cuts Differ

Go `app.Analyze` calls `Windows` separately per 8192 samples. Each full read ends with
a 32-sample window instead of carrying it into the next 480-sample window. Short windows
and shifted boundaries change near-threshold decisions. The untimed Go oracle runs the
same detector on the same PCM twice, changing only window partitioning. Original versus
global cut counts were 271 vs 245, 1063 vs 974 and 1632 vs 1555 for 3.3, 3.2 and 3.1.
For 3.1 that changes removal from 50,136,736 to 61,428,000 samples. This is not output
parity with the old CLI. Rust matched every global cut and decoded sample count on all
six inputs; the audio-only copy also matched the original. Timings use the **unmodified**
Go binary, not the oracle. The 10% wall budget held on each original, but the longest
two had less than one percentage point of headroom. Repeat on final artifacts.
