# Compatibility and verification

What has actually been verified, where, and by whom. Protocol support in a
terminal or library is not lsa validation; record real terminal evidence here.

## Evidence

| Environment | Text, colors, links | Kitty grids and miniatures | Notes |
| --- | --- | --- | --- |
| Ghostty 1.3.1, arm64 macOS 26.6.2, direct | User pass through v0.2.0 | User pass for v0.2.0 galleries, sizes 1-12, SVG/ICO, miniatures, scrollback (2026-09-07) | v0.3.0 details/AM-PM, v0.4.0 link clicks and all v0.5.0 changes are pending a user pass |
| Ghostty 1.3.1 release-source build, x86-64 Debian 13.6, direct X11 | v0.5.0 long-view columns and plain pipe output visually checked (2026-09-30); link clicks untested | Miniatures and an eight-image PNG/JPEG/WebP gallery visually checked | [Recorded demo](demo.md); Mesa llvmpipe software rendering, 1188×800 capture. Limited pass; macOS/system formats and broader scrollback checks remain pending |
| Ghostty terminal core (libghostty-vt) via tui-test 0.1.0-beta.5, headless | v0.5.0 checked: name alignment beside miniatures and icons, colors, parsed OSC 8 targets, `-C`/`-x`, wrapped grid labels, scrollback, budget fallback, no leaked payload bytes | Parsed, not drawn | `tests/check_ghostty_vt.py`; text layer only |
| Headless PTY, 4 native CI targets (arm64/x86-64 macOS, arm64/x86-64 musl Linux) | Byte and cursor models | Protocol bytes, decoded RGBA payloads, placements and budgets | 248 scenarios for v0.5.0, plus unit and CLI tests |
| macOS ImageIO, arm64 macOS (Darwin 27) | — | HEIC/HEIF, AVIF, TIFF (alpha), PSD, 18-48 MP JPEG/HEIC/AVIF, EXIF orientations checked by pixels | Fixtures made with `sips`; real camera RAW and iPhone HEIC files not yet tried |
| Rex 0.1.0 preview (`TERM_PROGRAM_VERSION=0.1.0-preview.20`), macOS, no SSH or other multiplexer variables, 121×45 cells at 8×18 px | User pass for v0.7.1 default Nerd Font icons (2026-11-18); font not recorded; `--icon-style=portable` symbols also displayed as expected | User pass (2026-11-18): with `--protocol=kitty`, images drew correctly and stayed in scrollback; with v0.7.1, `lsa img-test` and `lsa --grid` previewed without an override | Multiplexer with Kitty graphics support. Auto-enabled since v0.7.1 by `TERM_PROGRAM=rex` or `TERM=xterm-rex`. Preview builds keep the version number, so the exact build is unknown |
| Kitty | Unverified | Unverified | Auto-enabled by `TERM=xterm-kitty` or `TERM_PROGRAM=kitty` |
| WezTerm ≥ 20240128, iTerm2 ≥ 3.6.7, Konsole ≥ 22.04, Warp ≥ March 2025, Rio ≥ 0.4.12, Kaku | Unverified | Unverified; enabled from their source and changelogs (2026-12-22) | See [claimed support](#claimed-support-2026-12-22) |
| tmux, screen, zellij (also inside Rex) | Unverified | Text by default | `--protocol=kitty` forcing is unverified |
| SSH | Links off by default | Text by default since v0.5.0 | Forced graphics and remote file URIs unverified |
| Other terminals | Unverified | Text | Unknown terminals never get graphics automatically |

### Claimed support (2026-12-22)

The user asked for terminals that say they support Kitty graphics to be enabled
without waiting for a visual check. Each one's source or changelog was read for the
commands lsa sends: anonymous chunked `a=T,t=d,f=32` images with `C=1` and `o=z`.
**Nothing was rendered.** Minimum versions are the first that should draw every image
and keep it with its row:

- WezTerm 20240128: earlier builds dropped each anonymous image when the next came.
- iTerm2 3.6.7: earlier versions never displayed chunked images without an id. Before
  3.7.10 images may sit a few points left of their cell.
- Konsole 22.04: scaling is coarse, so expect blocky images, more so on HiDPI.
- Warp: March 2025 changelog; not on Windows. Rio 0.4.12: earlier versions let images
  drift once scrollback filled. Kaku is a WezTerm fork.

Not enabled: Contour (0.8.0 rejects `o=z`; revisit at 0.9), VS Code (images are off by
default and nothing reveals the setting), and Alacritty, foot, Windows Terminal, VTE
terminals (GNOME Terminal, Ptyxis), mintty and Zed, where no Kitty graphics were found.

### v0.9.0 hosted results (2026-12-22)

- [PR 14](https://github.com/yungibly/lsa/pull/14) (`039e505`) merged after all
  five CI jobs passed. The tag points to its merge commit `56abf30`.
- All eleven [release jobs](https://github.com/yungibly/lsa/actions/runs/50961671352)
  passed on the first attempt: tests on native ARM64/x86-64 macOS and musl Linux,
  Homebrew installs on Apple Silicon, Intel Mac and Linux, and the tap update.
  The macOS jobs include the video and PDF tests.
- Peak memory at 8, 24 and 72 previews is flat to 0.3 MiB on every platform:
  about 27.4 MiB on Apple Silicon and 22-23 MiB elsewhere.
- The four public archives match `SHA256SUMS` and the formula the release job
  pushed. The public x86-64 Linux binary reports `lsa 0.9.0` and lists correctly.
- Nothing here shows how images look in a real terminal.
- Added after the release: a unit test that files iCloud has not downloaded are never
  read. Only the macOS kernel can mark a file that way, so the test supplies the flag.
  Its value and when downloads start were checked against Apple's
  [TN3150](https://developer.apple.com/documentation/technotes/tn3150-getting-ready-for-data-less-files)
  and XNU source. Not tried with real iCloud files; the user rarely uses iCloud.

### v0.8.0 user confirmation (2026-12-22)

The user reported the pending visual checks as all good. Which items, terminals,
versions and geometry were not recorded.

### v0.8.0 local verification (2026-12-18)

Run on x86-64 Linux (Intel Core i7-4790) across merged PRs #9, #10, #11 and the
`release/v0.8.0` branch:

- Formatting, Clippy with warnings denied, and 115 Rust tests pass, covering
  dangling image symlink layouts, `size()` rounding, `BlockDevice`/`CharDevice`
  `LS_COLORS`, bounded 128-slot `FormatCache` across `-lR`, POSIX ACL name
  resolution (`-e` vs `-en`), space-separated option arguments, compact 32-byte
  `Entry` layout, `extended::Probe` stack `listxattr` / `ENOTSUP` paths,
  direct premultiplied compositing, scanline downscaling, EXIF IFD1 thumbnail
  extraction, and v4 compressed cache records (`LSATHM04`/`LSATHM4M`).
- All 279 headless PTY/CLI scenarios (`pty`, `layout`, `cache`, `thumbnails`,
  `gallery`, `recursive`) pass, including umask-002 safe layout checks and the
  dangling-image-links regression case. `check_decoder_memory` in
  `tests/check_gallery.py` now takes the median of three runs while keeping the
  24 MiB threshold unchanged to avoid single-sample ARM64 macOS VM jitter.
- Paired 7-run benchmarks against `v0.7.1` show byte-identical SHA-256 text
  output across all five text workloads (15.7%–19.7% faster on 10,000-entry TTY
  and long listings; 2.08× faster on 5,050-entry `-lR`), 33.5% faster on
  40-PNG grids, 61.3× faster on 64 EXIF 4K JPEGs, and 2.63×–3.92× faster on
  warm 64/128-entry grids; see [benchmarks](../benchmarks/README.md).
- Release-tool tests, `scripts/release.py validate --tag v0.8.0`, and
  `scripts/package.py` pass locally. Real-terminal rendering verification of
  v0.8.0 was confirmed later (above).

### v0.8.0 hosted results (2026-12-18)

- [PR #9](https://github.com/yungibly/lsa/pull/9) (`0ea623d`),
  [PR #10](https://github.com/yungibly/lsa/pull/10) (`a4ea7db`),
  [PR #11](https://github.com/yungibly/lsa/pull/11) (`6096ebc`), and
  [PR #12](https://github.com/yungibly/lsa/pull/12) (`a3e0bc3`) each merged
  after all five CI jobs passed, covering native ARM64/x86-64 macOS and musl
  Linux plus Rust 1.88 ([PR #12 CI run](https://github.com/yungibly/lsa/actions/runs/50438414556)).
- The [v0.8.0](https://github.com/yungibly/lsa/releases/tag/v0.8.0) tag points
  to merge commit `a3e0bc3`, whose tree matches the checked PR #12 head
  `eca9c7f`. All eleven
  [release jobs](https://github.com/yungibly/lsa/actions/runs/50439003866)
  passed on the first attempt: four platform archives with individual checksums
  and `SHA256SUMS`, Homebrew installs on Apple Silicon, Intel Mac and Linux,
  and the automatic `yungibly/homebrew-tap` update.
- The tap formula (`Formula/lsa.rb`) reports `0.8.0`, and all four archive
  SHA-256 hashes match `SHA256SUMS`:
  - Apple Silicon (`aarch64-apple-darwin`):
    `f65a642a81b4d945cb43dec8e6dc3a62a3ffe6bc88aeacec2135548dedf684ab`
  - Intel Mac (`x86_64-apple-darwin`):
    `6191c8fae3b680cee99782ed729b8dd664d0c134ceefaf1b3644742ef9dbea70`
  - ARM64 Linux (`aarch64-unknown-linux-musl`):
    `fbcf77b65243ed7b5867850313d7cf3b5b4a79fee59f630bcf7568f688b4c96d`
  - x86-64 Linux (`x86_64-unknown-linux-musl`):
    `ea67274045eb8647bd852c795be826e3ce34d310dd5a0392ebff5522a0236729`
- The public x86-64 Linux archive passed `sha256sum -c SHA256SUMS`, `--version`
  (`lsa 0.8.0`), `--diagnose --cache-dir` (`lsa-thumbnails-v4`, 256 slots,
  78,972,245-byte cap, `kitty=true` under `TERM=xterm-rex`), space-separated
  `--fields size`, and plain pipe smoke checks. Real-terminal rendering of
  v0.8.0 was confirmed later (above).

### Rex graphics (2026-11-18, v0.7.1)

In Rex, `lsa --grid` printed a notice and fell back to the long text view.
`--diagnose` showed `terminal=rex`, `version=0.1.0-preview.20`, `kitty=false`
and `reason=unknown terminal`: detection only recognized Ghostty and Kitty names.
Rex is a new multiplexer, still in preview. The user then ran
`lsa --protocol=kitty img-test` and reported that images drew correctly and
remained in scrollback. Rex preview builds update without changing the version
number, so the exact build is not recorded; the macOS version and
architecture were not supplied. This report is about graphics only; Nerd Font
icon rendering in Rex is still unconfirmed.

v0.7.1 adds `TERM_PROGRAM=rex` and `TERM=xterm-rex` to the recognized hints.
The user agreed not to query terminal capabilities: it would add a round trip
to every listing, and the project already rules out input handling.

After upgrading to v0.7.1, the user confirmed that `lsa img-test` and
`lsa --grid` show images in Rex without `--protocol=kitty`, and that the default
Nerd Font icons render there. The font was not recorded. Comparing
`lsa -C --no-images` with `--icon-style=portable`, the user reported that the
portable symbols displayed as described (folders `▸`, Markdown/TOML `≡`, code
`λ`, links `↗`, other files `·`), with no empty boxes or misaligned columns. This closes the 2026-11-06 Rex icon report below.

### v0.7.1 local verification (2026-11-18)

Run on x86-64 Linux, in a shell session that itself ran inside Rex
(`TERM=xterm-rex`):

- Formatting, Clippy with warnings denied, and 109 Rust tests pass. A new unit
  test covers the recognized hints, including case and prefix mismatches and
  `TERM=dumb`.
- 30 headless PTY checks pass, 9 of them new. Rex hints (either variable alone
  or both) produce grids automatically and with `--grid`, byte-identical to
  `--protocol=kitty`. tmux inside Rex, SSH from Rex and `TERM=dumb` keep text
  and print one `--grid` notice naming the reason.
- Cache, thumbnail, gallery and recursive checks pass. Layout/style checks
  (115) pass with umask 022. Under this machine's umask 002, a long-view
  permission count in `check_layout.py` fails, both before and after this
  change: `-rw-rw-r--` contains `-rw` twice. CI uses umask 022.
- Release-tool tests pass. This is environment-variable simulation; real Rex
  rendering evidence is the user report above.

### v0.7.1 hosted results (2026-11-18)

- [PR #6](https://github.com/yungibly/lsa/pull/6) merged after
  [all five CI jobs](https://github.com/yungibly/lsa/actions/runs/44437218553)
  passed, covering native ARM64/x86-64 macOS and musl Linux plus Rust 1.88.
  Each platform ran the complete headless suite, including the new Rex cases.
- The v0.7.1 tag points to merge commit `7215b06`, whose source tree matches the
  checked PR head `c297997`. All eleven
  [release jobs](https://github.com/yungibly/lsa/actions/runs/44437842850)
  passed on the first attempt: four platform archives with individual
  checksums and `SHA256SUMS`, Homebrew installs on Apple Silicon, Intel Mac and
  Linux, and the automatic tap update.
- The tap formula reports 0.7.1, and all four archive hashes match the
  published `SHA256SUMS`. Apple Silicon SHA-256:
  `e0a015deb65479da3324e6f2c053d92088bfb51b71385c2f52685ede35dd33b5`.
- The public x86-64 Linux archive passed its checksum, version, plain pipe
  output and help-text checks. SHA-256:
  `b6df61492e3aba9201a62cc7b79877076a6a17b0c537fa27bfb31b4795b5e6f2`. It ran in
  the agent's shell inside a Linux Rex build (`TERM_PROGRAM=rex`,
  `TERM=xterm-rex`, `TERM_PROGRAM_VERSION=0.0.1794859600-g40b90d`). Without an
  override it reported `kitty=true`, chose the grid for `--grid` and emitted
  Kitty image commands automatically. Simulated tmux and SSH inside that session
  kept text, each with one notice. This checks detection and emitted bytes on a
  second Rex build, not visible rendering.

### User follow-up (2026-11-06)

The user reported completing the v0.6.0 checks successfully and then reported
that Nerd Font icons were missing while using Rex. Terminal version, geometry,
font and transport details were not supplied, so this report is not assigned
to a particular row or protocol above. v0.7.0 removes the terminal-name icon
restriction; the user confirmed Rex icon rendering on v0.7.1 (2026-11-18).

### v0.7.0 local verification (2026-11-06)

- Formatting, Clippy with warnings denied, and 111 Rust tests pass on arm64
  macOS. CLI checks cover style selection, invalid options, icon visibility in
  pipes and explicit forced output.
- 115 headless layout/style checks pass, including Nerd/portable glyph output
  under Rex-like, Kitty, unknown-terminal, absent `TERM_PROGRAM`, tmux, screen,
  zellij and SSH environments. These simulate environment variables; they do
  not establish actual rendering support in those terminals.
- Graphics selection and image processing are unchanged. The fix removes a
  terminal-name comparison; it adds no font probing, subprocesses or per-entry
  queries. Release-tool tests pass.

### v0.7.0 hosted results (2026-11-06)

- [PR #4](https://github.com/yungibly/lsa/pull/4) merged after
  [all five CI jobs](https://github.com/yungibly/lsa/actions/runs/42311139648)
  passed, covering native ARM64/x86-64 macOS and musl Linux plus Rust 1.88.
  Each platform runs the complete headless suite, including the new icon matrix.
- The v0.7.0 tag points to merge commit `99c282a`, whose source tree matches the
  checked PR head. The
  [release workflow](https://github.com/yungibly/lsa/actions/runs/42311685398)
  built and published all four platform archives with individual checksums and
  `SHA256SUMS`.
- The public Apple Silicon archive passed checksum, version, Nerd/portable
  icon output, multiplexer-environment, visibility and pipe smoke checks.
  SHA-256: `fc6dfb8614f7ef33610a09392ff495469251a53e7699f89aac19c9ee5c8f22d3`.
  This verifies emitted glyphs, not Rex's font rendering.
- All eleven release jobs passed on the first attempt, including Homebrew
  installs on Apple Silicon, Intel Mac and Linux, and the automatic tap update.
  The tap's version and Apple Silicon archive hash match the public release.

### v0.6.0 local verification (2026-11-06)

- Formatting and Clippy with warnings denied pass; 110 Rust tests pass on
  arm64 macOS, including real xattrs, macOS ACLs/file flags, symlink policies,
  deep recursion, cycle/error continuation and dot-entry metadata.
- 257 headless PTY scenarios pass. Nine new recursive cases verify one shared
  preview budget across directory sections, complete names after exhaustion,
  cycle handling, cursor limits and unchanged terminal modes.
- Nine Ghostty terminal-core checks pass via tui-test 0.1.0-beta.5:
  long-column alignment, colors, links, wrapping, scrollback and fallback.
  This backend parses but does not draw Kitty images.
- Release packaging validates the archive checksum and runs the extracted
  binary's version and mixed-listing smoke tests. Release-tool unit tests pass.
- Some local system-format fixture conversions (HEIC, AVIF, PSD) were unavailable
  to `sips`; the gallery checks reported those skips. This pass does not add
  new visual evidence for those formats. Hosted platform results are recorded
  after CI and release completion.
- The first hosted attempt could not start its ARM Mac job because GitHub
  retired the macOS 14 image on November 2. Build and Homebrew jobs now use
  macOS 15; `MACOSX_DEPLOYMENT_TARGET=14.0` still sets the binary's minimum.

The latest recorded real-renderer evidence remains the v0.5.0 Ghostty demo
above; the subsequent v0.6.0 user pass is noted separately with its limits.
Application measurements are in
[benchmarks](../benchmarks/README.md).

### v0.6.0 hosted results (2026-11-06)

- [PR #2](https://github.com/yungibly/lsa/pull/2) was merged after
  [all five CI jobs](https://github.com/yungibly/lsa/actions/runs/42304434761)
  passed: both native macOS architectures, both native musl Linux architectures,
  and Rust 1.88 plus release tooling. The release tag points to merge commit
  `5823fe1`, whose tree is identical to the checked PR head.
- The [release workflow](https://github.com/yungibly/lsa/actions/runs/42305020841)
  first stopped at the ARM Mac gallery-memory assertion: one 8-versus-24-preview
  sample measured 40.44 versus 67.98 MiB (27.55 MiB difference, above the
  unchanged 24 MiB guard). All other platform jobs passed.
- Investigation found no decoder/pool/ImageIO changes from v0.5.0. Seven local
  paired trials of each version stayed within 1.10 MiB of growth; three further
  trials each at 8, 24 and 96 previews plateaued around 50 MiB in both versions.
  These local samples do not reproduce the hosted VM's native allocator state.
  The failed ARM job was retried without changing code or the memory threshold.
  Explained on 2026-12-22: the check read resident size, which counts freed blocks
  that malloc keeps; memory in use does not grow. See v0.9.0 in the benchmarks.
- The unchanged retry passed. All eleven release jobs completed successfully,
  including four platform archives, Homebrew installs on Apple Silicon, Intel
  Mac and Linux, and the automatic tap update.
- [v0.6.0](https://github.com/yungibly/lsa/releases/tag/v0.6.0) is public, with
  four archives, individual checksums and `SHA256SUMS`. The downloaded Apple
  Silicon archive passed checksum, version, plain-output, format precedence,
  dot-entry, symlink, recursion and metadata-option smoke checks. Its SHA-256 is
  `87ed9e0d2e105ae0a7528de9f44ed14557535f97075cd40494cc96243600c31f`, matching
  the [0.6.0 tap formula](https://github.com/yungibly/homebrew-tap/blob/main/Formula/lsa.rb).

### v0.5.0 hosted results (2026-09-28/29)

- [CI at eadbdc0](https://github.com/yungibly/lsa/actions/runs/36502914797)
  passed all five jobs.
- The [release workflow](https://github.com/yungibly/lsa/actions/runs/36503290801)
  passed all eleven jobs without retries: native builds, Rust 1.88,
  publication, Homebrew installs on arm64/Intel macOS and x86-64 Linux, and the
  tap update.
- The public Apple Silicon archive passed checksum, version, plain pipe output,
  six ImageIO previews, SSH text fallback, links and `--diagnose` checks.
- On the macOS runners, sips could not write AVIF, so AVIF decoding was checked
  locally only. HEIC, TIFF, PSD and 18 MP JPEG decoding passed there, including
  on Intel.
- The [first CI run](https://github.com/yungibly/lsa/actions/runs/36502342540)
  failed on the arm64 macOS runner. That VM lacks Apple Silicon's hardware
  scaler, and ImageIO printed "IOServiceMatchingfailed for:
  AppleM2ScalerCSCDriver" to stderr. Since eadbdc0, stderr is silenced while
  ImageIO workers run (lsa writes nothing there meanwhile).

Earlier versions' results are linked from their tags' workflow runs on GitHub.

## Ghostty check for v0.6.0

Run from this repository in Ghostty and record Ghostty version, OS, cell/pixel
geometry and transport (direct, multiplexer, SSH):

```sh
./target/release/lsa img-test                         # parallel decode, JPEG via ImageIO
./target/release/lsa --grid --thumbnail-size=6 img-test
./target/release/lsa -l img-test/generated            # miniatures, red dangling link, "-" sizes
./target/release/lsa -C img-test/generated            # columns filled downward
./target/release/lsa -x img-test/generated            # rows filled across
./target/release/lsa -la img-test/generated           # dots, full details and total
./target/release/lsa -R --preview-limit=3 img-test/generated  # shared recursive budget
./target/release/lsa -le@ src                         # optional metadata rows
TERM=xterm-256color ./target/release/lsa --grid img-test         # prints a --grid notice
```

System formats on macOS, from the existing fixtures:

```sh
mkdir -p target/visual-checks/system-formats
for format in heic avif tiff psd; do sips -s format $format img-test/generated/landscape.png --out target/visual-checks/system-formats/landscape.$format; done
sips -s format heic img-test/shutterstock_1798373137.jpg --out target/visual-checks/system-formats/photo.heic
sips -s format tiff img-test/generated/transparent.png --out target/visual-checks/system-formats/transparent.tiff
./target/release/lsa --grid target/visual-checks/system-formats
```

Look for:
- thumbnails that match their sources (upright, colors, transparency checker);
- rows appearing progressively in a large gallery;
- earlier images still intact after scrolling back past several listings;
- ordinary filenames readable on a light theme;
- Command-click opening files and folders.

Any HEIC/HEIF, AVIF or camera RAW files from a real camera or phone are the
most useful additional samples.

## Headless checks

PTY tests replay emitted bytes against a small cursor model and decode every
image payload, inflating `o=z` data. They establish bytes, placements and
budgets, not visible rendering. `tests/check_ghostty_vt.py` adds Ghostty's own
parser for the text layer. Neither measures terminal rendering time or image
memory.
