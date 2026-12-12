# LectureJet

Linux CLI tool for conservatively removing silence from recorded lectures. The Rust rewrite is
specified by the locked documents in `docs/`; the existing Go/C implementation is a behavioral and
performance reference only and is not a second production route.

## Workspace Ownership

- `crates/lecturejet-core/`: checked domain values, plan/timeline coordinates, cancellation and events.
- `crates/lecturejet-analysis/`: bounded 48 kHz PCM windows and speech-first detection.
- `crates/lecturejet-media/`: the sole owner of GStreamer, native media discovery, decode and render.
- `crates/lecturejet-publication/`: Linux input identity, staging, sealing and durable publication.
- `crates/lecturejet-app/`: operation sequencing and workflow proofs.
- `crates/lecturejet-cli/`: argv/config parsing, reports and completions.
- `crates/lecturejet-ui/`: terminal prompts and stderr progress presentation.
- `crates/lecturejet/`: binary composition root, signals and exit status.
- `tests/architecture_test.py`: positive dependency graph and negative closure enforcement.
- `docs/`: locked blueprint and invariant registry. Keep these files uncommitted until the rewrite complete.

The only allowed production dependency edges are the ones in `docs/ARCHITECTURE.md`. In particular,
only `lecturejet-media` directly declares GStreamer bindings; no crate uses raw FFI, `libc`, FFmpeg,
GES, or an async executor. No public API exposes a third-party type. Workspace lints forbid unsafe
Rust in every member.

## Core Rules

- **Speech first:** preserve speech and intentional cadence before maximizing removed silence.
- **Bounded streaming:** never buffer a complete media stream or unbounded metrics.
- **One native owner:** media owns GStreamer lifetimes and exposes domain receipts only.
- **Typed ownership:** use private fields and consuming transitions for input identity, plans, stages,
  sealing, cancellation and publication.
- **Atomic publication:** stage in the destination directory, seal and sync before publication, and
  report visible/durable/uncertain outcomes without blind retries.
- **Idiomatic Rust:** format with `cargo fmt`; keep public surfaces small and document non-obvious
  ownership constraints.

## Verification Workflow

Focused pure-workspace checks do not require GStreamer development packages:

```bash
make architecture-test
make rust-check
make rust-test
make rust-vet
cargo fmt --all -- --check
```

The full rewrite gates are defined in `docs/REWRITE_PLAN.md` and the invariant status is tracked in
`docs/INVARIANTS.md`. Do not mark a runtime qualification gate complete from a unit test alone.
Run native/media and integration checks only when their required Linux GStreamer tuple is available.
The Go/C checks remain reference qualification commands while they are still present:

```bash
make native-check
make test-race
make bench
make build
make integration
```

Create focused Conventional Commits for verified implementation changes. Never commit or push the
locked `docs/` tree during the rewrite.
