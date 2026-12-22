# Roadmap

Updated 2026-12-22 for v0.9.0.
lsa prints into scrollback, returns to the shell and keeps one mixed ordering
with complete names. History lives in the [changelog](CHANGELOG.md); evidence in
[compatibility](docs/compatibility.md) and [measurements](benchmarks/README.md).

## Status

[v0.9.0](https://github.com/yungibly/lsa/releases/tag/v0.9.0) ([changelog](CHANGELOG.md))
is released, on Homebrew too. It adds:

- **Fast large JPEGs on Linux.** `src/jpeg.rs` builds thumbnails from 1/8-scale DC
  data, and photos above 16 MP preview without an EXIF thumbnail.
- **A time limit on previews**, 2 seconds of waiting by default (`--preview-time`).
- **The thumbnail cache is on by default**: private, in the user cache directory,
  128 MiB at most, and large galleries fit ([design](docs/cache.md)).
- **More terminals by name and version**: WezTerm, iTerm2, Konsole, Warp, Rio, Kaku.
  Enabled at the user's request from claimed support; none checked by eye.
- **Videos and PDFs** through macOS frameworks, or existing desktop thumbnails on
  Linux.
- **`-X` and `-I PATTERN`.**

Checked by Rust tests, headless PTY/CLI scenarios and measurements on x86-64 Linux,
and by CI on all four platforms ([results](docs/compatibility.md)). Nothing in it has
been looked at in a real terminal yet. The macOS-only parts have run only in CI, and
skipping files that iCloud has not downloaded has no test at all.

The user reported v0.8.0's visual checks as all good on 2026-12-22, without
recording which items, terminals or versions.

## Next

1. **Try it on a Mac**: a folder with MP4/MOV/PDF files (time the first and second
   listing), an iCloud folder with files not downloaded, and photo folders twice
   to feel the default cache.
2. **Look at the new terminals** when one is at hand, and record version, geometry
   and transport in [compatibility](docs/compatibility.md). Konsole, Warp and Kaku
   have the least outside evidence. Turn off any that draw badly.

## Open questions

- **Automatic grid threshold.** Grids start when at least half the entries are
  images. Now that long view carries miniatures, a higher threshold might suit
  mixed folders better. Decide from daily use.
- **Other terminals.** Kitty graphics now start automatically wherever a terminal
  claims support that covers lsa's commands. Contour qualifies from 0.9; Sixel
  would add foot, Windows Terminal and VS Code.
- **Video and PDF cost on macOS.** AVFoundation's load time and memory for several
  4K videos at once have not been measured on a Mac. WebM and MKV have no macOS
  preview. On Linux, files no file manager has seen have none either.

## Not planned

Interactive trees, Git status, file operations, a configuration file, a pager or
browser, a plugin system, or background services.
