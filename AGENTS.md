# LectureJet

Guidelines and invariants for agents working in this workspace. Read `Cargo.toml`, `crates/`, and
`README.md` directly for crate layout, lints, and user defaults.

## Architecture

- **Single media owner:** `lecturejet-media` is the only crate that depends on GStreamer or names
  plugin factories or caps. Keep all other crates GStreamer-free so they build and test without
  native media libraries.
- **Clean boundaries:** Keep public APIs free of third-party types. Use explicit GStreamer graphs
  and synchronous threads—never add FFmpeg/`gst-libav`, GES, raw FFI, `libc`, or an async executor.
- **Typed lifecycles:** Enforce open → analyze → stage → seal → commit transitions through private
  fields and consuming types so partial or mismatched outputs cannot be published.

## Media and Analysis

- **Speech first:** Preserve speech, short pauses, gaps, and all-silent inputs rather than dropping
  uncertain audio. Keep silence detection partition-invariant across arbitrary buffer splits, with
  quiet defined strictly below threshold (equality is speech).
- **Bounded streaming:** Enforce backpressure on `appsink`/`appsrc` queues and keep cuts and
  durations within checked caps. Stream incrementally rather than buffering full media or per-frame
  metrics.
- **Audio & RNNoise:** Analysis decodes only the selected audio stream, never video. Run
  `audiornnoise` as one continuous forward pass with `voice-activity-threshold=0` (boolean only;
  keep state intact across cuts and fail explicitly if unavailable). Sample count alone does not
  prove signal alignment.
- **Video & VAAPI:** Select video by decoded display intervals (not packet DTS), preserving VFR,
  track offsets, and frames before `audio_origin` on the shared kept-prefix clock. Modern GStreamer
  `va` factories bind devices at registration (`va<suffix>` verified via read-only `device-path`;
  secondary nodes use `va<renderD...><suffix>`). Keep pinned codec/hardware/device choices pinned,
  fall back only before the first accepted output buffer, and claim zero-copy only with
  allocator/driver evidence.
- **Descriptor lifetimes:** Feed pinned inputs via `/proc/self/fd/N` while the input handle stays
  open. `fdsink` borrows the staged fd without owning it; transition pipelines to `NULL` before
  syncing or closing.

## Publication and Cancellation

- **Safe I/O:** Open inputs read-only and non-blocking (avoids FIFO hangs), verify regular-file
  identity (`fstat` and path `stat`) before commit, and reject symlinks, directories, or special
  files as destinations.
- **Atomic staging:** Stage privately in a sibling directory beside the destination, flush and
  `fsync` the file and stage directory before atomic rename/hard-link, then `fsync` the parent
  directory. Clean up owned stages on `Drop`.
- **Commit arbitration:** Arbitrate cancellation against commit through a one-use gate. Once
  committed, finish cleanup and sync and report the durability outcome rather than deleting visible
  output or retrying blindly.

## CLI and UI

- **Stream separation:** Write only results (text summary or schema-versioned JSON) to stdout; send
  prompts, throttled progress (≤ 10 Hz, OSC 9;4), and diagnostics to stderr.
- **Precedence & fast paths:** Resolve options as CLI flags → explicit `--config` TOML → interactive
  wizard → built-in defaults. Exit `--help`, `--version`, and `completions` without initializing
  GStreamer or reading config.
- **Exit codes:** `0` durable success, `1` workflow error, `2` usage/config error, `3` visible
  output with durability/cleanup warning, `130` cancelled or declined in-place confirmation.

## Verification

```sh
rumdl check .
cargo check --locked --workspace --all-targets
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

Run `LECTUREJET_RENDER=1 LECTUREJET_REAL_MEDIA=1 cargo test --locked --workspace` when GStreamer
plugins are available. Qualify hardware VAAPI and runtime plugin tuples on the target host rather
than inferring them from unit tests. Use focused Conventional Commits for verified changes.
