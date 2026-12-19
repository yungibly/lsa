# Roadmap

Updated 2026-12-18 for v0.8.0 performance, cache v4 and correctness improvements.
lsa prints into scrollback, returns to the shell and keeps one mixed ordering
with complete names. History lives in the [changelog](CHANGELOG.md); evidence in
[compatibility](docs/compatibility.md) and [measurements](benchmarks/README.md).

## Status

v0.8.0 delivers a broad performance and correctness pass across both macOS and
Linux (PRs #9, #10, #11):

- **Correctness and CLI**: fixes dangling-image-symlink directories showing
  `? ? ? ?` metadata, fixes `1024.0K` size rounding, wires up `LS_COLORS` `cd`
  for character devices, replaces the 64-owner hard cache cutoff with a bounded
  128-slot direct-mapped cache shared across `-lR`, resolves ACL principal
  names for `-e` (Linux UID/GID and macOS `mbr_uuid_to_id`, numeric with `-n`),
  accepts space-separated values for `--fields`/`--time`/`--sort`/`--protocol`,
  and fixes the local `umask 002` test failure in `tests/check_layout.py`.
- **Listing and `-l` speed**: contiguous `Vec<Details>` metadata (32-byte
  `Entry`), `dirfd`-based `fstatat`/`readlinkat`, pre-encoded directory OSC 8
  hyperlinks, O(1) extension classification, printable-ASCII fast paths, leaner
  `LS_COLORS` parsing, stack-buffered Linux `listxattr` and macOS
  `getattrlist`/`getattrlistat` extended-security probes, and faster column
  planning. Paired x86-64 Linux measurements show byte-identical output with
  16–20% faster 10k-entry listings and >2× faster `-lR`.
- **Preview and cache speed**: SIMD `zlib-rs` via `flate2` (removing duplicate
  `miniz_oxide 0.9.1`), direct premultiplied compositing for SVGs and macOS
  ImageIO, sequential-scanline box downscaling, cached ImageIO CF/ColorSpace
  objects, bounded JPEG EXIF (IFD1) thumbnail extraction on Linux (also lifting
  the 16 MP cap for EXIF-thumbnailed photos), inline single-image decoding,
  smarter grid flushing, and thumbnail cache v4 (`lsa-thumbnails-v4`, 256
  compressed-payload slots).

Released as [v0.8.0](https://github.com/yungibly/lsa/releases/tag/v0.8.0)
(PR #12, tag `a3e0bc3`), with all four platform archives published and
`yungibly/homebrew-tap` updated. Formatting, Clippy, 115 local Rust tests, 279
headless PTY/CLI scenarios, four-platform CI, all eleven release/Homebrew jobs,
and public x86-64 Linux archive checks pass. Real-terminal visual verification
of v0.8.0 remains pending user testing.

v0.7.1 recognizes Rex (`TERM_PROGRAM=rex` or `TERM=xterm-rex`) as a Kitty
graphics terminal. In Rex, `--grid` had been ignored as an "unknown terminal".
The user verified rendering and scrollback in Rex 0.1.0 (preview) on macOS with
`--protocol=kitty`, and after upgrading confirmed automatic previews, `--grid`,
default Nerd Font icons and `--icon-style=portable` in Rex.

v0.7.0 removes the Ghostty-only choice of Nerd Font glyphs. Normal TTY output
uses Nerd Font icons across terminal brands, multiplexers and SSH sessions;
`--icon-style=portable` selects basic Unicode symbols.

v0.6.0 implements practical `ls` replacement coverage: ordinary format/option
precedence, operand sorting, distinct `-a`/`-A`, recursive sections, explicit
symlink policies, and fuller long metadata.

## Next

1. **Detailed terminal evidence.** Record version, geometry and transport when
   repeating or documenting:
   - fuller `-l` columns and totals beside miniatures, including narrow widths;
   - recursive sections and budget fallback, with earlier images in scrollback;
   - `-H`/`-L`/`-P`, `-a`/`-A`, and optional ACL/xattr rows (including resolved
     ACL principal names);
   - HEIC/AVIF/TIFF/RAW thumbnails and v0.8.0 direct premultiplied alpha on
     translucent TIFF/SVG;
   - progressive rows in a large photo gallery;
   - compressed images (`zlib-rs` level 3) and v4 cache hits, including older
     placements after scrolling back;
   - `-C` versus `-x`;
   - red dangling links and `-` directory sizes;
   - plain files on a light theme;
   - the `--grid` notices.

   The steps are in [compatibility](docs/compatibility.md).
2. **Carried over:** the v0.4.0 link click and scrollback check, and the v0.3.0
   default-details and AM/PM appearance.

## Open questions

- **Automatic grid threshold.** Grids start when at least half the entries are
  images. Now that long view carries miniatures, a higher threshold might suit
  mixed folders better. Decide from daily use.
- **Linux JPEG DCT scaling.** v0.8.0 extracts embedded EXIF (IFD1) thumbnails
  on Linux, speeding up camera JPEGs and lifting the 16 MP cap when present.
  DCT-scaled decoding (1/2, 1/4, 1/8) would additionally help large JPEGs that
  lack EXIF thumbnails (e.g. web/stripped exports).
- **Other terminals.** WezTerm and Konsole implement Kitty graphics; iTerm2 has
  its own protocol; Sixel is widespread. Add any of them only with real-terminal
  evidence, as Rex was added in v0.7.1.
- **Video frames.** WebM/MP4 thumbnails remain deferred: they need a codec stack
  or an external process.

## Not planned

Interactive trees, Git status, file operations, a configuration file, a pager or
browser, a plugin system, or background services.
