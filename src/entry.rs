use crate::{
    cli::{Dereference, Options, Sort, Time},
    display::escape,
    filetype::{self, Category, Classification},
};
use std::{
    ffi::{CString, OsStr, OsString},
    fs::{self, File, FileType, Metadata, OpenOptions},
    io::{self, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    File,
    Directory,
    Link,
    Pipe,
    Socket,
    BlockDevice,
    CharDevice,
    Unknown,
}
impl Kind {
    fn from_type(t: FileType) -> Self {
        if t.is_symlink() {
            Self::Link
        } else if t.is_dir() {
            Self::Directory
        } else if t.is_file() {
            Self::File
        } else if t.is_fifo() {
            Self::Pipe
        } else if t.is_socket() {
            Self::Socket
        } else if t.is_block_device() {
            Self::BlockDevice
        } else if t.is_char_device() {
            Self::CharDevice
        } else {
            Self::Unknown
        }
    }

    #[allow(clippy::unnecessary_cast)]
    fn from_mode(mode: u32) -> Self {
        match mode & libc::S_IFMT as u32 {
            x if x == libc::S_IFLNK as u32 => Self::Link,
            x if x == libc::S_IFDIR as u32 => Self::Directory,
            x if x == libc::S_IFREG as u32 => Self::File,
            x if x == libc::S_IFIFO as u32 => Self::Pipe,
            x if x == libc::S_IFSOCK as u32 => Self::Socket,
            x if x == libc::S_IFBLK as u32 => Self::BlockDevice,
            x if x == libc::S_IFCHR as u32 => Self::CharDevice,
            _ => Self::Unknown,
        }
    }
}

// Retain only listing/sorting fields, not the platform's full stat structure.
#[derive(Clone, Debug)]
pub struct Details {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// BSD file flags; zero on platforms without st_flags.
    pub flags: u32,
    pub len: u64,
    pub links: u64,
    pub inode: u64,
    /// Device number for character/block devices.
    pub rdev: u64,
    // 512-byte units, as st_blocks reports on Linux and macOS.
    pub blocks: u64,
    /// The selected timestamp (`-c` / `-u`), shown and used by `-t`.
    pub modified: i64,
    pub modified_nsec: u32,
}
impl Details {
    pub fn new(meta: &Metadata, time: Time) -> Self {
        let (modified, modified_nsec) = match time {
            Time::Modified => (meta.mtime(), meta.mtime_nsec()),
            Time::Changed => (meta.ctime(), meta.ctime_nsec()),
            Time::Accessed => (meta.atime(), meta.atime_nsec()),
        };
        Self {
            mode: meta.mode(),
            uid: meta.uid(),
            gid: meta.gid(),
            flags: {
                #[cfg(target_os = "macos")]
                {
                    std::os::macos::fs::MetadataExt::st_flags(meta)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    0
                }
            },
            len: meta.len(),
            links: meta.nlink(),
            inode: meta.ino(),
            rdev: meta.rdev(),
            blocks: meta.blocks(),
            modified,
            modified_nsec: modified_nsec as u32,
        }
    }

    #[allow(clippy::unnecessary_cast)]
    pub fn from_stat(st: &libc::stat, time: Time) -> Self {
        let (modified, modified_nsec) = match time {
            Time::Modified => (st.st_mtime as i64, st.st_mtime_nsec as u32),
            Time::Changed => (st.st_ctime as i64, st.st_ctime_nsec as u32),
            Time::Accessed => (st.st_atime as i64, st.st_atime_nsec as u32),
        };
        Self {
            mode: st.st_mode as u32,
            uid: st.st_uid as u32,
            gid: st.st_gid as u32,
            flags: {
                #[cfg(target_os = "macos")]
                {
                    st.st_flags
                }
                #[cfg(not(target_os = "macos"))]
                {
                    0
                }
            },
            len: st.st_size as u64,
            links: st.st_nlink as u64,
            inode: st.st_ino as u64,
            rdev: st.st_rdev as u64,
            blocks: st.st_blocks as u64,
            modified,
            modified_nsec,
        }
    }
}

pub const NO_DETAILS: u32 = u32::MAX;
const FLAG_EXECUTABLE: u8 = 1 << 0;
const FLAG_BROKEN: u8 = 1 << 1;

/// One listed name. Directory listings store only the name; its path is the
/// listing directory joined with it. File operands store their path as given.
/// Optional metadata lives contiguously in `Listing::details`, indexed by
/// `details`, avoiding per-entry heap allocations and keeping `Entry` 32 bytes.
#[derive(Debug)]
pub struct Entry {
    pub name: OsString,
    pub details: u32,
    pub kind: Kind,
    // Filename classification, computed once for styling and preview choice.
    pub class: Classification,
    flags: u8,
}
impl Entry {
    pub fn new(name: impl Into<OsString>, kind: Kind) -> Self {
        let name = name.into();
        // Only files and symlinks use extension classification.
        let class = if matches!(kind, Kind::File | Kind::Link) {
            filetype::classify(Path::new(&name))
        } else {
            filetype::ORDINARY
        };
        Self {
            class,
            ..Self::unclassified(name, kind)
        }
    }
    /// For output that never styles or previews (plain names in a pipe),
    /// skipping filename classification.
    fn unclassified(name: OsString, kind: Kind) -> Self {
        Self {
            name,
            details: NO_DETAILS,
            kind,
            class: filetype::ORDINARY,
            flags: 0,
        }
    }
    #[inline]
    pub fn executable(&self) -> bool {
        self.flags & FLAG_EXECUTABLE != 0
    }
    #[inline]
    pub fn set_executable(&mut self, yes: bool) {
        if yes {
            self.flags |= FLAG_EXECUTABLE;
        } else {
            self.flags &= !FLAG_EXECUTABLE;
        }
    }
    #[inline]
    pub fn broken(&self) -> bool {
        self.flags & FLAG_BROKEN != 0
    }
    #[inline]
    pub fn set_broken(&mut self, yes: bool) {
        if yes {
            self.flags |= FLAG_BROKEN;
        } else {
            self.flags &= !FLAG_BROKEN;
        }
    }
    #[inline]
    pub fn has_details(&self) -> bool {
        self.details != NO_DETAILS
    }
    #[inline]
    pub fn details<'a>(&self, store: &'a [Details]) -> Option<&'a Details> {
        store.get(self.details as usize)
    }
    /// A dangling link is not a failed image: it keeps link artwork and does
    /// not spend a preview attempt.
    pub fn candidate(&self) -> bool {
        matches!(self.kind, Kind::File | Kind::Link) && self.class.preview && !self.broken()
    }
    /// Whether to look for a preview: an image, or a video or PDF the system may
    /// have a picture of. The latter never make a listing count as a gallery.
    pub fn previewable(&self) -> bool {
        self.candidate()
            || matches!(self.kind, Kind::File | Kind::Link)
                && matches!(self.class.category, Category::Video | Category::Document)
                && !self.broken()
                && filetype::external_preview(Path::new(&self.name)).is_some()
                && crate::preview::externals_available()
    }
    pub fn artwork(&self) -> crate::artwork::Icon {
        use crate::artwork::Icon;
        match self.kind {
            Kind::Directory => Icon::Folder,
            Kind::Link if self.broken() => Icon::BrokenLink,
            Kind::Link => Icon::Link,
            Kind::Pipe | Kind::Socket | Kind::BlockDevice | Kind::CharDevice => Icon::Special,
            Kind::Unknown => Icon::Error,
            Kind::File => match self.class.category {
                Category::Image => Icon::Image,
                Category::Video => Icon::Video,
                Category::Audio => Icon::Audio,
                Category::Archive => Icon::Archive,
                Category::Code => Icon::Code,
                Category::Config => Icon::Config,
                _ => Icon::File,
            },
        }
    }
    /// The entry's filesystem path; `dir` is empty for file operands.
    pub fn path(&self, dir: &Path) -> PathBuf {
        join(dir, &self.name)
    }
}

pub fn join(dir: &Path, name: &OsStr) -> PathBuf {
    if dir.as_os_str().is_empty() {
        name.into()
    } else {
        dir.join(name)
    }
}

#[derive(Default)]
pub struct Listing {
    /// Directory containing the entries; empty for a file operand.
    pub dir: PathBuf,
    /// Open directory descriptor for fstatat/readlinkat; None for file operands
    /// and plain pipe listings that never stat entries.
    pub dirfd: Option<File>,
    pub entries: Vec<Entry>,
    /// Contiguous metadata storage indexed by `Entry::details`.
    pub details: Vec<Details>,
    pub errors: Vec<String>,
    pub directory: bool,
    pub valid: bool,
}

impl Listing {
    pub fn push_details(&mut self, details: Details) -> u32 {
        let index = u32::try_from(self.details.len()).expect("listing exceeds u32::MAX entries");
        self.details.push(details);
        index
    }

    pub fn extend_entries(&mut self, mut other: Listing) {
        let offset = self.details.len() as u32;
        self.details.append(&mut other.details);
        for mut entry in other.entries {
            if entry.details != NO_DETAILS {
                entry.details += offset;
            }
            self.entries.push(entry);
        }
    }

    fn ensure_dirfd(&mut self) {
        if self.dirfd.is_none() && !self.dir.as_os_str().is_empty() {
            self.dirfd = open_directory(&self.dir).ok();
        }
    }
}

pub fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)
}

#[allow(clippy::unnecessary_cast)]
fn stat_mode(st: &libc::stat) -> u32 {
    st.st_mode as u32
}

fn fstatat_name(
    dirfd: RawFd,
    name: &OsStr,
    name_buf: &mut Vec<u8>,
    follow: bool,
) -> io::Result<libc::stat> {
    let bytes = name.as_bytes();
    if bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "interior NUL in name",
        ));
    }
    name_buf.clear();
    name_buf.extend_from_slice(bytes);
    name_buf.push(0);
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    // SAFETY: valid directory fd, NUL-terminated entry name, valid stat buffer.
    if unsafe { libc::fstatat(dirfd, name_buf.as_ptr().cast(), st.as_mut_ptr(), flags) } == 0 {
        Ok(unsafe { st.assume_init() })
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read a symlink target via `readlinkat` when a directory fd is available,
/// avoiding per-entry `PathBuf` allocations.
pub fn read_link(
    dirfd: Option<&File>,
    dir: &Path,
    name: &OsStr,
    name_buf: &mut Vec<u8>,
) -> io::Result<OsString> {
    if let Some(dirfd) = dirfd {
        let bytes = name.as_bytes();
        if !bytes.contains(&0) {
            name_buf.clear();
            name_buf.extend_from_slice(bytes);
            name_buf.push(0);
            let mut target = [0u8; 4096];
            // SAFETY: valid dirfd, NUL-terminated entry name, writable buffer.
            let len = unsafe {
                libc::readlinkat(
                    dirfd.as_raw_fd(),
                    name_buf.as_ptr().cast(),
                    target.as_mut_ptr().cast(),
                    target.len(),
                )
            };
            if len < 0 {
                return Err(io::Error::last_os_error());
            }
            let len = len as usize;
            if len < target.len() {
                return Ok(OsStr::from_bytes(&target[..len]).to_os_string());
            }
        }
    }
    fs::read_link(join(dir, name)).map(PathBuf::into_os_string)
}

/// Classify one command-line operand without opening any directory contents.
/// This allows file operands to be sorted and printed before directories while
/// retaining only one directory listing at a time.
pub fn operand(path: &Path, opts: &Options, classify: bool) -> Listing {
    let mut result = Listing::default();
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) => {
            result
                .errors
                .push(format!("{}: {e}", escape(path.as_os_str())));
            return result;
        }
    };
    let mut entry = if classify {
        Entry::new(path.as_os_str(), Kind::from_type(meta.file_type()))
    } else {
        Entry::unclassified(path.as_os_str().into(), Kind::from_type(meta.file_type()))
    };
    let follow = match opts.dereference {
        Dereference::All | Dereference::CommandLine => true,
        Dereference::Never => false,
        Dereference::Default => !opts.long && !opts.directory && !opts.classify,
    };
    let target = if meta.is_symlink() && (follow || classify) {
        match fs::metadata(path) {
            Ok(target) => Some(target),
            Err(error) => {
                entry.set_broken(true);
                if follow && opts.dereference != Dereference::Default {
                    result
                        .errors
                        .push(format!("{}: {error}", escape(path.as_os_str())));
                }
                None
            }
        }
    } else {
        None
    };
    // Default behavior follows directory-link operands only. -H/-L also use
    // target metadata for file-link operands, retaining the operand's name.
    let meta = target
        .as_ref()
        .filter(|m| follow && (opts.dereference != Dereference::Default || m.is_dir()))
        .unwrap_or(&meta);
    entry.kind = Kind::from_type(meta.file_type());
    entry.set_executable(meta.is_file() && meta.mode() & 0o111 != 0);
    entry.details = result.push_details(Details::new(meta, opts.time));
    result.directory = meta.is_dir() && !opts.directory;
    result.entries.push(entry);
    result.valid = true;
    result
}

/// Read one directory. `-L` resolves links before layout selection so a linked
/// directory is both represented and traversed as a directory. Other policies
/// retain link identity inside listings. Plain names need no per-file stats.
/// Whether a shell pattern leaves this name out. As in a shell, wildcards do not
/// match a leading dot.
fn ignored(patterns: &[CString], name: &OsStr, buffer: &mut Vec<u8>) -> bool {
    if patterns.is_empty() {
        return false;
    }
    buffer.clear();
    buffer.extend_from_slice(name.as_encoded_bytes());
    buffer.push(0);
    patterns.iter().any(|pattern| {
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe { libc::fnmatch(pattern.as_ptr(), buffer.as_ptr().cast(), libc::FNM_PERIOD) == 0 }
    })
}

pub fn read_directory(path: &Path, dirfd: Option<File>, opts: &Options, classify: bool) -> Listing {
    let mut result = Listing {
        dir: path.into(),
        dirfd,
        directory: true,
        ..Listing::default()
    };
    let iter = match fs::read_dir(path) {
        Ok(iter) => iter,
        Err(e) => {
            result
                .errors
                .push(format!("{}: {e}", escape(path.as_os_str())));
            return result;
        }
    };
    result.valid = true;
    // Plain pipe output that never sorts by size/dirs, recurses, dereferences,
    // or inspects kinds avoids `file_type()` (which can lstat on DT_UNKNOWN).
    let need_kind = classify
        || opts.dirs_first
        || opts.recursive
        || opts.slash
        || opts.dereference == Dereference::All
        || opts.sort == Sort::Size
        || opts.long
        || opts.inode
        || opts.blocks;
    if opts.dereference == Dereference::All {
        result.ensure_dirfd();
    }
    let mut name_buf = Vec::new();
    if opts.dot_entries {
        for name in [".", ".."] {
            if ignored(&opts.ignore, name.as_ref(), &mut name_buf) {
                continue;
            }
            result.entries.push(if classify {
                Entry::new(name, Kind::Directory)
            } else {
                Entry::unclassified(name.into(), Kind::Directory)
            });
        }
    }
    for item in iter {
        let item = match item {
            Ok(item) => item,
            Err(e) => {
                result
                    .errors
                    .push(format!("{}: {e}", escape(path.as_os_str())));
                continue;
            }
        };
        let name = item.file_name();
        if (!opts.all && name.as_encoded_bytes().starts_with(b"."))
            || ignored(&opts.ignore, &name, &mut name_buf)
        {
            continue;
        }
        let kind = if need_kind {
            match item.file_type() {
                Ok(t) => Kind::from_type(t),
                Err(e) => {
                    result
                        .errors
                        .push(format!("{}: {e}", escape(item.path().as_os_str())));
                    Kind::Unknown
                }
            }
        } else {
            Kind::Unknown
        };
        let mut entry = if classify {
            Entry::new(name, kind)
        } else {
            Entry::unclassified(name, kind)
        };
        if opts.dereference == Dereference::All && kind == Kind::Link {
            let stat = match &result.dirfd {
                Some(fd) => {
                    fstatat_name(fd.as_raw_fd(), &entry.name, &mut name_buf, true).map(|st| {
                        let mode = stat_mode(&st);
                        (
                            Kind::from_mode(mode),
                            mode,
                            Details::from_stat(&st, opts.time),
                        )
                    })
                }
                None => fs::metadata(item.path()).map(|meta| {
                    (
                        Kind::from_type(meta.file_type()),
                        meta.mode(),
                        Details::new(&meta, opts.time),
                    )
                }),
            };
            match stat {
                Ok((target_kind, mode, details)) => {
                    entry.kind = target_kind;
                    entry.set_executable(target_kind == Kind::File && mode & 0o111 != 0);
                    // Preserve this stat for long output or time/size ordering.
                    entry.details = result.push_details(details);
                }
                Err(error) => {
                    entry.set_broken(true);
                    result
                        .errors
                        .push(format!("{}: {error}", escape(item.path().as_os_str())));
                }
            }
        }
        result.entries.push(entry);
    }
    result
}

/// Check whether symlinks in `listing` are dangling before layout selection so
/// grids, styling and long metadata agree on preview candidates.
pub fn resolve_links(listing: &mut Listing) {
    if !listing
        .entries
        .iter()
        .any(|e| e.kind == Kind::Link && !e.broken() && !e.has_details())
    {
        return;
    }
    listing.ensure_dirfd();
    let mut name_buf = Vec::new();
    let mut path = if listing.dirfd.is_none() {
        listing.dir.clone()
    } else {
        PathBuf::new()
    };
    let dirfd = listing.dirfd.as_ref().map(AsRawFd::as_raw_fd);
    for entry in &mut listing.entries {
        if entry.kind != Kind::Link || entry.broken() || entry.has_details() {
            continue;
        }
        let broken = match dirfd {
            Some(fd) => fstatat_name(fd, &entry.name, &mut name_buf, true).is_err(),
            None => {
                path.clone_from(&listing.dir);
                path.push(&entry.name);
                fs::metadata(&path).is_err()
            }
        };
        if broken {
            entry.set_broken(true);
        }
    }
}

// Select the layout before reading per-entry metadata. Automatic grids and plain
// pipes do not pay for long details, and styling never causes a second stat.
pub fn prepare(listing: &mut Listing, opts: &Options, long: bool, need_mode: bool) {
    let need_metadata = long || opts.needs_metadata();
    if need_metadata || need_mode {
        listing.ensure_dirfd();
        if need_metadata {
            let missing = listing.entries.iter().filter(|e| !e.has_details()).count();
            listing.details.reserve(missing);
        }
        let mut name_buf = Vec::new();
        let mut path = if listing.dirfd.is_none() {
            listing.dir.clone()
        } else {
            PathBuf::new()
        };
        let dirfd = listing.dirfd.as_ref().map(AsRawFd::as_raw_fd);
        for entry in &mut listing.entries {
            let read_metadata =
                !entry.has_details() && (need_metadata || (need_mode && entry.kind == Kind::File));
            if !read_metadata {
                continue;
            }
            // Resolved -L links already have target metadata. All remaining
            // entries intentionally use lstat, including broken links.
            let stat = match dirfd {
                Some(fd) => fstatat_name(fd, &entry.name, &mut name_buf, false).map(|st| {
                    let mode = stat_mode(&st);
                    (
                        mode,
                        need_metadata.then(|| Details::from_stat(&st, opts.time)),
                    )
                }),
                None => {
                    path.clone_from(&listing.dir);
                    path.push(&entry.name);
                    fs::symlink_metadata(&path).map(|meta| {
                        (
                            meta.mode(),
                            need_metadata.then(|| Details::new(&meta, opts.time)),
                        )
                    })
                }
            };
            match stat {
                Ok((mode, details)) => {
                    entry.set_executable(entry.kind == Kind::File && mode & 0o111 != 0);
                    if let Some(details) = details {
                        let index = u32::try_from(listing.details.len())
                            .expect("listing exceeds u32::MAX entries");
                        listing.details.push(details);
                        entry.details = index;
                    }
                }
                Err(error) if need_metadata => {
                    let full = join(&listing.dir, &entry.name);
                    listing
                        .errors
                        .push(format!("{}: {error}", escape(full.as_os_str())));
                }
                Err(_) => (),
            }
        }
    }
    sort(&mut listing.entries, &listing.details, opts);
}

/// The same ordering applies to directory entries and explicit operands.
pub fn sort(entries: &mut [Entry], details: &[Details], opts: &Options) {
    if opts.sort == Sort::None {
        if opts.reverse {
            entries.reverse();
        }
        if opts.dirs_first {
            entries.sort_by_key(|e| e.kind != Kind::Directory);
        }
        return;
    }
    entries.sort_unstable_by(|a, b| {
        let primary = match opts.sort {
            Sort::Name | Sort::None => std::cmp::Ordering::Equal,
            // Directories have no displayed size; they follow sized entries.
            Sort::Size => {
                let size = |e: &Entry| {
                    e.details(details)
                        .filter(|_| e.kind != Kind::Directory)
                        .map(|m| m.len)
                };
                size(b).cmp(&size(a))
            }
            Sort::Time => b
                .details(details)
                .map(|m| (m.modified, m.modified_nsec))
                .cmp(&a.details(details).map(|m| (m.modified, m.modified_nsec))),
            Sort::Extension => {
                let [a, b] = [a, b].map(|e| crate::sort::extension(e.name.as_encoded_bytes()));
                crate::sort::name(a, b)
            }
        };
        let within_group = primary
            .then_with(|| crate::sort::name(a.name.as_encoded_bytes(), b.name.as_encoded_bytes()));
        let within_group = if opts.reverse {
            within_group.reverse()
        } else {
            within_group
        };
        let group = if opts.dirs_first {
            (b.kind == Kind::Directory).cmp(&(a.kind == Kind::Directory))
        } else {
            std::cmp::Ordering::Equal
        };
        group.then(within_group)
    });
}

pub fn write_text(
    out: &mut impl Write,
    dir: &Path,
    entries: &[Entry],
    details: &[Details],
    style: &crate::style::Style,
) -> io::Result<()> {
    let dir_style = style.for_dir(dir);
    let mut prefix = String::new();
    for e in entries {
        dir_style.write_entry(out, e, details, &mut prefix)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    #[test]
    fn entry_stays_compact() {
        assert!(std::mem::size_of::<Entry>() <= 32);
    }
    #[test]
    fn ignore_patterns_follow_shell_rules() {
        let ignored = |pattern: &CStr, name: &str| {
            ignored(&[pattern.to_owned()], name.as_ref(), &mut Vec::new())
        };
        assert!(ignored(c"*.o", "main.o"));
        assert!(ignored(c"img[0-9]?.png", "img42.png"));
        assert!(ignored(c"node_modules", "node_modules"));
        assert!(!ignored(c"*.o", "main.O"));
        assert!(!ignored(c"*", ".hidden") && !ignored(c"?hidden", ".hidden"));
        assert!(ignored(c".*", ".hidden") && ignored(c".*", ".."));
        assert!(!super::ignored(&[], "x".as_ref(), &mut Vec::new()));
    }
}
