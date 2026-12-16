---
name: format-code
description: Format and lint touched Rust, Markdown and GitHub Actions files before review.
---

# Format and Lint Code

Run from the workspace root. Check `git status --short` first, including staged and new files.
Run only the steps that match the changed files.

## Steps

1. **Rust (`*.rs`)** — check the workspace, then format only the affected package if needed:

   ```sh
   cargo fmt --all -- --check
   cargo fmt -p lecturejet-core
   ```

   Replace `lecturejet-core` with the affected package. Inspect unrelated edits before applying
   fixes. Use `cargo fmt --all` only for an intentional workspace sweep.

2. **Markdown (`*.md`)** — format and lint against `.rumdl.toml`:

   ```sh
   rumdl fmt .
   rumdl check .
   ```

## Done Criteria

- Applicable checks pass. Report unavailable tools separately from successful checks.
