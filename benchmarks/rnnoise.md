# RNNoise Qualification in Progress

Analyze at `693d7a7` and Go `ea5e2a6`, same host, settings and lecture 3.3 as
[Gate 0](gate0.md), except RNNoise enabled. Model identity differs: Rust uses
`nnnoiseless` 0.5.2 built-in weights; Go uses FFmpeg `arnndn` with `std.rnnn` at
100% mix. The enabled comparison is not an equivalence test.

```sh
cargo build --locked --release
cargo build --locked --release -p lecturejet-media --example listen
python3 -B scripts/listen.py 3.3*.mp4 build/listen/measured 867 --benchmark
python3 -B scripts/listen.py 3.3*.mp4 build/listen/review 0 79 184 455 867 879
```

Build the Go baseline as in Gate 0. Use fresh private output directories and the
actual local path. [Raw times](rnnoise.csv) include one warm-up and seven alternating
measured pairs. Go median 5.291 s wall, 5.502 s CPU, 67,172 KiB RSS, 167.52×.
Rust median 5.159 s wall, 5.158 s CPU, 45,192 KiB RSS, 171.79×. Both observed
42,544,128 samples. This is an intermediate build, not the final release comparison.

## Alignment and Speech Review

Raw impulse peaks at input indices 0, 1, 157, 479, 480, 888 and 1439 appeared 480
samples later. Each output block therefore corresponds to the preceding input. Feed a
final zero block and emit only the previous real count. Tests include one-sample clips,
partial tails, onset and last-sample peaks, arbitrary splits and resets at true gaps.
The downmixed control peaked at −1.131244 and +1.065406. Fixed 6 dB headroom keeps
overshoot within the signed-16-bit model domain. Restore gain afterward; reject
nonfinite input and magnitude above 2 rather than silently clipping.

On 3.3, Rust without suppression removed 276.56 s (245 cuts). Go suppression removed
459.437 s (213 cuts), or 459.88 s (214 cuts) with global windows. Rust suppression
removed 463.72 s (215 cuts). With global windows Rust alone removed 6.59 s and the
old model alone removed 2.75 s. The largest new-only interval, 870.57–871.08 s,
falls within the 0867 excerpt. The listener described Rust as similar to Go. That is
not proof of equivalent speech preservation across languages, background conditions
or all boundaries. The feature remains off by default.

## Additional Listening Checks

The [MIT OpenCourseWare lecture](https://ocw.mit.edu/courses/6-0001-introduction-to-computer-science-and-programming-in-python-fall-2016/resources/lecture-1-what-is-computation/)
by Ana Bell supplied English speech (28–52 s). For a local listening fixture, downmix
to 48 kHz mono, attenuate excerpt seconds 8–16 to 0.25, and add 32 seconds of FFmpeg
pink noise (seed 42, amplitude 0.035, no mix normalization). The last eight seconds
contain only noise. The music control was seconds 4–14 of SoundHelix Song 1 by
SoundHelix. Neither the recordings nor the private derived clips are distributed here.

The new model cut fixture seconds 15.96–16.23 where the old model did not. Review
included this transition, onset, quiet speech, noise alone and music. The listener
reported no clipping or suppression problems and judged Rust very similar to Go.
Neither detector cut the music. This is evidence for these examples, not a guarantee
about new speakers, languages, music or recording conditions.
