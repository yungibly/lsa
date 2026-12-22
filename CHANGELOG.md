# Changelog

User-facing changes per release. The release workflow publishes each version's
section as its GitHub release notes. Measurements and their conditions are in
[benchmarks/README.md](benchmarks/README.md).

## v0.9.0 — 2026-12-22

**Photo folders open quickly, and stay quick.** Previews are cached by default,
large JPEGs decode faster, and more terminals show images.

Previews

- Large JPEGs preview about 4.5 times faster on Linux: thumbnails come from the
  JPEG's own 1/8-scale data instead of decoding every pixel. Photos above 16 MP
  without an embedded thumbnail now preview instead of showing an error tile, and
  a gallery of 12 MP photos needs 21 MiB of memory instead of 150 MiB.
- `--preview-time=SECONDS|none` limits how long a listing waits for previews
  (default 2 seconds in total). Remaining names follow as text, and unfinished
  decodes stop instead of holding the prompt.
- Thumbnails are now cached by default in `~/.cache/lsa` (`~/Library/Caches/lsa`
  on macOS), private to you and capped at 128 MiB. Repeat listings skip decoding,
  and large galleries no longer evict their own entries. `--no-cache` skips the
  cache; `--clear-cache` empties it.
- Images appear automatically in WezTerm, iTerm2, Konsole, Warp, Rio and Kaku, in
  versions whose Kitty graphics support covers what lsa sends. Terminals inside
  Neovim, Vim, Emacs and JetBrains IDEs no longer inherit graphics by mistake.
- Videos and PDFs preview: with system frameworks on macOS (PDF, MP4, MOV, M4V),
  and from thumbnails your file manager already made on Linux.
- On macOS, previews no longer download files that exist only in iCloud.

Listings

- `-X` / `--sort=extension` sorts by extension.
- `-I PATTERN` / `--ignore=PATTERN` leaves out matching names.

## v0.8.0 — 2026-12-18

**Faster listings, faster previews, cache v4, readable ACLs and correctness fixes.**

Listings and metadata

- Contiguous metadata storage (`Entry` packed to 32 bytes), `dirfd`-based
  `fstatat`/`readlinkat` lookups, pre-encoded directory OSC 8 hyperlink
  prefixes, O(1) extension classification, a printable-ASCII display/width fast
  path, leaner `LS_COLORS` parsing, and shared `FormatCache` across `-lR`.
- Faster explicit `-l` extended-attribute probing: reusable path buffers,
  stack-buffered `listxattr` on Linux (cutting SELinux hosts from 3 syscalls
  per entry to 1), and `getattrlist`/`getattrlistat` extended-security checks
  on macOS before constructing an `acl_t`.
- Readable ACL principals for `-e`: resolves Linux POSIX UID/GID entries and
  macOS Darwin UUID principals via `mbr_uuid_to_id` unless `-n` is set, falling
  back cleanly to numeric IDs / UUIDs when unresolvable.
- Removed the 64-entry hard owner-cache cutoff that silently degraded user/group
  #65+ to numeric IDs; replaced with a bounded 128-slot direct-mapped cache.

Previews and caching

- Replaced duplicate `miniz_oxide 0.9.1` with `flate2` backed by SIMD
  `zlib-rs` (level 3) for Kitty `o=z` payloads: faster compression and smaller
  payloads on photos (-10%) and built-in artwork (-32%).
- Direct premultiplied-alpha compositing for SVGs (`tiny-skia`) and macOS
  ImageIO (`CGBitmapContext`), an opaque RGB canvas fast path, sequential
  scanline box downscaling for Rust decoders, and cached process-lifetime
  CoreFoundation/ColorSpace objects in ImageIO.
- Bounded JPEG EXIF (IFD1) embedded thumbnail extraction on Linux / Rust
  fallback: previews camera JPEGs up to ~60× faster and allows >16 MP camera
  JPEGs with matching-aspect embedded thumbnails to preview instead of failing.
- Thumbnail cache v4 (`lsa-thumbnails-v4`, 256 slots, `{slot:03}.kty`): stores
  ready-to-send compressed Kitty payloads so warm hits skip re-compression and
  65–256-image directories stay warm.
- Worker pool caches `available_parallelism()`, runs single-image listings
  inline, installs its panic hook lazily, and flushes grid output only before
  blocking on a worker or after a completed row.

Fixes and CLI polish

- Fixed a bug where directories dominated by dangling image symlinks flipped
  from grid to long view after symlink checks and rendered `? ? ? ?`
  placeholders instead of real metadata.
- Fixed human-readable `size()` rounding `1023.95..1024.0` to `1024.0K` instead
  of `1.0M`.
- Split block and character devices so `LS_COLORS` `cd` applies to character
  devices.
- `--fields`, `--time`, `--sort` and `--protocol` now accept space-separated
  values as well as `=VALUE`; standalone `--thumbnail-size` notices are now
  consistent when images are disabled.

## v0.7.1 — 2026-11-18

**Automatic image previews in Rex.**

- Rex sessions (`TERM_PROGRAM=rex` or `TERM=xterm-rex`) now enable Kitty
  graphics automatically. Image grids, `--grid` and long-view miniatures no
  longer need `--protocol=kitty` there. Previously Rex was treated as an unknown
  terminal, so `--grid` printed a notice and fell back to text.
- Rex is a multiplexer, but unlike tmux, screen and zellij it supports Kitty
  graphics. Rendering and scrollback were checked by the user on Rex 0.1.0
  (preview) on macOS with the protocol forced; the automatic path emits the
  same bytes.
- tmux, screen, zellij, SSH sessions, dumb terminals and unknown terminals still
  use text by default, including when nested inside Rex. Detection still reads
  environment hints only: no terminal queries, input handling or added latency.

## v0.7.0 — 2026-11-06

**Nerd Font icons across terminals and multiplexers.**

- Automatic icons now use Nerd Font glyphs on every normal terminal, including
  Rex and other multiplexers, instead of requiring a Ghostty identity. Glyph
  rendering requires a font with the corresponding symbols.
- Added `--icon-style=nerd|portable` to choose Nerd Font glyphs (default) or
  basic Unicode symbols. Icon visibility remains controlled separately by
  `--icons=auto|always|never` and `--no-icons`.
- Pipes and dumb terminals remain plain by default. Graphics detection and
  preview budgets are unchanged; enabling icons does not enable image protocols.

## v0.6.0 — 2026-11-06

**A more familiar `ls` replacement: recursion, symlink controls and fuller details.**

- `-R` prints recursive directory sections in listing order. Traversal is
  iterative, detects ancestor cycles, continues after inaccessible directories,
  and shares preview attempts, image bytes and placement limits across the
  whole command. `-d` still lists just the directory operands.
- `-H`, `-L` and `-P` control whether operand links, all links or no links are
  followed. Dangling links remain visible even when their targets cannot be
  listed. Repeated directory aliases are allowed; ancestor loops report errors.
- Explicit file operands sort together before directory sections, including
  `-t`, `-S`, `-r` and `--dirs-first`. `-a` now includes `.` and `..`; `-A`
  includes other hidden entries only.
- The last text format wins (`-l`, `-C`, `-x`, `-1`, `-m`), and forced columns
  work in pipes. `-i` and `-s` add prefixes without replacing that format.
  Added comma output, `-f`, `-q`/`-b`, `-k`, `-w`/`--width`, and common long aliases.
- Explicit `-l` adds link counts, groups, allocation totals and extended
  metadata indicators. Devices show major/minor numbers. Automatic compact
  details keep the existing columns and skip extra attribute queries.
- `-@` lists extended attribute names/sizes, `-e` shows macOS or Linux POSIX
  ACLs, `-O` shows macOS file flags, and `-Z` shows Linux SELinux contexts.
  Optional metadata buffers and expansions are bounded and safely escaped.
- Natural sorting, readable sizes, automatic images, complete safe filenames,
  terminal scrollback and plain default pipe output remain the defaults.

The release adds regression coverage for format combinations, recursive image
budgets, deep trees, symlink cycles and extended metadata. Headless verification
checks protocol output and text; a real Ghostty visual pass for the new output
remains pending. See [usage](docs/usage.md) for intentional differences from
GNU/macOS `ls` and [measurements](benchmarks/README.md) for application costs.

## v0.5.0 — 2026-09-28

**Faster, leaner galleries; iPhone photos on macOS; familiar `ls` flags.**

Previews

- Galleries decode on up to four worker threads while output keeps listing
  order: 64 photos take 0.38 s instead of 2.75 s.
- Fixed memory growing with every decoded JPEG above 4 MiB (about 8 MiB kept
  per photo on macOS): a 64-photo gallery peaked at 534 MiB and now uses 53 MiB.
- On macOS, **HEIC/HEIF, AVIF, TIFF, JPEG XL, Photoshop and camera RAW** files
  preview through the system's ImageIO decoders, loaded only when previewing.
  JPEGs decode directly at thumbnail size, so photos above 16 MP preview instead
  of showing error artwork. Linux keeps the bundled Rust decoders.
- Images are sent zlib-compressed (Kitty `o=z`) when smaller. Built-in folder and
  file artwork is about 30× smaller (a 256-folder grid sends 0.3 MB, not 7.9 MB).
- Dangling symlinks get broken-link artwork and no longer spend a preview attempt.
- Automatic graphics stay off in SSH sessions, like clickable links;
  `--protocol=kitty` still forces them.
- An explicit `--grid` that the terminal cannot show now prints why.

Listings

- `-C` fills columns top to bottom, like `ls`; the new `-x` fills rows across.
- New flags: `-p`, `-v`, `-i`, `-s`, `-o`, `-g`, `-c` and `-u`. `-R` explains
  that lsa lists one directory level.
- Ordinary files keep the terminal's default foreground instead of palette
  white, which was nearly invisible on light themes.
- Dangling symlinks are red, honoring LS_COLORS `or` and `mi`.
- Directory sizes show `-`; with `-S`, directories follow sized entries.
- LS_COLORS accepts up to 4,096 rules (previously 128, which dropped the later
  rules of generated palettes), with a case-insensitive suffix fallback.
- Clickable links no longer contain `/./` when listing the current directory.
- Plain names in a pipe are about 6% faster with a third less memory; long
  listings in a terminal are about 11% faster with 13% less output.

Notes

- The opt-in thumbnail cache moves to `lsa-thumbnails-v3`; older namespaces are
  left alone.
- `--diagnose` reports decode workers and the system decoder.
- Automated checks cover four native targets. The text layer was also checked
  in Ghostty's terminal core (libghostty-vt). A real Ghostty visual pass is
  pending.

## v0.4.0 — 2026-09-22

**Clickable filenames by default.**

- Local terminal listings link filenames with OSC 8, including details, compact
  columns and wrapped thumbnail labels. Pipes, redirected files, dumb or unset
  `TERM` and detected SSH sessions stay plain.
- `--hyperlink=auto|always|never` controls links; bare `--hyperlink` forces them
  and `--no-hyperlink` disables them. `NO_COLOR` affects color only.
- File URLs include the local hostname and percent-encode raw filename bytes;
  symlinks keep their own paths.

## v0.3.1 — 2026-09-12

**Less formatting and artwork work.**

- Long listings reuse formatting storage and borrow cached account names; labels
  stream without assembling a combined string.
- Artwork rasterizes polygon spans per row with pixel-identical output.
- About 4–7% less CPU for styled and long listings, 4.8–7.5% less for artwork.

## v0.3.0 — 2026-09-10

**Everyday details by default.**

- Terminal text defaults to long form: permissions, readable size, owner and local
  modification time. Image-heavy and small mixed listings still use grids; pipes
  print plain names.
- `-C` / `--columns` selects compact columns; `--12-hour` shows AM/PM times.
- Smaller metadata records and one local-time conversion per entry.

## v0.2.0 — 2026-09-07

**Larger galleries, adjustable thumbnails, SVG and ICO previews.**

- Up to 256 previews by default; `--preview-limit=0..4096`.
- `--thumbnail-size=1..12` sets grid height in terminal rows.
- Bounded SVG vector previews (shapes, paths, gradients, clipping) and ICO.
- Explanations when options override `--grid`; fewer preview copies; JPEG
  rotation after thumbnailing. The opt-in cache moved to its v2 namespace.

## v0.1.0 — 2026-09-06

First public release: colored, icon-decorated listings with bounded inline Kitty
thumbnails in direct Ghostty/Kitty sessions, natural sorting, an opt-in bounded
thumbnail cache, native builds for macOS and Linux, and a Homebrew tap.
