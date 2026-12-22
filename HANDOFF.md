# Session handoff

Recheck Git state before relying on this snapshot. Keep this file short: current
state and next step. History belongs in the [changelog](CHANGELOG.md), decisions
in [docs/decisions.md](docs/decisions.md).

## 2026-12-22: after v0.8.0, unreleased

Large-JPEG decoding, a preview time limit, the default thumbnail cache, more
terminals, videos and PDFs, `-X` and `-I`. The [roadmap](ROADMAP.md) lists what is
implemented and what is still unverified; the changelog's Unreleased section is
written for users.

This was done in a cloud session on Linux, which cannot run macOS code. The user
asked for the release to be cut from a local session.

**To release** (full notes in [docs/install.md](docs/install.md)):

1. Check that the macOS CI jobs passed, then try the Mac items under the roadmap's
   Next. `src/poster.rs` had only been type-checked before CI.
2. Set the version in Cargo.toml (0.9.0 suits new defaults), run `cargo build` to
   refresh Cargo.lock, and rename the changelog's `## Unreleased` heading to
   `## v0.9.0 — DATE`. The workflow refuses a tag without that section. Rename the
   Unreleased heading in benchmarks/README.md too.
3. Merge to main, then `git tag v0.9.0 && git push origin v0.9.0`.

No Homebrew token is needed on the machine: the tap job reads the repository's
`BREWTAP_TOKEN` Actions secret.
