# Session handoff

Recheck Git state before relying on this snapshot. Keep this file short: current
state and next step. History belongs in the [changelog](CHANGELOG.md), decisions
in [docs/decisions.md](docs/decisions.md).

## 2026-12-18 — v0.8.0 performance, correctness, and v4 cache

Implemented the cross-platform performance, correctness, and ergonomics improvements
across three merged PRs (`#9` correctness/CLI, `#10` listings/metadata/rendering,
`#11` previews/EXIF/zlib-rs/v4 cache) and prepared `v0.8.0` on `release/v0.8.0`.

Key changes:
- Fixed dangling image symlink metadata placeholders, `1024.0K` size rounding,
  `LS_COLORS` `cd` (`CharDevice`), and the 64-entry owner-cache cutoff (now a
  128-slot direct-mapped `FormatCache` shared across `-lR`). Resolved `-e` ACL
  principals to user/group names (numeric/UUID with `-n` or unmapped). Added
  space-separated `--fields`/`--time`/`--sort`/`--protocol` values and fixed
  the `check_layout.py` umask-002 false failure.
- Packed `Entry` to 32 bytes with contiguous `Vec<Details>`, added
  `dirfd`/`fstatat`/`readlinkat`, `extended::Probe` (stack `listxattr` on Linux,
  `getattrlistat` fast path on macOS, `ENOTSUP` short-circuiting), pre-encoded
  directory OSC 8 URI prefix, O(1) `filetype::classify`, ASCII fast paths,
  column planner cleanup, and 64 KiB `BufWriter`.
- Replaced duplicate `miniz_oxide` with `flate2`/`zlib-rs` level 3, added direct
  premultiplied compositing + scanline box downscaling, cached macOS ImageIO
  process handles, added bounded pure-Rust JPEG EXIF thumbnail extraction for
  Linux/Rust fallback, optimized `pool` + `grid` flushing, and upgraded the
  opt-in thumbnail cache to v4 (`lsa-thumbnails-v4`, 256 slots, compressed Kitty
  payloads).

Local validation (x86-64 Linux): formatting, Clippy (`-D warnings`), 115 Rust
tests, 279 headless PTY/CLI scenarios, release-tool tests, tag validation, and
paired benchmarks (`benchmarks/v0.8.0.json`) pass.

[PR #12](https://github.com/yungibly/lsa/pull/12) merged after
[all five CI jobs](https://github.com/yungibly/lsa/actions/runs/50438414556)
passed. [v0.8.0](https://github.com/yungibly/lsa/releases/tag/v0.8.0) tags merge
commit `a3e0bc3` (matching checked PR head `eca9c7f`). All eleven
[release jobs](https://github.com/yungibly/lsa/actions/runs/50439003866) passed
on the first attempt, including Homebrew installs on Apple Silicon, Intel Mac
and Linux and the automatic `yungibly/homebrew-tap` update. All four formula
hashes match `SHA256SUMS`, and the downloaded x86-64 Linux archive passed
checksum, version, `--diagnose` v4 cache, `--fields`, and pipe smoke checks.
Real-terminal rendering of v0.8.0 in Ghostty and Rex remains pending user
verification.

**Next:** see the roadmap's detailed terminal evidence list. No computer use.
