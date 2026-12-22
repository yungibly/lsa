# Application measurements

Paired measurements compare a saved "before" binary with the current release
build. The harnesses run warmups, then fresh processes in alternating order. They
drain output from a pipe or from a 122×40 PTY with 8×17-pixel cells, without a
renderer, with stdin at `/dev/null`. `wait4` reports child CPU time and peak RSS;
elapsed time ends when the child exits. OS caches are warm. Reports record exact
binary hashes. Fixtures and fresh reports stay under the ignored
`benchmarks/local/`; committed reports are copied explicitly. None of these
measure terminal rendering time or terminal image memory.

## v0.9.0 — 2026-12-22

Cloud x86-64 Linux VM (4 vCPUs), glibc release builds, medians of 2-7
interleaved runs, 122×40 PTY with 8×17-pixel cells drained without a renderer,
OS caches warm, thumbnail cache off, `--preview-time=none`. Synthetic 4:2:0
JPEGs without EXIF thumbnails; galleries are symlinks to one photo.

| Case | v0.8.0 | v0.9.0 | Notes |
| --- | ---: | ---: | --- |
| One 12 MP JPEG | 107.2 ms | 26.3 ms | |
| One 12 MP progressive JPEG | 220.6 ms | 11.1 ms | DC scans only |
| One 24 MP JPEG | error tile | 46.6 ms | above the full decoder's 16 MP limit |
| 64 × 12 MP, grid | 1,711 ms (6.5 s CPU) | 375 ms (1.4 s CPU) | 4.6× faster |
| 256 × 12 MP, grid | 6,724 ms (26.0 s CPU) | 1,454 ms (5.6 s CPU) | fits the default 2 s limit |
| 64 × 12 MP, `--thumbnail-size=12` | 1,742 ms | 409 ms | |

Thumbnail cache, same machine: 256 distinct files in a grid, v4 (256 slots, which
its own entries kept evicting) against v5. "Cold" fills an empty cache. Medians of
3-5 runs, except single v4 runs for the photos.

| Files | Version | No cache | Cold | Warm |
| --- | --- | ---: | ---: | ---: |
| 256 icons (1.1 MB) | v0.8.0 | 54.4 ms | 64.5 ms | 46.2 ms |
| | v0.9.0 | 52.8 ms | 61.1 ms | 25.9 ms |
| 256 small PNGs (55 MB) | v0.8.0 | 132.2 ms | 140.6 ms | 83.2 ms |
| | v0.9.0 | 126.5 ms | 151.0 ms | 40.0 ms |
| 256 × 12 MP JPEGs (743 MB) | v0.8.0 | 6,457 ms | 6,289 ms | 2,423 ms |
| | v0.9.0 | 1,406 ms | 1,401 ms | 32.7 ms |

Peak memory while drawing 5 MB JPEGs in a grid, on GitHub's macOS 15.8 runners
(range over five runs each). "Resident" is `ru_maxrss`; "footprint" is what the system
charges to the process, without blocks already freed that it may take back.

| Images | Apple silicon, resident | Apple silicon, footprint | Intel, resident | Intel, footprint |
| ---: | ---: | ---: | ---: | ---: |
| 8 | 36-49 MiB | 22-29 MiB | 39-40 MiB | 23-26 MiB |
| 72 | 69-93 MiB | 22-25 MiB | 40-41 MiB | 23-26 MiB |
| 288 | 77-101 MiB | 23-26 MiB | 40-41 MiB | 23-36 MiB |

So lsa keeps nothing per image; malloc keeps a limited number of freed blocks. The
gallery check now measures footprint. On Linux, 32 photos of 12 MP peak at 21 MiB,
against 146-150 MiB in v0.8.0, because no photo is decoded at full size.

With `strace` delaying each cache system call by 1 to 10 ms, 130 small PNGs all still
preview within 0.6 s in v0.9.0 (0.1 s without the cache).

## v0.8.0 — 2026-12-18

[Report](v0.8.0.json). Local x86-64 Linux release builds (Intel Core i7-4790,
4 cores / 8 threads), two warmups and seven paired/interleaved runs; OS caches
warm, 122×40 PTY with 8×17-pixel cells drained without a renderer. Thumbnail
cache off except the `warm_cache_*` cases (which compare warm v3 vs warm v4
caches). Note: Linux `wait4` `ru_maxrss` inherits the Python harness RSS across
`fork`, so standalone child RSS is not listed below. Medians:

| Case | v0.7.1 | v0.8.0 | Notes |
| --- | ---: | ---: | --- |
| 10,000 plain names, pipe | 11.46 ms | 11.02 ms | identical SHA-256 |
| 10,000 compact columns (`-C`), PTY | 39.67 ms | 33.43 ms | -15.7% elapsed, identical SHA-256 |
| 10,000 automatic details, PTY | 59.91 ms | 48.10 ms | -19.7% elapsed, identical SHA-256 |
| 10,000 explicit `-l`, pipe | 58.73 ms | 48.60 ms | -17.2% elapsed, identical SHA-256 |
| Recursive `-lR` (50 dirs, 5,050 entries), pipe | 51.89 ms | 24.91 ms | 2.08× faster, identical SHA-256 |
| 40 generated PNGs, grid | 12.97 ms (35.5 ms CPU) | 8.63 ms (19.4 ms CPU) | -33.5% elapsed, -45.4% CPU |
| 256 folders, grid | 6.68 ms (324 KB) | 5.67 ms (221 KB) | -15.1% elapsed, -31.6% bytes |
| 64 JPEGs (2000×1400, no EXIF), grid | 1,319.62 ms (713 KB) | 1,257.31 ms (641 KB) | -4.7% elapsed, -10.1% bytes |
| 64 JPEGs (2000×1500, EXIF thumb), grid | 1,432.85 ms | 23.36 ms | 61× faster on Linux via IFD1 EXIF |
| 64 distinct PNGs, warm cache | 33.02 ms (33.2 ms CPU) | 12.54 ms (6.9 ms CPU) | 2.63× faster, 4.8× less CPU |
| 128 distinct PNGs, warm cache | 99.58 ms (123.6 ms CPU) | 25.39 ms (13.2 ms CPU) | 3.92× faster, 9.4× less CPU |

These are application costs on a warm local Linux filesystem, not macOS numbers
or terminal rendering times. macOS shares the listing/metadata/hyperlinks,
`zlib-rs`, direct premultiplied compositing, and cache v4 changes, and adds
`getattrlist`/`getattrlistat` extended-security probes and cached ImageIO
CoreFoundation/ColorSpace objects.

## v0.6.0 — 2026-11-06

[Report](drop-in.json), [harness](drop_in.py). Local arm64 macOS release builds,
two warmups and seven paired/interleaved runs; OS caches warm, thumbnail cache
off. PTY output was drained without a renderer. Elapsed medians:

| Case | v0.5.0 | v0.6.0 | Output |
| --- | ---: | ---: | --- |
| 10,000 plain names, pipe | 7.31 ms | 7.44 ms | identical |
| 10,000 compact entries, terminal | 35.81 ms | 35.89 ms | identical |
| 10,000 automatic detail entries, terminal | 51.39 ms | 51.26 ms | identical |
| 10,000 explicit `-l` entries, pipe | 26.58 ms | 47.20 ms | adds links/group, totals and extended-metadata probes |
| 40 generated PNG thumbnails, terminal | 8.12 ms | 8.14 ms | identical |
| Recursive pipe: 50 directories, 5,000 files | unsupported | 6.56 ms | 2.56 MiB peak RSS |

Ordinary names/columns, automatic details and graphics retain their previous
cost in this sample. Explicit long output does more filesystem work; its CPU
rose from 24.86 to 45.55 ms per 10,000 entries and peak RSS from 4.02 to 4.34
MiB. These are application costs on a warm local filesystem, not predictions
for network filesystems or terminal rendering. No image decoder/cache change
was made; this comparison does not measure cold source reads or cache hits.

```sh
python3 benchmarks/drop_in.py --before target/lsa-before-v060 --runs 7
```

## v0.5.0 — 2026-09-28

[Report](previews-0.5.0.json), [harness](previews.py). Before: the v0.4.0 release
binary. After: the v0.5.0 release build. Apple M4 (10 cores, 4 performance),
16 GB, macOS 27.0, two warmups and 9 paired runs, thumbnail cache off. Galleries
use 64 symlinks to one 2924×1932 JPEG from `img-test` (4.5 MB), a HEIC copy made
with `sips`, or generated folders. Medians:

| Case | v0.4.0 | v0.5.0 | Notes |
| --- | ---: | ---: | --- |
| 10,000 plain names, pipe | 9.58 ms, 4.2 MiB | 9.00 ms, 2.8 MiB | identical output |
| 10,000 long entries, pipe | 23.61 ms, 5.3 MiB | 23.07 ms, 4.0 MiB | identical output |
| 10,000 long entries, terminal | 53.10 ms | 47.09 ms | 2.88 MB → 2.51 MB of output |
| 64 JPEG photos, grid | 2,753 ms, 534 MiB | 381 ms, 53 MiB | 1.97 MB → 1.15 MB sent |
| 64 JPEG photos, long-view miniatures | 2,687 ms, 535 MiB | 378 ms, 51 MiB | |
| 256 folders, grid | 65.3 ms | 5.8 ms | 7.88 MB → 0.33 MB sent |
| Four sample images, default layout | 73.8 ms | 32.2 ms | |
| 64 HEIC photos, grid | 20 ms (artwork only) | 1,056 ms | real previews now |

Where the gains come from:

- **Memory:** the JPEG decoder's whole-file read now reserves its length once;
  about 8 MiB per photo above 4 MiB had stayed resident. A 64-photo gallery
  peaked at 561 MB with the previous binary and 24 MB with only this fix.
- **Speed:** up to four decoders in parallel. On macOS, JPEGs decode through
  ImageIO at reduced resolution. One photo previews in ~30 ms at a 9 MB peak
  footprint instead of ~40 ms at 29 MB, and 48 MP JPEG/HEIC/AVIF files peak at
  about 13-25 MB.
  Workers alone took the 64-photo gallery from 3.34 s to 0.71 s (1 to 4 workers:
  2.76, 1.40, 0.71 s; 8 workers 0.58 s at twice the memory).
- **Bytes:** zlib payloads (`o=z`) and artwork rendered once; decoded pixels are
  unchanged.
- **Listings:** name-only entries, classification computed once (and skipped for
  plain pipes), coalesced permission colors and default-foreground names.
- **HEIC:** 64 previews take about a second, and elapsed time equals CPU time,
  so ImageIO appears to serialize HEVC decoding; the 64-JPEG gallery, by
  contrast, spreads 1.5 s of CPU across four workers.

Earlier distinct-timestamp reports (below, 2026-09-10/12) measured ~530-560 ms
for 10,000 long entries on macOS 26.6.2. The same fixture takes ~23 ms on this
machine: that cost was the earlier host's local-time conversion, not lsa's.

```sh
cargo build --release --locked --examples --bins
python3 benchmarks/previews.py --before target/lsa-before-v050 --runs=9
```

## Earlier reports

| Date | Change | Reports | Harness | Summary |
| --- | --- | --- | --- | --- |
| 2026-09-22 | Automatic hyperlinks (v0.4.0) | [hyperlinks](hyperlinks.json) | [hyperlinks.py](hyperlinks.py) | Links add 0.95-4.26 ms CPU per 10,000 entries; forced-link streaming 8% cheaper |
| 2026-09-12 | Formatting and artwork efficiency (v0.3.1) | [listings](efficiency-listings.json), [artwork](efficiency-artwork.json), [images](efficiency-images.json) | [performance.py](performance.py), [artwork.py](artwork.py), [inline.py](inline.py) | 4-7% less CPU for styled/long listings, 4.8-7.5% less for artwork |
| 2026-09-10 | Long defaults, compact metadata (v0.3.0) | [listings](performance.json), [images](performance-images.json) | [performance.py](performance.py), [inline.py](inline.py) | Long-listing RSS 14% lower; one local-time conversion per entry |
| 2026-09-07 | Final artwork pass (v0.2.0) | [artwork](artwork.json) | [artwork.py](artwork.py) | 16-22% less artwork CPU, identical pixels |
| 2026-09-07 | Larger galleries, SVG/ICO (v0.2.0) | [options](gallery-options.json), [efficiency](gallery-efficiency.json) | [gallery.py](gallery.py), [inline.py](inline.py) | Rotating JPEGs after thumbnailing: 25% faster, 47% less memory |
| 2026-09-06 | Smaller grids, miniatures | [thumbnail UX](thumbnail-ux.json) | [inline.py](inline.py) | 52% fewer graphics bytes for mixed grids |
| 2026-09-05 | Inline product reset | [inline](inline.json) | [inline.py](inline.py) | Pager removed; plain output unchanged |
| Earlier | Baseline, defaults, metadata, cache, removed browser/pager | [history/](history/) | — | Superseded implementations |

[cache_working_set.py](cache_working_set.py) remains a focused cache experiment
(eight candidate slots: 100% hits for a repeated 32-source working set).
