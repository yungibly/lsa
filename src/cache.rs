//! Bounded on-disk thumbnail cache. Nothing is opened, created or looked up
//! until a budgeted preview needs it, and hits never write or take a lock.
use crate::kitty::Payload;
use std::{
    env,
    ffi::{CStr, CString, OsString},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

// Bump BOTH for changes to the record, source limits, decoder, orientation,
// resize filter, transparency checker, or other pixel transforms. Pixels
// depend on the platform decoder (ImageIO on macOS), so the magic does too.
pub const NAMESPACE: &str = "lsa-thumbnails-v5";
const MAGIC: &[u8; 8] = if cfg!(target_os = "macos") {
    b"LSATHM5M"
} else {
    b"LSATHM05"
};
/// Records live in shard directories by key hash. Each shard has its own byte
/// limit, so an insertion only ever inspects one small directory.
const SHARDS: usize = 128;
const SHARD_LIMIT: u64 = 1 << 20;
/// Records count as the whole blocks they occupy. Thousands of one-kilobyte
/// miniatures would otherwise take several times the limit on disk.
const BLOCK: u64 = 4096;
const KEY_LEN: usize = 80;
// Header: 80-byte key + 1-byte encoding flags (0=raw RGBA, 1=zlib o=z) + 4-byte CRC32.
const HEADER_LEN: usize = KEY_LEN + 1 + 4;
const RECORD_LIMIT: u64 = (HEADER_LEN + 320 * 240 * 4) as u64;
/// All shards plus the one staging file.
pub const STORAGE_LIMIT: u64 = SHARDS as u64 * SHARD_LIMIT + RECORD_LIMIT.next_multiple_of(BLOCK);
const STAGING: &CStr = c"staging.tmp";
const LOCK: &CStr = c"lock";
const FLAG_RAW: u8 = 0;
const FLAG_ZLIB: u8 = 1;

/// Where this invocation keeps thumbnails.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Location<'a> {
    Off,
    /// The user's cache directory, resolved when first needed.
    Default,
    At(&'a Path),
}

/// `$XDG_CACHE_HOME/lsa`, or the platform's cache directory under `$HOME`.
/// None when neither is usable, HOME does not exist, or the place belongs to
/// someone else: `sudo` often keeps the caller's HOME, and must not leave
/// root-owned files there.
pub fn default_directory() -> Option<PathBuf> {
    default_directory_from(env::var_os("XDG_CACHE_HOME"), env::var_os("HOME"))
}

fn default_directory_from(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let absolute = |value: Option<OsString>| value.map(PathBuf::from).filter(|p| p.is_absolute());
    let base = absolute(xdg).or_else(|| {
        absolute(home).filter(|home| home.is_dir()).map(|home| {
            home.join(if cfg!(target_os = "macos") {
                "Library/Caches"
            } else {
                ".cache"
            })
        })
    })?;
    let existing = base.ancestors().find_map(|p| fs::metadata(p).ok())?;
    // SAFETY: geteuid has no preconditions.
    (existing.uid() == unsafe { libc::geteuid() }).then(|| base.join("lsa"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key([u8; KEY_LEN]);

impl Key {
    pub fn new(meta: &Metadata, width: u32, height: u32) -> Self {
        let mut bytes = [0; KEY_LEN];
        bytes[..8].copy_from_slice(MAGIC);
        for (chunk, value) in bytes[8..].as_chunks_mut::<8>().0.iter_mut().zip([
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime() as u64,
            meta.mtime_nsec() as u64,
            meta.ctime() as u64,
            meta.ctime_nsec() as u64,
            u64::from(width),
            u64::from(height),
        ]) {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        Self(bytes)
    }

    fn dimensions(&self) -> io::Result<(u32, u32)> {
        let width = u64::from_le_bytes(self.0[64..72].try_into().unwrap());
        let height = u64::from_le_bytes(self.0[72..80].try_into().unwrap());
        if !(1..=320).contains(&width) || !(1..=240).contains(&height) {
            return Err(invalid("invalid cache dimensions"));
        }
        Ok((width as u32, height as u32))
    }

    /// Shard and record names from a stable 64-bit FNV-1a hash. Names only
    /// locate a record; a hit still requires the complete key to match.
    fn names(&self) -> (CString, CString) {
        let hash = self
            .0
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        (
            shard_name(hash as usize % SHARDS),
            CString::new(format!("{hash:016x}")).unwrap(),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub hits: usize,
    pub misses: usize,
    pub writes: usize,
    pub errors: usize,
}

/// One invocation's view of storage, shared by its decode workers.
pub struct Cache<'a> {
    location: Location<'a>,
    /// Opened once, by the first lookup; None without a place to go. Failure is
    /// remembered: inaccessible storage costs one attempt.
    store: OnceLock<Option<io::Result<Store>>>,
    /// Insertions share one staging file. Lookups need no lock.
    writing: Mutex<()>,
    /// How long to spend on lookups that find nothing and on writes before no
    /// longer using storage: a slow home directory must not cost previews.
    patience: Option<Duration>,
    /// Nanoseconds of that spent.
    overhead: AtomicU64,
    hits: AtomicUsize,
    misses: AtomicUsize,
    writes: AtomicUsize,
    errors: AtomicUsize,
}

impl<'a> Cache<'a> {
    /// `preview_time` is how long the whole listing may wait for previews.
    pub fn new(location: Location<'a>, preview_time: Option<Duration>) -> Self {
        Self {
            location,
            patience: preview_time.map(|time| time / 8),
            store: OnceLock::new(),
            writing: Mutex::new(()),
            overhead: AtomicU64::new(0),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            errors: AtomicUsize::new(0),
        }
    }

    pub fn stats(&self) -> Stats {
        let count = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
        Stats {
            hits: count(&self.hits),
            misses: count(&self.misses),
            writes: count(&self.writes),
            errors: count(&self.errors),
        }
    }

    /// Whether to look thumbnails up and store new ones.
    pub fn enabled(&self) -> bool {
        self.location != Location::Off
            && self.patience.is_none_or(|patience| {
                Duration::from_nanos(self.overhead.load(Ordering::Relaxed)) < patience
            })
    }

    fn spent(&self, start: Instant) {
        let nanos = start.elapsed().as_nanos() as u64;
        self.overhead.fetch_add(nanos, Ordering::Relaxed);
    }

    fn store(&self) -> Option<&io::Result<Store>> {
        self.store
            .get_or_init(|| match self.location {
                Location::Off => None,
                Location::At(path) => Some(Store::open(path, true)),
                Location::Default => default_directory().map(|path| Store::open(&path, true)),
            })
            .as_ref()
    }

    pub fn get(&self, key: &Key) -> Option<Payload> {
        let start = Instant::now();
        let result = match self.store()? {
            Ok(store) => store.get(key),
            Err(_) => Err(invalid("cache unavailable")),
        };
        match result {
            Ok(Some(payload)) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(payload)
            }
            other => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                self.errors
                    .fetch_add(usize::from(other.is_err()), Ordering::Relaxed);
                self.spent(start);
                None
            }
        }
    }

    pub fn put(&self, key: &Key, payload: &Payload) {
        if let Some(Some(Ok(store))) = self.store.get() {
            let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
            // Time may have run out while waiting for another worker's write.
            if !self.enabled() || crate::preview::expired() {
                return;
            }
            let start = Instant::now();
            let counter = match store.put(key, payload) {
                Ok(()) => &self.writes,
                Err(_) => &self.errors,
            };
            counter.fetch_add(1, Ordering::Relaxed);
            self.spent(start);
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn private(meta: &Metadata) -> bool {
    // SAFETY: geteuid has no preconditions.
    meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0
}

struct Store {
    directory: File,
    lock: File,
}

impl Store {
    fn open(path: &Path, create: bool) -> io::Result<Self> {
        let path = path.join(NAMESPACE);
        if create {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&path)?;
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        // Thumbnails can contain private source content. Refuse a shared namespace.
        if !private(&directory.metadata()?) {
            return Err(invalid(
                "cache namespace must be private and owned by this user",
            ));
        }
        // Keep this inode permanently: unlinking a lock can split concurrent users.
        // NFS grants an exclusive lock only to a writable descriptor, while
        // read-only storage can still serve hits.
        let flags = libc::O_RDWR | if create { libc::O_CREAT } else { 0 };
        let lock = match open_at(&directory, LOCK, flags) {
            Err(e)
                if [
                    io::ErrorKind::PermissionDenied,
                    io::ErrorKind::ReadOnlyFilesystem,
                ]
                .contains(&e.kind()) =>
            {
                open_at(&directory, LOCK, libc::O_RDONLY)?
            }
            result => result?,
        };
        let meta = lock.metadata()?;
        if !meta.is_file() || meta.len() != 0 || meta.nlink() != 1 || !private(&meta) {
            return Err(invalid("invalid cache lock"));
        }
        Ok(Self { directory, lock })
    }

    /// Records are replaced only by rename, so an open one is always complete.
    fn get(&self, key: &Key) -> io::Result<Option<Payload>> {
        let (width, height) = key.dimensions()?;
        let (shard, name) = key.names();
        let missing = |e: io::Error| match e.kind() {
            io::ErrorKind::NotFound => Ok(None),
            _ => Err(e),
        };
        let shard = match open_shard(&self.directory, &shard) {
            Ok(shard) => shard,
            Err(e) => return missing(e),
        };
        let mut file = match open_at(&shard, &name, libc::O_RDONLY) {
            Ok(file) => file,
            Err(e) => return missing(e),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || !(HEADER_LEN as u64..=RECORD_LIMIT).contains(&meta.len()) {
            return Err(invalid("invalid thumbnail record size"));
        }
        let mut header = [0; HEADER_LEN];
        file.read_exact(&mut header)?;
        if header[..KEY_LEN] != key.0 {
            return Ok(None);
        }
        let raw_len = width as usize * height as usize * 4;
        let flags = header[KEY_LEN];
        let body_len = meta.len() as usize - HEADER_LEN;
        let zlib = match flags {
            FLAG_RAW if body_len == raw_len => false,
            FLAG_ZLIB if (1..=raw_len).contains(&body_len) => true,
            _ => return Err(invalid("invalid thumbnail record encoding or size")),
        };
        let mut data = vec![0; body_len];
        file.read_exact(&mut data)?;
        if checksum(key, flags, &data).to_le_bytes() != header[KEY_LEN + 1..] {
            return Err(invalid("thumbnail checksum mismatch"));
        }
        Ok(Some(Payload::from_cached(width, height, zlib, data)))
    }

    fn put(&self, key: &Key, payload: &Payload) -> io::Result<()> {
        let (width, height) = key.dimensions()?;
        if payload.dimensions() != (width, height) {
            return Err(invalid("thumbnail dimensions do not match key"));
        }
        let raw_len = width as usize * height as usize * 4;
        let data = payload.bytes();
        let flags = if payload.is_zlib() {
            if !(1..=raw_len).contains(&data.len()) {
                return Err(invalid("thumbnail payload exceeds raw bounds"));
            }
            FLAG_ZLIB
        } else {
            if data.len() != raw_len {
                return Err(invalid("raw thumbnail length mismatch"));
            }
            FLAG_RAW
        };
        let mut record = Vec::with_capacity(HEADER_LEN + data.len());
        record.extend_from_slice(&key.0);
        record.push(flags);
        record.extend_from_slice(&checksum(key, flags, data).to_le_bytes());
        record.extend_from_slice(data);
        // Writing past this limit (`ulimit -f`) would end lsa with a signal.
        if record.len() as u64 > file_size_limit() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        // Never wait for another invocation; hold the lock only for bounded cache
        // I/O, not source reads, decoding, or terminal output.
        let _guard = self.acquire()?;
        let (shard, name) = key.names();
        let shard = match open_shard(&self.directory, &shard) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // SAFETY: valid directory fd and NUL-terminated internal name.
                if unsafe { libc::mkdirat(self.directory.as_raw_fd(), shard.as_ptr(), 0o700) } != 0
                {
                    return Err(io::Error::last_os_error());
                }
                open_shard(&self.directory, &shard)?
            }
            result => result?,
        };
        make_room(&shard, &name, record.len() as u64)?;
        remove_at(&self.directory, STAGING)?;
        let result = (|| {
            let mut file = open_at(
                &self.directory,
                STAGING,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            )?;
            file.write_all(&record)?;
            // Disposable cache: atomic publication, no fsync durability promise.
            // SAFETY: both names and directory fds remain valid for the call.
            if unsafe {
                libc::renameat(
                    self.directory.as_raw_fd(),
                    STAGING.as_ptr(),
                    shard.as_raw_fd(),
                    name.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = remove_at(&self.directory, STAGING);
        }
        result
    }

    fn acquire(&self) -> io::Result<Guard<'_>> {
        // SAFETY: lock owns an open regular-file descriptor.
        if unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Guard(&self.lock))
    }
}

fn file_size_limit() -> u64 {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit only writes to the struct it is given.
    match unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit) } {
        0 => limit.rlim_cur,
        _ => u64::MAX,
    }
}

struct Guard<'a>(&'a File);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        // SAFETY: the borrowed file remains open until this guard is dropped.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn shard_name(shard: usize) -> CString {
    CString::new(format!("{shard:02x}")).unwrap()
}

fn open_shard(directory: &File, name: &CStr) -> io::Result<File> {
    open_at(directory, name, libc::O_RDONLY | libc::O_DIRECTORY)
}

/// Remove a shard's oldest records until one of `incoming` bytes fits. The record
/// being replaced does not count.
fn make_room(shard: &File, replacing: &CStr, incoming: u64) -> io::Result<()> {
    let mut records = Vec::new();
    let mut total = incoming.next_multiple_of(BLOCK);
    for name in record_names(shard)? {
        if name.as_c_str() == replacing {
            continue;
        }
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: valid directory fd, NUL-terminated name and stat buffer.
        if unsafe {
            libc::fstatat(
                shard.as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0
        {
            // SAFETY: fstatat succeeded and filled the buffer.
            let st = unsafe { st.assume_init() };
            let size = u64::try_from(st.st_size)
                .unwrap_or(0)
                .next_multiple_of(BLOCK);
            total += size;
            records.push((st.st_mtime, st.st_mtime_nsec, name, size));
        }
    }
    if total <= SHARD_LIMIT {
        return Ok(());
    }
    records.sort_unstable();
    for (_, _, name, size) in records {
        remove_at(shard, &name)?;
        total -= size;
        if total <= SHARD_LIMIT {
            break;
        }
    }
    Ok(())
}

/// Names lsa may have written in a shard; anything else there is left alone.
fn record_names(shard: &File) -> io::Result<Vec<CString>> {
    struct Stream(*mut libc::DIR);
    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the stream was opened by fdopendir and is closed once.
            unsafe { libc::closedir(self.0) };
        }
    }
    // A separate open keeps the shard's own descriptor usable afterwards.
    let descriptor = open_shard(shard, c".")?.into_raw_fd();
    // SAFETY: fdopendir takes ownership of this fresh descriptor on success.
    let stream = unsafe { libc::fdopendir(descriptor) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: ownership was not taken; close it here.
        drop(unsafe { File::from_raw_fd(descriptor) });
        return Err(error);
    }
    let stream = Stream(stream);
    let mut names = Vec::new();
    loop {
        // SAFETY: valid stream; the entry is copied before the next call.
        let entry = unsafe { libc::readdir(stream.0) };
        if entry.is_null() {
            return Ok(names);
        }
        // SAFETY: d_name is NUL-terminated within the returned entry.
        let (name, kind) = unsafe { (CStr::from_ptr((*entry).d_name.as_ptr()), (*entry).d_type) };
        let hash = |b: &u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        if kind != libc::DT_DIR && name.count_bytes() == 16 && name.to_bytes().iter().all(hash) {
            names.push(name.to_owned());
        }
    }
}

fn checksum(key: &Key, flags: u8, payload: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&key.0);
    hasher.update(&[flags]);
    hasher.update(payload);
    hasher.finalize()
}

fn open_at(directory: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    // SAFETY: valid directory fd and NUL-terminated internal name. O_NOFOLLOW
    // rejects symlinks; O_NONBLOCK avoids hanging on an unexpected FIFO.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: openat returned a new owned descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}

fn remove_at(directory: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: valid directory fd and internal name; unlink never follows symlinks.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

pub fn clear(path: &Path) -> io::Result<()> {
    // Do not create storage on clear. A missing namespace is already empty;
    // a present namespace with a missing/bad lock must be reported, not skipped.
    match fs::symlink_metadata(path.join(NAMESPACE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        result => {
            result?;
        }
    }
    let store = Store::open(path, false)?;
    let _guard = store.acquire()?;
    for shard in 0..SHARDS {
        let name = shard_name(shard);
        let shard = match open_shard(&store.directory, &name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for record in record_names(&shard)? {
            remove_at(&shard, &record)?;
        }
        // Fails harmlessly while unrelated files remain.
        // SAFETY: valid directory fd and NUL-terminated internal name.
        unsafe {
            libc::unlinkat(
                store.directory.as_raw_fd(),
                name.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        };
    }
    remove_at(&store.directory, STAGING)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview;
    use image::{Rgba, RgbaImage};
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT: AtomicUsize = AtomicUsize::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("target/cache-tests")
                .join(format!(
                    "{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn source(&self, name: &str, color: u8) -> PathBuf {
            let path = self.0.join(name);
            RgbaImage::from_pixel(8, 4, Rgba([color, 0, 0, 255]))
                .save(&path)
                .unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn record_path(root: &Path, key: &Key) -> PathBuf {
        let (shard, name) = key.names();
        root.join(NAMESPACE)
            .join(shard.to_str().unwrap())
            .join(name.to_str().unwrap())
    }

    #[test]
    fn hits_match_decode_and_invalidate_edits_replacement_links_and_geometry() {
        let f = Fixture::new();
        let source = f.source("source.bmp", 255);
        let cache_path = f.0.join("cache");
        let cache = Cache::new(Location::At(&cache_path), None);
        let original = preview::load(&source, 32, 24, &cache).unwrap();
        assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), original);
        assert_eq!(
            (
                cache.stats().hits,
                cache.stats().misses,
                cache.stats().writes
            ),
            (1, 1, 1)
        );
        // Same inode/size/mtime, different ctime: restoring mtime cannot hide edits.
        let before = fs::metadata(&source).unwrap();
        f.source("source.bmp", 100);
        File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(before.modified().unwrap()))
            .unwrap();
        let after = fs::metadata(&source).unwrap();
        assert_eq!(
            (before.ino(), before.len(), before.modified().unwrap()),
            (after.ino(), after.len(), after.modified().unwrap())
        );
        assert_ne!(preview::load(&source, 32, 24, &cache).unwrap(), original);
        let replacement = f.source("replacement.bmp", 50);
        File::open(&replacement)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(before.modified().unwrap()))
            .unwrap();
        fs::rename(replacement, &source).unwrap();
        let replaced = preview::load(&source, 32, 24, &cache).unwrap();
        assert_eq!(replaced.get_pixel(16, 12)[0], 50);
        let link = f.0.join("link.bmp");
        symlink(&source, &link).unwrap();
        assert_eq!(preview::load(&link, 32, 24, &cache).unwrap(), replaced);
        assert_eq!(cache.stats().hits, 2);
        let other = f.source("other.bmp", 0);
        fs::remove_file(&link).unwrap();
        symlink(other, &link).unwrap();
        assert_ne!(preview::load(&link, 32, 24, &cache).unwrap(), replaced);
        assert_eq!(
            preview::load(&source, 10, 12, &cache).unwrap().dimensions(),
            (10, 12)
        );
        assert_eq!(cache.stats().misses, 5);
    }

    #[test]
    fn corruption_truncation_oversize_and_old_version_recover() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let cache = Cache::new(Location::At(&f.0), None);
        let expected = preview::load(&source, 32, 24, &cache).unwrap();
        let key = Key::new(&fs::metadata(source.clone()).unwrap(), 32, 24);
        for damage in 0..5 {
            let record = record_path(&f.0, &key);
            let mut bytes = fs::read(&record).unwrap();
            match damage {
                0 => bytes[HEADER_LEN + 2] ^= 1,
                1 => bytes.truncate(4),
                2 => bytes[7] = b'0',    // Obsolete transform version.
                3 => bytes[KEY_LEN] = 9, // Invalid encoding flag.
                _ => bytes.resize(HEADER_LEN + 320 * 240 * 4 + 1, 0),
            }
            fs::write(&record, bytes).unwrap();
            assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), expected);
            assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), expected);
        }
        assert_eq!(
            (
                cache.stats().misses,
                cache.stats().writes,
                cache.stats().hits
            ),
            (6, 6, 5)
        );
        assert_eq!(cache.stats().errors, 4);
    }

    fn numbered(base: &Key, i: u64) -> Key {
        let mut key = base.clone();
        key.0[16..24].copy_from_slice(&i.to_le_bytes());
        key
    }

    fn stored_bytes(namespace: &Path) -> u64 {
        fs::read_dir(namespace)
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| e.file_type().unwrap().is_dir())
            .flat_map(|e| fs::read_dir(e.path()).unwrap())
            .map(|e| e.unwrap().metadata().unwrap().len().next_multiple_of(BLOCK))
            .sum()
    }

    #[test]
    fn large_galleries_fit_and_clear_removes_only_known_files() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let base = Key::new(&fs::metadata(source).unwrap(), 32, 24);
        let store = Store::open(&f.0, true).unwrap();
        let payload =
            |i: u64| Payload::new(RgbaImage::from_pixel(32, 24, Rgba([i as u8, 0, 0, 255])));
        for i in 0..1024 {
            store.put(&numbered(&base, i), &payload(i)).unwrap();
        }
        for i in 0..1024 {
            assert_eq!(store.get(&numbered(&base, i)).unwrap(), Some(payload(i)));
        }
        let namespace = f.0.join(NAMESPACE);
        let lock_inode = fs::metadata(namespace.join("lock")).unwrap().ino();
        fs::write(namespace.join("staging.tmp"), b"interrupted write").unwrap();
        fs::write(namespace.join("keep-me"), b"unrelated").unwrap();
        // Nothing lsa could have written, though two look like records.
        fs::write(namespace.join("00/keep-me-too"), b"unrelated").unwrap();
        fs::write(namespace.join("00/ABCDEFABCDEF0123"), b"unrelated").unwrap();
        fs::create_dir(namespace.join("00/0123456789abcdef")).unwrap();
        clear(&f.0).unwrap();
        let mut left: Vec<_> = fs::read_dir(&namespace)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["00", "keep-me", "lock"]);
        assert_eq!(fs::read_dir(namespace.join("00")).unwrap().count(), 3);
        assert_eq!(
            fs::metadata(namespace.join("lock")).unwrap().ino(),
            lock_inode
        );
        store.put(&base, &payload(0)).unwrap();
        assert_eq!(store.get(&base).unwrap(), Some(payload(0)));
    }

    #[test]
    fn full_shards_drop_their_oldest_records_and_stay_bounded() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let base = Key::new(&fs::metadata(source).unwrap(), 320, 240);
        let store = Store::open(&f.0, true).unwrap();
        // The largest possible records, all in one shard: three fit.
        let raw = |i: usize| Payload::from_cached(320, 240, false, vec![i as u8; 320 * 240 * 4]);
        let shard = base.names().0;
        let keys: Vec<_> = (0..)
            .map(|i| numbered(&base, i))
            .filter(|key| key.names().0 == shard)
            .take(5)
            .collect();
        let held = |store: &Store| -> Vec<bool> {
            keys.iter()
                .map(|key| store.get(key).unwrap().is_some())
                .collect()
        };
        for (i, key) in keys.iter().enumerate() {
            store.put(key, &raw(i)).unwrap();
            assert_eq!(store.get(key).unwrap(), Some(raw(i)));
            // Give each record a distinct age regardless of clock resolution.
            File::open(record_path(&f.0, key))
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(i as u64))
                .unwrap();
            assert!(stored_bytes(&f.0.join(NAMESPACE)) <= SHARD_LIMIT);
        }
        assert_eq!(held(&store), [false, false, true, true, true]);
        // Rewriting a stored record replaces it without evicting a neighbor.
        store.put(&keys[2], &raw(9)).unwrap();
        assert_eq!(held(&store), [false, false, true, true, true]);
        assert_eq!(store.get(&keys[2]).unwrap(), Some(raw(9)));
        // A small record needs no room beyond what is already free.
        let small = Payload::new(RgbaImage::from_pixel(320, 240, Rgba([1, 2, 3, 255])));
        assert!(small.is_zlib());
        store.put(&keys[0], &small).unwrap();
        assert_eq!(held(&store), [true, false, true, true, true]);
    }

    #[test]
    fn small_records_count_as_whole_blocks() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let base = Key::new(&fs::metadata(source).unwrap(), 32, 24);
        let store = Store::open(&f.0, true).unwrap();
        let payload = Payload::new(RgbaImage::from_pixel(32, 24, Rgba([1, 2, 3, 255])));
        let shard = base.names().0;
        let directory = f.0.join(NAMESPACE).join(shard.to_str().unwrap());
        fs::create_dir(&directory).unwrap();
        let fits = (SHARD_LIMIT / BLOCK) as usize;
        for i in 0..fits + 10 {
            fs::write(directory.join(format!("{i:016x}")), b"small").unwrap();
        }
        store.put(&base, &payload).unwrap();
        assert_eq!(fs::read_dir(&directory).unwrap().count(), fits);
        assert_eq!(store.get(&base).unwrap(), Some(payload));
    }

    #[test]
    fn slow_storage_is_given_up_without_losing_previews() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let time = Duration::from_secs(3600);
        let cache = Cache::new(Location::At(&f.0), Some(time));
        let expected = preview::load(&source, 32, 24, &cache).unwrap();
        assert_eq!(cache.stats().writes, 1);
        cache
            .overhead
            .store((time / 8).as_nanos() as u64, Ordering::Relaxed);
        let before = cache.stats();
        assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), expected);
        assert!(preview::load(&source, 16, 12, &cache).is_ok());
        assert_eq!(cache.stats(), before);
    }

    #[test]
    fn names_only_locate_records() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let base = Key::new(&fs::metadata(source).unwrap(), 32, 24);
        let store = Store::open(&f.0, true).unwrap();
        let payload = Payload::new(RgbaImage::from_pixel(32, 24, Rgba([11, 22, 33, 255])));
        // Another key's valid record under this name (a hash collision, or an
        // older transform version) misses, and is then replaced.
        let mut other = base.clone();
        other.0[7] = b'4';
        store.put(&other, &payload).unwrap();
        store.put(&base, &payload).unwrap();
        fs::rename(record_path(&f.0, &other), record_path(&f.0, &base)).unwrap();
        assert_eq!(store.get(&base).unwrap(), None);
        store.put(&base, &payload).unwrap();
        assert_eq!(store.get(&base).unwrap(), Some(payload));
    }

    #[test]
    fn default_directory_follows_the_environment_and_ownership() {
        let f = Fixture::new();
        let home = f.0.join("home");
        fs::create_dir(&home).unwrap();
        let find = |xdg: Option<&Path>, home: Option<&Path>| {
            default_directory_from(xdg.map(Into::into), home.map(Into::into))
        };
        let conventional = home.join(if cfg!(target_os = "macos") {
            "Library/Caches/lsa"
        } else {
            ".cache/lsa"
        });
        assert_eq!(find(None, Some(&home)), Some(conventional.clone()));
        let xdg = f.0.join("xdg");
        assert_eq!(find(Some(&xdg), Some(&home)), Some(xdg.join("lsa")));
        // Relative and empty values are ignored, as the XDG specification asks.
        for ignored in ["", "relative/cache"] {
            assert_eq!(
                find(Some(ignored.as_ref()), Some(&home)),
                Some(conventional.clone())
            );
            assert_eq!(find(Some(ignored.as_ref()), None), None);
            assert_eq!(find(None, Some(ignored.as_ref())), None);
        }
        assert!(!home.join(".cache").exists() && !xdg.exists());
        // A missing HOME is a sign of an account without one, not a wish.
        assert_eq!(find(None, Some(&f.0.join("nonexistent"))), None);
        // Another user's directory is never used: under sudo, HOME may still
        // name the caller's.
        if unsafe { libc::geteuid() } == 0 {
            let path = CString::new(home.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::chown(path.as_ptr(), 12345, 12345) }, 0);
            assert_eq!(find(None, Some(&home)), None);
        } else {
            assert_eq!(find(None, Some("/".as_ref())), None);
        }
    }

    #[test]
    fn busy_storage_falls_back_and_clear_reports_contention() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let store = Store::open(&f.0, true).unwrap();
        let held = store.acquire().unwrap();
        let cache = Cache::new(Location::At(&f.0), None);
        assert!(preview::load(&source, 32, 24, &cache).is_ok());
        assert_eq!(
            (
                cache.stats().hits,
                cache.stats().writes,
                cache.stats().errors
            ),
            (0, 0, 1)
        );
        assert_eq!(clear(&f.0).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(held);
        assert!(preview::load(&source, 32, 24, &cache).is_ok());
        assert_eq!(cache.stats().writes, 1);
        // Hits take no lock, so another invocation's writes never cost one.
        let held = store.acquire().unwrap();
        assert!(preview::load(&source, 32, 24, &cache).is_ok());
        assert_eq!((cache.stats().hits, cache.stats().errors), (1, 1));
        drop(held);
        clear(&f.0).unwrap();
    }

    #[test]
    fn readonly_storage_hits_and_misses_preserve_previews() {
        // Root ignores permissions, so this only means something for other users.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let cache = Cache::new(Location::At(&f.0), None);
        let expected = preview::load(&source, 32, 24, &cache).unwrap();
        let key = Key::new(&fs::metadata(&source).unwrap(), 32, 24);
        let shard = record_path(&f.0, &key).parent().unwrap().to_owned();
        let directories = [f.0.join(NAMESPACE), shard];
        let set_mode = |mode| {
            for directory in &directories {
                fs::set_permissions(directory, fs::Permissions::from_mode(mode)).unwrap();
            }
        };
        set_mode(0o500);
        let cache = Cache::new(Location::At(&f.0), None);
        let hit = preview::load(&source, 32, 24, &cache);
        let miss = preview::load(&source, 16, 12, &cache);
        let clear_result = clear(&f.0);
        set_mode(0o700);
        assert_eq!(hit.unwrap(), expected);
        assert!(miss.is_ok() && clear_result.is_err());
        assert_eq!(
            (
                cache.stats().hits,
                cache.stats().misses,
                cache.stats().writes
            ),
            (1, 1, 0)
        );
        assert!(cache.stats().errors > 0);
        // Source permissions are still enforced even with a warm record.
        fs::set_permissions(&source, fs::Permissions::from_mode(0o000)).unwrap();
        let result = preview::load(&source, 32, 24, &cache);
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(result.is_err());
        assert_eq!(cache.stats().hits, 1);
    }

    #[test]
    fn unavailable_storage_and_symlinks_never_redirect_writes_or_clear() {
        let f = Fixture::new();
        let source = f.source("source.png", 255);
        let disabled = Cache::new(Location::Off, None);
        let expected = preview::load(&source, 32, 24, &disabled).unwrap();
        let unavailable = f.0.join("not-a-directory");
        fs::write(&unavailable, b"preserve").unwrap();
        let cache = Cache::new(Location::At(&unavailable), None);
        assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), expected);
        assert_eq!(cache.stats().errors, 1);
        assert_eq!(fs::read(&unavailable).unwrap(), b"preserve");
        let cache = Cache::new(Location::At(&f.0), None);
        preview::load(&source, 32, 24, &cache).unwrap();
        let key = Key::new(&fs::metadata(&source).unwrap(), 32, 24);
        let record = record_path(&f.0, &key);
        fs::remove_file(&record).unwrap();
        symlink(&unavailable, &record).unwrap();
        assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), expected);
        assert!(
            !fs::symlink_metadata(&record)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read(&unavailable).unwrap(), b"preserve");
        let redirected = f.0.join("redirected");
        fs::create_dir(&redirected).unwrap();
        symlink(f.0.join(NAMESPACE), redirected.join(NAMESPACE)).unwrap();
        let cache = Cache::new(Location::At(&redirected), None);
        assert_eq!(preview::load(&source, 32, 24, &cache).unwrap(), expected);
        assert_eq!(cache.stats().writes, 0);
        assert!(clear(&redirected).is_err());
        assert!(record.exists());
        let missing = f.0.join("missing");
        clear(&missing).unwrap();
        assert!(!missing.exists());
    }
}
