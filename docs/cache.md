# Thumbnail cache

On by default and bounded to 128 MiB. Automated tests cover macOS and Linux CI
targets; the default location still needs daily use on a real Mac.

Cached thumbnails are small readable copies of your images. They stay on disk,
readable only by you, after the original is moved or deleted, until newer ones
replace them or you run `lsa --clear-cache`. Use `--no-cache` to leave none.

## Controls and lazy behavior

- By default storage is `lsa/lsa-thumbnails-v5/` under `$XDG_CACHE_HOME` if that
  is an absolute path (on macOS too), else `~/.cache` on Linux or
  `~/Library/Caches` on macOS.
- The default is skipped, silently, without an existing HOME or when that directory
  (or its nearest existing parent) belongs to another user. `sudo` often keeps the
  caller's HOME, and must not leave root-owned files there.
- `--cache-dir=PATH` (or `--cache-dir PATH`) uses `PATH/lsa-thumbnails-v5/` instead.
- `--no-cache` wins regardless of option order and disables reads and writes.
- `--clear-cache` deletes cached thumbnails and staging from the default or
  selected directory, then exits. Paths, `--diagnose`, and `--no-cache` cannot
  accompany it. It returns status 1 on contention or storage errors, and succeeds
  without creating a missing namespace. The lock file and unrelated files remain.
  Other invocations can populate the cache again after clear releases the lock.
- `--cache-stats` reports hits, misses, successful writes, and cache errors to
  stderr. Errors include corruption, inaccessible storage, and lock contention;
  collisions and absent records are ordinary misses. A miss and failed write can
  count two errors. Disabled/unused caches report zeros. Normal successful
  listings remain quiet.
- `--diagnose` reports the configured directory, namespace, and byte cap
  without opening storage. Text-only layouts, pipes, entries without preview candidates,
  and exhausted attempt/byte budgets do not initialize or access the cache.

The cache object is invocation-local and shared across operands and decode
workers. Lookups run in parallel without a lock. Insertions take a process-local
lock, never held while reading sources or decoding; `flock` serializes writing
processes. An invocation stops using storage after an eighth of `--preview-time`
(250 ms by default; no limit with `none`) spent on insertions and on lookups that
found nothing, so a slow home directory delays a listing by about that much and
fills the cache over several listings. Hits are not counted: they replace decoding,
which usually reads more from the same disk.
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
payload bytes. Storing compressed payloads directly eliminates
zlib re-compression on every warm hit and cuts on-disk size substantially while
keeping wire output byte-identical to a cold decode. The version must change
when the record, decoder/limits, orientation, resize, compression, or checker
transform changes. Both the namespace and record magic are versioned.

A 64-bit FNV-1a hash of the key names the record: `{shard:02x}/{hash:016x}`, in
one of 128 shard directories. A lookup opens that one file. A hit requires the
complete stored key to match, so a hash collision is a miss and cannot return
another source's thumbnail. Reads validate regular-file type, bounded/exact length
(exact `width * height * 4` for raw records, or `1..=width * height * 4` for
compressed records), and checksum before returning the payload. Truncation,
corruption, and old versions become misses and are replaced after a successful
decode. CRC32 detects accidental corruption, not malicious forgery. Identity
assumes trustworthy filesystem metadata; there is no source-content hash.

## Storage and concurrency

Each shard holds at most 1 MiB of records, counted in whole 4 KiB blocks as they
occupy the disk: thousands of 1.5 KB miniatures would otherwise take several times
the limit, and slow every insertion. An insertion lists only its own shard
and, if the new record would exceed the limit, deletes that shard's oldest records
until it fits. There is no index, whole-cache scan, access-time update, or
background cleaner, and hits write nothing. Eviction is therefore by insertion
age, not last use.

The bound is bytes, not a record count: 128 shards plus one staging file, at most
**134,529,024 bytes** (128.3 MiB) and 32,768 records. Typical grid thumbnails
compress to about 12 KB, so that is on the order of 9,000 of them. v4 had 256 fixed slots, and a directory
of 256 images never fully hit because its own entries evicted each other.
This bounds records in the current namespace, not directories and other filesystem
metadata, externally supplied files, or the sum of independently selected cache
directories.

The namespace is v5 because the layout changed and 1/8-scale JPEG decoding changed
pixels. The record magic also names the platform (`LSATHM5M` on macOS, `LSATHM05`
elsewhere), so a cache directory shared between machines never serves another
decoder's output. Older storage, which was opt-in, is left alone; there is no
migration scan. `--clear-cache` affects the current namespace only; old namespaces
may be removed by hand when no older lsa uses them.

Reads take no lock: records are published by rename and never modified, so an open
one stays complete even if it is evicted meanwhile. Insertion and clear take a
nonblocking exclusive lock on a permanent lock inode. It never covers decoding or
terminal output, and a busy write is skipped immediately. Serialization bounds
staging to one file. Processes need to honor Unix `flock` semantics; the lock is
opened for writing where possible because NFS requires that, but network filesystems
are otherwise unverified. Filesystem calls themselves have no timeout. Nothing is
written past a process file size limit (`ulimit -f`), which would end lsa.

Writers remove stale staging, create it exclusively, write a complete record,
and rename it atomically into its shard. Failed writes attempt staging cleanup;
interrupted writes leave at most the reserved staging file for the next writer or
clear. No fsync is performed: this disposable cache promises atomic publication,
not survival of a power loss. Invalid post-crash records recover by decoding.

The namespace is private (0700), owned by the current user; files are created 0600.
Namespace and record opens refuse final-component symlinks. File operations use an
open directory descriptor, and clear removes only known names without following
symlinks. Read-only storage can serve existing hits; misses still decode if writes
fail. The selected parent path follows normal filesystem path resolution.

## Evidence

`cargo test --locked` covers identity/mtime restoration, replacement, link sharing
and retargeting, geometry, corruption, obsolete versions, oversized records, 1,024
coexisting records, oldest-first eviction within the byte limit, hash collisions,
default-directory rules, stale staging, read-only storage, source permissions, lock
contention, safe clear, and symlink refusal. `python3 tests/check_cache.py` adds 29
release-binary PTY/CLI scenarios including lazy paths, the default location, exact
output equivalence, budgets across operands, concurrent fresh processes, source
replacement with FIFO/oversized files, and graceful fallback.

[The measurements](../benchmarks/README.md) record why it is on by default: a warm
256-photo listing costs a few percent of an uncached one, and filling the cache
adds little to the first. Budgets are shared across the invocation, including warm
hits.
