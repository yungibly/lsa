# Thumbnail cache

Opt-in and bounded. Automated tests cover macOS and Linux CI targets. The user
passed the supplied Ghostty commands at `7050349`; later changes (replacement
policy, v3/v4 records, parallel workers) have automated coverage.

## Controls and lazy behavior

- `--cache-dir=PATH` (or `--cache-dir PATH`) enables storage in
  `PATH/lsa-thumbnails-v4/`. No environment variable or default user cache path.
- `--no-cache` wins regardless of option order and disables reads and writes.
- `--clear-cache --cache-dir=PATH` clears known thumbnail slots and staging, then
  exits. Paths, `--diagnose`, and `--no-cache` cannot accompany clear. It returns
  status 1 on contention or storage errors, and succeeds without creating a missing
  namespace. The lock file and unrelated files remain. Other invocations can
  populate the cache again after clear releases the lock.
- `--cache-stats` reports hits, misses, successful writes, and cache errors to
  stderr. Errors include corruption, inaccessible storage, and lock contention;
  collisions and absent records are ordinary misses. A miss and failed write can
  count two errors. Disabled/unused caches report zeros. This flag is for measuring
  the experiment; normal successful listings remain quiet.
- `--diagnose` reports the configured directory, namespace, slots, and byte cap
  without opening storage. Text-only layouts, pipes, entries without preview candidates,
  and exhausted attempt/byte budgets do not initialize or access the cache.

The cache object is invocation-local and shared across operands and decode
workers. Workers take a process-local lock only around lookups and insertions,
never while reading sources or decoding; `flock` then serializes processes.
Two workers decoding the same source identity at once can both miss before the
first write lands (bounded by the lookahead window); warm listings are exact.
Storage opens
lazily on the first eligible, budgeted preview with a readable bounded source.
Long-view miniatures use their own pixel geometry in the same cache keys. Built-in
artwork never opens the cache. Initialization failure is remembered for the invocation. Ordinary cache failures
fall back to decoding; decoding failures keep the original entry and show error artwork.

## Identity and records

Each 80-byte key contains the version, source device/inode, byte size, nanosecond
mtime and ctime, and thumbnail pixel width/height. Including ctime handles edits
that restore mtime. The source is opened and checked as a regular file within the
32 MiB input cap before lookup, so warm records cannot bypass source access or
file-type checks. An fd metadata recheck follows a hit and precedes insertion.
Sources that change during decoding are not inserted.

Symlinks and hard links to the same source share its key. Retargeting/replacement
changes identity; changing geometry changes the key. Names, tile cell coordinates,
terminal image IDs, and placements are never cached. The record holds an 85-byte
header — the complete 80-byte key, a one-byte encoding flag (`0` for raw RGBA,
`1` for zlib-compressed Kitty `o=z` bytes), and a four-byte CRC32 checksum over
the key, flag, and payload bytes — followed by the ready-to-transmit Kitty
payload bytes (`{slot:03}.kty`). Storing compressed payloads directly eliminates
zlib re-compression on every warm hit and cuts on-disk size substantially while
keeping wire output byte-identical to a cold decode. The version must change
when the record, decoder/limits, orientation, resize, compression, or checker
transform changes. Both the namespace and record magic are versioned.

A checksum of the key chooses one of 32 groups, each containing eight slots
(256 total slots). A lookup probes only that group. A hit requires the complete
key to match; hash collisions cannot return another source's thumbnail. Reads
validate regular-file type, bounded/exact length (exact `width * height * 4`
for raw records, or `1..=width * height * 4` for compressed records), and
checksum before returning the payload. Truncation, corruption, and old versions
become misses and are replaced after a successful decode. CRC32 detects
accidental corruption, not malicious forgery. Identity assumes trustworthy
filesystem metadata; there is no source-content hash.

## Storage and concurrency

The initial direct-mapped cache had avoidable collisions even for small listings.
It uses eight candidate slots per key across 32 groups (256 total slots, up from
64 in v3). Lookup reads at most eight bounded headers, with only one candidate
file open at a time; matching records are length/checksum-validated before use.
An invalid earlier candidate cannot hide a valid hit later in the group.
Insertion checks the same candidates under its exclusive lock: replace an
existing copy of the key first, otherwise use a missing/unreadable/malformed-header
slot, otherwise choose a victim in the full group. Rechecking prevents
concurrent decoders inserting duplicate keys into free slots. There is still no
directory scan, index, access-time update, or background cleaner, and hits do
not write anything.

Full groups choose a victim using a per-invocation randomly seeded standard-library
hash of the complete key. This avoids the systematic eviction cycles seen in FIFO
trace models for repeated listings above capacity. No extra dependency, persistent
random state, or hit-time write is needed. The seed is created only when optional
storage opens. Random replacement can vary individual hit rates and latency; it
does not promise a particular hit rate or outperform every policy in every workload.
Old source/geometry versions can occupy slots until replaced or cleared, and even
256 total slots do not guarantee 256 simultaneously useful hits.

The namespace is v4 because records now store compressed Kitty payloads (`o=z`
or raw fallback) directly alongside a 1-byte encoding flag, and slot capacity
expanded to 256. The record magic also names the platform (`LSATHM4M` on macOS,
`LSATHM04` elsewhere), so a cache directory shared between machines never serves
another decoder's output. Older v1/v2/v3 storage is left alone; there is no
migration scan. `--clear-cache` affects the current namespace only; old
namespaces may be removed by hand when no older lsa uses them. The storage bound
below is per namespace.

At most 256 records plus one staging file contain lsa-written data. Each is at
most 307,285 bytes (85-byte header plus the 320×240×4 uncompressed payload
ceiling), for **78,972,245 bytes** total (~75.31 MiB hard worst-case cap).
Because typical thumbnails compress well with zlib, a full 256-slot grid cache
typically occupies around 4–5 MiB. One persistent empty lock file is additional.
This is a bound on file contents in the current namespace, not filesystem
block/metadata overhead, externally supplied files, or the sum of independently
selected cache directories.

All processes share the same permanent lock inode. Nonblocking shared locks cover
reads; exclusive locks cover insertion and clear. Locks never cover decoding or
terminal output. Busy operations skip caching immediately. Serialization bounds
staging to one file and prevents readers retaining old unlinked records while
writers refill slots. Processes need to honor local Unix `flock` semantics; network
filesystem behavior is unverified. Filesystem calls themselves have no timeout.

Writers remove stale staging, create it exclusively, write a complete record,
and rename it atomically over its slot. Failed writes attempt staging cleanup;
interrupted writes leave at most the reserved staging file for the next writer or
clear. No fsync is performed: this disposable cache promises atomic publication,
not survival of a power loss. Invalid post-crash records recover by decoding.

The namespace is private (0700), owned by the current user; files are created 0600.
Namespace and record opens refuse final-component symlinks. File operations use an
open directory descriptor, and clear removes only known names without following
symlinks. Read-only storage can serve existing hits; misses still decode if writes
fail. The selected parent path follows normal filesystem path resolution.

## Evidence and next decision

`cargo test --locked` covers identity/mtime restoration, replacement, link sharing
and retargeting, geometry, corruption, obsolete versions, oversized records,
collision eviction, the full storage cap, stale staging, read-only storage, source
permissions, lock contention, safe clear, and symlink refusal. Additional tests
verify coexistence of colliding keys, full-group eviction, duplicate prevention,
valid hits behind malformed candidates, and reuse of the prior slot namespace.
`python3 tests/check_cache.py` adds 23 release-binary PTY/CLI scenarios including
lazy paths, exact output equivalence, budgets across operands, concurrent fresh
processes, source replacement with FIFO/oversized files, and graceful fallback.

[The measurements](../benchmarks/README.md) compare v0.8.0 against v0.7.1: storing
compressed Kitty payloads directly and expanding to 256 slots improved warm
64-image grids from 33.02 ms to 12.54 ms (2.63× faster, 4.83× less CPU) and warm
128-image grids from 99.58 ms to 25.39 ms (3.92× faster, 9.37× less CPU) while
emitting identical decoded pixels. Keep the cache opt-in with its bounded
per-namespace storage cap; default cache locations need a concrete daily-use
requirement. Current output is always inline; budgets are shared across the
invocation, including warm hits.
