# Session handoff

Recheck Git state before relying on this snapshot. Keep this file short: current
state and next step. History belongs in the [changelog](CHANGELOG.md), decisions
in [docs/decisions.md](docs/decisions.md).

## 2026-12-22: v0.9.0

Released, including the Homebrew tap.
[PR 14](https://github.com/yungibly/lsa/pull/14) holds everything after v0.8.0:
large-JPEG decoding, a preview time limit, the default thumbnail cache, more
terminals, videos and PDFs, `-X` and `-I`. The [roadmap](ROADMAP.md) lists what is
implemented and what is still unverified.

It was written and released from a cloud session on Linux, so macOS code
(`src/poster.rs`, `src/imageio.rs`) has run only in CI, and skipping files that iCloud
has not downloaded (`src/preview.rs`) is untested. No Homebrew
token is needed to release: the tap job reads the repository's `BREWTAP_TOKEN`
Actions secret. Cloud sessions cannot push tags or edit releases, so the user pushes
the tag. Steps are in [docs/install.md](docs/install.md).

**Next:** the Mac and new-terminal checks in the roadmap.
