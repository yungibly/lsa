# Listings, thumbnails and limits

[Back to the README](../README.md) · [Installation](install.md) · [Compatibility](compatibility.md)

## Listings

- Terminals default to compact details: permissions, readable size, owner and
  local modification time, or a grid where images dominate. Explicit `-l`
  includes link count and group, extended-metadata indicators, and directory
  allocation totals. Directories show `-` for size; devices show major/minor
  numbers. `--header`, `--fields=LIST` (or `--fields LIST`), `--12-hour` and
  `--bytes` adjust details. `--time`, `--sort` and `--protocol` likewise accept
  either `=` or space-separated values.
- `-C`/`-x` give columns filled down/across, including in pipes; `-1` gives
  lines, `-m` comma-separated names. The last format option wins. Use
  `-w N` or `--width=N` to choose width (1–65,535; pipes default to 80).
- `-a` includes hidden entries and `.` / `..`; `-A` excludes those two names.
  `-d` lists directory operands themselves. `-F` adds type indicators and
  `-p` marks only directories. `--` ends option parsing.
- `-t` / `-S` / `-X` sort newest first / largest first / by extension (names
  without one come first), `-r` reverses, and `-U` skips sorting. `-f` includes all entries without sorting. `--dirs-first` groups
  directories. Explicit file operands are sorted together before directory
  sections, which are also sorted. `-c` / `-u` select status-change / access
  time for display and `-t`; `--time=mtime|ctime|atime` also works.
- `-I PATTERN` / `--ignore=PATTERN` leaves out matching names, at every depth with
  `-R`; repeat it for more patterns. Quote patterns so the shell does not expand
  them: `lsa -I '*.o' -I node_modules`. Matching is case-sensitive, `*` and `?` do
  not match a leading dot, and `?` matches one byte. Paths you name are always
  listed.
- `-i` / `-s` add inode / allocated-space prefixes without replacing an
  explicitly selected text format. `-h` uses readable sizes (the default),
  `--bytes` uses bytes, and `-k` uses KiB for allocated space and bytes for file
  sizes. `-n` shows numeric ownership, `-g` omits owner, and `-o` omits group.
- Names sort naturally (`photo2` before `photo10`), ignoring ASCII case.
- Colors use your terminal's palette; ordinary files keep its default
  foreground. `LS_COLORS` type keys (including `or`/`mi`) and `*suffix` rules
  apply, with a case-insensitive fallback. Dangling symlinks are red. `NO_COLOR`
  and `--color=auto|always|never` are honored.
- Icons: Nerd Font glyphs on all normal terminals, including multiplexers and
  SSH sessions. Font support is a terminal setting, not inferred from its name.
  Use `--icon-style=portable` for basic Unicode symbols if your font lacks Nerd
  Font glyphs, or `--no-icons` to hide icons. `--icons=auto|always|never` controls
  visibility separately; `always` also enables icons in pipes, while `auto`
  keeps pipes and `TERM=dumb` plain. Changing icon style alone never forces icons.
- Names are clickable (OSC 8) on local terminals; `--hyperlink=auto|always|never`.
- Pipes get complete plain names, one per line. Control characters and invalid
  UTF-8 are escaped everywhere; no name is shortened. Explicit `-q` replaces
  those characters with `?`; `-b` restores escaping.

## Links, recursion and metadata

`-H` follows symlinks supplied as operands; `-L` follows all links; `-P` keeps
the links themselves. The last policy wins. Without a policy, directory-link
operands are followed unless `-l`, `-d` or `-F` is active. Other links keep their
identity, and long listings show their targets. Dangling links remain visible;
explicitly requesting their target reports an error and continues the listing.

`-R` prints each directory and then its subdirectories in the selected order.
Hidden directories follow `-a`/`-A`; `.` and `..` are never descended into.
`-d` takes precedence over recursion. `-RL` follows directory links with
ancestor device/inode checks: loops report an error, and sibling directories
still print. Traversal is iterative and retains pending directory names, not
the whole tree or an open descriptor per depth. Preview attempts, image bytes
and placements share one budget across all operands and recursive sections.

Explicit long output probes extended metadata; automatic compact details and
plain names skip those extra queries. `@` marks extended attributes and `+`
marks ACLs (on macOS an attribute marker takes precedence). Optional details:

| Option | Information |
| --- | --- |
| `-@`, `--xattrs` | Extended attribute names and sizes, never their contents |
| `-e`, `--acl` | macOS allow/deny entries with resolved user/group names (or UUIDs with `-n` / when unmapped) and inheritance; Linux POSIX access/default ACLs with resolved user/group names (or numeric IDs with `-n` / when unmapped) |
| `-O`, `--flags` | macOS file flags such as `uchg`, `hidden` and `compressed`; `-` where unsupported |
| `-Z`, `--context` | Linux SELinux context; `-` where absent or unsupported |

These options select long output. `--fields=flags` also selects file flags.
Attribute name/value buffers are limited to 64 KiB, attributes to 256 entries,
each Linux ACL to 256 entries, and macOS ACLs to the platform's 128-entry limit.
Unavailable or oversized optional details are labeled; they never hide files.

The command intentionally keeps natural, ASCII-case-insensitive ordering,
readable sizes, local date formatting and safe text. `-U` means unsorted (GNU
style), `-G` enables terminal color (macOS style), and `-v` selects natural
ordering. This is practical command compatibility, not byte-for-byte output
compatibility or a raw filename protocol for scripts.

## Thumbnails

Images, files, folders and links share one ordering: a thumbnail represents its
entry, and a failed preview never hides a name.

- In a supported terminal, listings where at least half the entries are images,
  or that fit one row, become a thumbnail grid. Other listings show one-row
  miniatures beside names in the long view.
- Supported: Ghostty, Kitty, Rex, WezTerm (20240128 or later), iTerm2 (3.6.7),
  Konsole (22.04), Warp (March 2025), Rio (0.4.12) and Kaku. lsa recognizes them
  by environment variables. Multiplexers other than Rex, SSH sessions, terminals
  inside editors, WSL (unless Ghostty or Kitty) and unknown terminals use text
  unless `--protocol=kitty` forces graphics. `--no-images` turns images off if a
  supported terminal has graphics disabled in its settings.
- Every tile has pixels: a thumbnail, or built-in folder, file, media, link,
  broken-link or error artwork.
- Formats: PNG, JPEG (with EXIF orientation), GIF (first frame), WebP, BMP, ICO
  and a restricted, self-contained SVG subset. On macOS, HEIC/HEIF, AVIF, TIFF,
  JPEG XL, Photoshop and camera RAW files also preview, using the system's
  ImageIO decoders (loaded only when previewing).
- Videos and PDFs preview in grids and beside names in the long view. On macOS,
  system frameworks draw a PDF's first page and a frame about one second into MP4,
  MOV and M4V files. On Linux, lsa shows the thumbnail your file manager already
  made (freedesktop thumbnails: GNOME Files, Dolphin, Thunar and others) if it is
  current, and never makes one. Without a picture a file keeps its usual icon.
  Videos and PDFs do not count as images when lsa chooses a grid.
- On macOS, files that iCloud has not downloaded keep their icons: previewing
  them would download them.
- Up to four decoders work ahead in parallel; output keeps listing order.
- `--thumbnail-size=1..12` sets grid height in rows (default 3).
- `--preview-time=SECONDS` limits how long output waits for previews in total
  (default 2; `none` waits for all of them). When time is up, unfinished pictures
  in the current row become ordinary icons and remaining names continue as text.
  `--preview-limit=0..4096` sets attempts across all paths (default 256), and as
  many again for videos and PDFs.
- Tall galleries print into scrollback. Once a budget is spent, remaining names
  continue as compact text.
- Thumbnails are cached in `~/.cache/lsa` (`~/Library/Caches/lsa` on macOS, or
  under `$XDG_CACHE_HOME`), private to you and capped at 128 MiB, oldest dropped
  first. `--no-cache` skips it, `--clear-cache` empties it and `--cache-dir=PATH`
  moves it; see [cache design](cache.md). `--diagnose PATH` explains the chosen layout,
  limits and decoders without decoding anything.

| Resource | Bound |
| --- | --- |
| Preview attempts | 256 images by default, 4,096 at most; failures and cache hits count. Videos and PDFs have an equal, separate allowance |
| Preview time | 2 seconds of waiting by default, across all paths; running decodes then stop |
| Image commands | 128 MiB (counted uncompressed) and 4,096 placements per invocation |
| Decoding | Up to four sources at once, at most eight results ahead of output |
| Source file | 32 MiB for the Rust decoders; 256 MiB for macOS ImageIO, which reads only what it needs |
| Decoded image | 16 million pixels at full size, 64 MiB decoder allocations. On macOS, JPEG, HEIF and AVIF decode at reduced resolution up to 64× larger and bigger TIFF/PSD/JPEG XL/RAW use embedded previews; on Linux (and Rust fallback), camera JPEGs with a matching-aspect EXIF thumbnail decode it directly, and other JPEGs up to 268 MP use their 1/8-scale data |
| Videos and PDFs (macOS) | PDFs up to 256 MiB; videos of any size, read by index. A file that takes over 3 seconds is abandoned and ends such previews for that listing |
| SVG | 256 KiB, 4,096 XML nodes, 32 levels; no text, external or embedded images, filters, masks, patterns, markers or `use` |
| Thumbnail | Grid at most 320×240 pixels; long view at most 96×64 |
| Cache | 128 MiB of disk blocks, about 9,000 typical grid thumbnails or 32,000 long-view ones. At most an eighth of `--preview-time` goes to storing and to lookups that find nothing |

Exit codes: 0 success (including closed pipes), 1 listing, output or cache-clear
error, 2 invalid options.
