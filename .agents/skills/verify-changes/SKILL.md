---
name: verify-changes
description: Test Rust changes, reproduce FFmpeg CI checks or benchmark LectureJet releases.
---

# Verify Changes Locally

Run from the workspace root. Use [AGENTS.md](../../../AGENTS.md) for qualification limits and
reference measurements. Keep Cargo dependencies locked.

## Steps

1. **Focused iteration** — choose the affected package or integration test:

   ```sh
   cargo test --locked -p lecturejet-core
   cargo test --locked -p lecturejet-media --test analyze
   cargo test --locked -p lecturejet --test cli
   cargo test --locked -p lecturejet --test software
   ```

   Core needs no FFmpeg. For media or CLI tests, check `ffmpeg -version` and `ffprobe -version`
   on `PATH` separately from the libraries selected by `pkg-config`.

2. **Full verification** — run the software job's checks in
   [ci.yml](../../../.github/workflows/ci.yml) in order. Use the core job's Rust version for
   MSRV checks. For a linked-library comparison, isolate each build with `CARGO_TARGET_DIR`,
   select matching `PKG_CONFIG_LIBDIR` and `LD_LIBRARY_PATH`, and verify linkage with `ldd`.
   Keep fixture tools unchanged.

3. **Behavior changes** — exercise wizard changes in a real terminal and check piped and JSON
   runs separately. For media changes, independently decode output and check speech boundaries,
   audio onset and tail, presentation order and A/V sync. For publication changes, cancel during
   rendering and verify the original destination survives without a leftover stage.

4. **Performance changes** — build both revisions with `cargo build --release --locked` in
   separate target directories. Hash inputs and binaries. Compare identical media, stream,
   settings, device and output mode. For analysis, capture `analyze INPUT --dump-cuts` outside
   the timed runs and compare observed samples and ordered cuts. Time `analyze INPUT` with
   stdout and stderr redirected. Use fresh private outputs for renders.

   Warm each binary once, then alternate execution order for seven measured pairs on an idle
   host. Keep raw runs, commands, versions, wall and CPU times, peak RSS and output counts.
   Report medians per input. Check equivalent output before interpreting throughput. Keep
   recordings, personal paths and local logs out of Git.

## Done Criteria

- Report commands, failures and skips separately. Local checks do not establish hosted CI or
  hardware qualification.
- Explain any timing or cut differences before accepting a performance change.
