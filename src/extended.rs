//! Optional filesystem metadata. No file contents are opened, and all variable
//! data is bounded and discarded after one entry. Plain and automatic compact
//! listings never call this module.
use crate::{cli::Options, display::escape};
use std::{
    ffi::{CStr, CString, OsStr},
    io::{self, Write},
    os::{fd::RawFd, unix::ffi::OsStrExt},
    path::Path,
};

const BUFFER_LIMIT: usize = 64 * 1024;
const ENTRY_LIMIT: usize = 256;

/// Result of probing one entry for its compact `-l` extended-metadata marker.
#[derive(Clone, Copy, Default)]
pub struct Mark {
    pub marker: Option<char>,
    /// True only when `listxattr` succeeded with 0 bytes (or ENOTSUP), allowing
    /// explicit `-@` to skip a duplicate `listxattr` syscall.
    pub no_xattrs: bool,
}

/// Reusable per-directory path buffer and capability flags so explicit `-l`
/// avoids per-entry `PathBuf`/`CString` allocations and redundant probes.
pub struct Probe {
    path_buf: Vec<u8>,
    base_len: usize,
    #[cfg(target_os = "macos")]
    name_buf: Vec<u8>,
    #[cfg(target_os = "macos")]
    dirfd: Option<RawFd>,
    xattr_unsupported: bool,
    #[cfg(target_os = "macos")]
    acl_unsupported: bool,
}

impl Probe {
    pub fn new(dir: &Path, dirfd: Option<RawFd>) -> Self {
        let mut path_buf = Vec::new();
        let dir_bytes = dir.as_os_str().as_bytes();
        if !dir_bytes.is_empty() {
            path_buf.reserve(dir_bytes.len() + 64);
            path_buf.extend_from_slice(dir_bytes);
            if !dir_bytes.ends_with(b"/") {
                path_buf.push(b'/');
            }
        }
        let base_len = path_buf.len();
        #[cfg(not(target_os = "macos"))]
        let _ = dirfd;
        Self {
            path_buf,
            base_len,
            #[cfg(target_os = "macos")]
            name_buf: Vec::new(),
            #[cfg(target_os = "macos")]
            dirfd,
            xattr_unsupported: false,
            #[cfg(target_os = "macos")]
            acl_unsupported: false,
        }
    }

    fn fill_path(&mut self, name: &OsStr) -> bool {
        let bytes = name.as_bytes();
        if bytes.contains(&0) {
            return false;
        }
        self.path_buf.truncate(self.base_len);
        self.path_buf.extend_from_slice(bytes);
        self.path_buf.push(0);
        true
    }

    fn prepare_path(&mut self, name: &OsStr) -> Option<&CStr> {
        self.fill_path(name)
            .then(|| CStr::from_bytes_with_nul(&self.path_buf).ok())
            .flatten()
    }

    /// A compact marker; a failed optional probe never conceals the entry or its
    /// ordinary stat metadata. Explicit expansions report unavailable metadata.
    pub fn marker(&mut self, name: &OsStr, link: bool) -> Mark {
        #[cfg(target_os = "linux")]
        {
            if self.xattr_unsupported {
                return Mark {
                    marker: None,
                    no_xattrs: true,
                };
            }
            let Some(path) = self.prepare_path(name) else {
                return Mark::default();
            };
            // Single stack-buffered listxattr covers almost all files in one
            // syscall (cutting SELinux hosts from 3 syscalls/file down to 1).
            let mut stack = [0u8; 512];
            let result = unsafe {
                if link {
                    libc::llistxattr(path.as_ptr(), stack.as_mut_ptr().cast(), stack.len())
                } else {
                    libc::listxattr(path.as_ptr(), stack.as_mut_ptr().cast(), stack.len())
                }
            };
            if result == 0 {
                return Mark {
                    marker: None,
                    no_xattrs: true,
                };
            }
            if result > 0 {
                let has_acl_name = stack[..result as usize].split(|&b| b == 0).any(|key| {
                    key == b"system.posix_acl_access" || key == b"system.posix_acl_default"
                });
                let acl = has_acl_name
                    && [c"system.posix_acl_access", c"system.posix_acl_default"]
                        .iter()
                        .any(|attr| attribute(path, attr, link, &mut []).unwrap_or(0) > 4);
                return Mark {
                    marker: Some(if acl { '+' } else { '@' }),
                    no_xattrs: false,
                };
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ERANGE) => {
                    let acl = [c"system.posix_acl_access", c"system.posix_acl_default"]
                        .iter()
                        .any(|attr| attribute(path, attr, link, &mut []).unwrap_or(0) > 4);
                    Mark {
                        marker: Some(if acl { '+' } else { '@' }),
                        no_xattrs: false,
                    }
                }
                Some(libc::ENOTSUP) => {
                    self.xattr_unsupported = true;
                    Mark {
                        marker: None,
                        no_xattrs: true,
                    }
                }
                _ => Mark::default(),
            }
        }
        #[cfg(target_os = "macos")]
        {
            let mut no_xattrs = self.xattr_unsupported;
            if !self.fill_path(name) {
                return Mark::default();
            }
            if !self.xattr_unsupported {
                let Some(path) = CStr::from_bytes_with_nul(&self.path_buf).ok() else {
                    return Mark::default();
                };
                match list_attributes(path, link, &mut []) {
                    Ok(n) if n > 0 => {
                        return Mark {
                            marker: Some('@'),
                            no_xattrs: false,
                        };
                    }
                    Ok(_) => no_xattrs = true,
                    Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => {
                        self.xattr_unsupported = true;
                        no_xattrs = true;
                    }
                    Err(_) => no_xattrs = false,
                }
            }
            if self.acl_unsupported {
                return Mark {
                    marker: None,
                    no_xattrs,
                };
            }
            // Fast path: check ATTR_CMN_EXTENDED_SECURITY with getattrlist[at]
            // so files with no extended security skip acl_get_file/acl_free.
            match self.has_extended_security(name, link) {
                Ok(false) => {
                    return Mark {
                        marker: None,
                        no_xattrs,
                    };
                }
                Ok(true) => {}
                Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => {
                    self.acl_unsupported = true;
                    return Mark {
                        marker: None,
                        no_xattrs,
                    };
                }
                Err(_) => {
                    return Mark {
                        marker: None,
                        no_xattrs,
                    };
                }
            }
            let Some(path) = CStr::from_bytes_with_nul(&self.path_buf).ok() else {
                return Mark {
                    marker: None,
                    no_xattrs,
                };
            };
            let marker = mac::Acl::get(path, link)
                .ok()
                .filter(|acl| acl.has_entries())
                .map(|_| '+');
            Mark { marker, no_xattrs }
        }
    }

    #[cfg(target_os = "macos")]
    fn has_extended_security(&mut self, name: &OsStr, link: bool) -> io::Result<bool> {
        #[repr(C)]
        struct ExtSecBuf {
            length: u32,
            extsec: libc::attrreference_t,
            _tail: [u8; 64],
        }
        let mut list = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_EXTENDED_SECURITY,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut buf = ExtSecBuf {
            length: 0,
            extsec: libc::attrreference_t {
                attr_dataoffset: 0,
                attr_length: 0,
            },
            _tail: [0; 64],
        };
        let result = if let Some(dirfd) = self.dirfd {
            let bytes = name.as_bytes();
            if bytes.contains(&0) {
                return Ok(false);
            }
            self.name_buf.clear();
            self.name_buf.extend_from_slice(bytes);
            self.name_buf.push(0);
            let options = if link {
                libc::FSOPT_NOFOLLOW as libc::c_ulong
            } else {
                0
            };
            // SAFETY: valid dirfd, NUL-terminated name, valid attrlist and buffer.
            unsafe {
                libc::getattrlistat(
                    dirfd,
                    self.name_buf.as_ptr().cast(),
                    (&raw mut list).cast(),
                    (&raw mut buf).cast(),
                    std::mem::size_of::<ExtSecBuf>(),
                    options,
                )
            }
        } else {
            let options = if link { libc::FSOPT_NOFOLLOW } else { 0 };
            // SAFETY: self.path_buf was just NUL-terminated by prepare_path.
            unsafe {
                libc::getattrlist(
                    self.path_buf.as_ptr().cast(),
                    (&raw mut list).cast(),
                    (&raw mut buf).cast(),
                    std::mem::size_of::<ExtSecBuf>(),
                    options,
                )
            }
        };
        if result == 0 {
            Ok(buf.extsec.attr_length > 0)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn write(
        &mut self,
        out: &mut impl Write,
        name: &OsStr,
        link: bool,
        opts: &Options,
        owners: &mut crate::metadata::FormatCache,
        no_xattrs: bool,
    ) -> io::Result<()> {
        if !opts.xattrs && !opts.acl && !opts.context {
            return Ok(());
        }
        let Some(path) = self.prepare_path(name) else {
            return writeln!(out, "  metadata: unavailable");
        };
        if opts.xattrs && !no_xattrs {
            write_attributes(out, path, link)?;
        }
        if opts.acl {
            write_acl(out, path, link, opts.numeric, owners)?;
        }
        if opts.context {
            write_context(out, path, link)?;
        }
        Ok(())
    }
}

fn list_attributes(path: &CStr, link: bool, buffer: &mut [u8]) -> io::Result<usize> {
    let pointer = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    // SAFETY: NUL-terminated path and a writable buffer of the stated size.
    let result = unsafe {
        #[cfg(target_os = "macos")]
        {
            libc::listxattr(
                path.as_ptr(),
                pointer,
                buffer.len(),
                if link { libc::XATTR_NOFOLLOW } else { 0 },
            )
        }
        #[cfg(target_os = "linux")]
        {
            if link {
                libc::llistxattr(path.as_ptr(), pointer, buffer.len())
            } else {
                libc::listxattr(path.as_ptr(), pointer, buffer.len())
            }
        }
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}

fn attribute(path: &CStr, name: &CStr, link: bool, buffer: &mut [u8]) -> io::Result<usize> {
    let pointer = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    // SAFETY: NUL-terminated path/name and writable buffer of the stated size.
    let result = unsafe {
        #[cfg(target_os = "macos")]
        {
            libc::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                pointer,
                buffer.len(),
                0,
                if link { libc::XATTR_NOFOLLOW } else { 0 },
            )
        }
        #[cfg(target_os = "linux")]
        {
            if link {
                libc::lgetxattr(path.as_ptr(), name.as_ptr(), pointer, buffer.len())
            } else {
                libc::getxattr(path.as_ptr(), name.as_ptr(), pointer, buffer.len())
            }
        }
    };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}

fn absent(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOTSUP)) || {
        #[cfg(target_os = "macos")]
        {
            error.raw_os_error() == Some(libc::ENOATTR)
        }
        #[cfg(target_os = "linux")]
        {
            error.raw_os_error() == Some(libc::ENODATA)
        }
    }
}

fn write_attributes(out: &mut impl Write, path: &CStr, link: bool) -> io::Result<()> {
    let count = match list_attributes(path, link, &mut []) {
        Ok(0) => return Ok(()),
        Ok(count) if count <= BUFFER_LIMIT => count,
        Ok(_) => return writeln!(out, "  xattrs: omitted (name list exceeds 64 KiB)"),
        Err(error) if absent(&error) => return Ok(()),
        Err(_) => return writeln!(out, "  xattrs: unavailable"),
    };
    let mut names = vec![0; count];
    let count = match list_attributes(path, link, &mut names) {
        Ok(count) if count <= names.len() => count,
        _ => return writeln!(out, "  xattrs: unavailable (attributes changed)"),
    };
    let mut keys: Vec<_> = names[..count]
        .split(|b| *b == 0)
        .filter(|key| !key.is_empty())
        .take(ENTRY_LIMIT + 1)
        .collect();
    let truncated = keys.len() > ENTRY_LIMIT;
    keys.truncate(ENTRY_LIMIT);
    keys.sort_unstable();
    for key in keys {
        let Ok(name) = CString::new(key) else {
            continue;
        };
        let size = attribute(path, &name, link, &mut []);
        let label = escape(OsStr::from_bytes(key));
        match size {
            Ok(size) => writeln!(out, "  {label}\t{size} bytes")?,
            Err(_) => writeln!(out, "  {label}\t? bytes")?,
        }
    }
    if truncated {
        writeln!(out, "  xattrs: remaining attributes omitted (limit 256)")?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_attribute(path: &CStr, name: &CStr, link: bool) -> io::Result<Vec<u8>> {
    let count = attribute(path, name, link, &mut [])?;
    if count > BUFFER_LIMIT {
        return Err(io::Error::other("attribute exceeds 64 KiB"));
    }
    let mut value = vec![0; count];
    if count != 0 {
        let read = attribute(path, name, link, &mut value)?;
        if read > count {
            return Err(io::Error::other("attribute changed"));
        }
        value.truncate(read);
    }
    Ok(value)
}

#[cfg(target_os = "linux")]
fn write_context(out: &mut impl Write, path: &CStr, link: bool) -> io::Result<()> {
    let context = match read_attribute(path, c"security.selinux", link) {
        Ok(mut value) => {
            while value.last() == Some(&0) {
                value.pop();
            }
            escape(OsStr::from_bytes(&value))
        }
        Err(error) if absent(&error) => "-".into(),
        Err(_) => "?".into(),
    };
    writeln!(out, "  context: {context}")
}
#[cfg(target_os = "macos")]
fn write_context(out: &mut impl Write, _path: &CStr, _link: bool) -> io::Result<()> {
    writeln!(out, "  context: -")
}

#[cfg(target_os = "linux")]
fn write_acl(
    out: &mut impl Write,
    path: &CStr,
    link: bool,
    numeric: bool,
    owners: &mut crate::metadata::FormatCache,
) -> io::Result<()> {
    for (name, prefix) in [
        (c"system.posix_acl_access", ""),
        (c"system.posix_acl_default", "default:"),
    ] {
        match read_attribute(path, name, link) {
            Ok(bytes) => write_posix_acl(out, &bytes, prefix, numeric, owners)?,
            Err(error) if absent(&error) => (),
            Err(_) => writeln!(out, "  {prefix}acl: unavailable")?,
        }
    }
    Ok(())
}

// Linux's public POSIX ACL xattr wire format: little-endian version 2 followed
// by eight-byte (tag, permissions, id) records. No libacl dependency is needed.
#[cfg(any(target_os = "linux", test))]
fn write_posix_acl(
    out: &mut impl Write,
    bytes: &[u8],
    prefix: &str,
    numeric: bool,
    owners: &mut crate::metadata::FormatCache,
) -> io::Result<()> {
    if bytes.len() < 4 || bytes[..4] != 2_u32.to_le_bytes() || !(bytes.len() - 4).is_multiple_of(8)
    {
        return writeln!(out, "  {prefix}acl: unavailable (invalid ACL)");
    }
    for entry in bytes[4..].as_chunks::<8>().0.iter().take(ENTRY_LIMIT) {
        let tag = u16::from_le_bytes([entry[0], entry[1]]);
        let permissions = u16::from_le_bytes([entry[2], entry[3]]);
        let id = u32::from_le_bytes(entry[4..8].try_into().unwrap());
        let label = match tag {
            1 => "user:".into(),
            2 if numeric => format!("user:{id}"),
            2 => format!("user:{}", owners.name(id, false)),
            4 => "group:".into(),
            8 if numeric => format!("group:{id}"),
            8 => format!("group:{}", owners.name(id, true)),
            16 => "mask:".into(),
            32 => "other:".into(),
            _ => format!("tag-{tag}:{id}"),
        };
        writeln!(
            out,
            "  {prefix}{label}:{}{}{}",
            if permissions & 4 != 0 { 'r' } else { '-' },
            if permissions & 2 != 0 { 'w' } else { '-' },
            if permissions & 1 != 0 { 'x' } else { '-' }
        )?;
    }
    if (bytes.len() - 4) / 8 > ENTRY_LIMIT {
        writeln!(out, "  {prefix}acl: remaining entries omitted (limit 256)")?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn write_acl(
    out: &mut impl Write,
    path: &CStr,
    link: bool,
    numeric: bool,
    owners: &mut crate::metadata::FormatCache,
) -> io::Result<()> {
    match mac::Acl::get(path, link) {
        Ok(acl) => acl.write(out, numeric, owners),
        // Darwin reports ENOENT when FILESEC_ACL is absent, even for an
        // existing ordinary file. The listing's stat reports missing files.
        Err(error) if absent(&error) || error.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        Err(_) => writeln!(out, "  acl: unavailable"),
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::ffi::{c_int, c_void};
    // Darwin ACLs are opaque and libc-rs does not expose these functions.
    // Apple's sys/acl.h fixes ACL_TYPE_EXTENDED=0x100, FIRST=0, NEXT=-1,
    // qualifiers as 16-byte UUIDs, and ACL_MAX_ENTRIES=128.
    unsafe extern "C" {
        fn acl_get_file(path: *const libc::c_char, kind: c_int) -> *mut c_void;
        fn acl_get_link_np(path: *const libc::c_char, kind: c_int) -> *mut c_void;
        fn acl_free(value: *mut c_void) -> c_int;
        fn acl_get_entry(acl: *mut c_void, id: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_int) -> c_int;
        fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
        fn acl_get_permset_mask_np(entry: *mut c_void, mask: *mut u64) -> c_int;
        fn acl_get_flagset_np(entry: *mut c_void, flags: *mut *mut c_void) -> c_int;
        fn acl_get_flag_np(flags: *mut c_void, flag: c_int) -> c_int;
        fn mbr_uuid_to_id(uu: *const u8, uid: *mut libc::uid_t, id_type: *mut c_int) -> c_int;
    }
    pub(super) struct Acl(*mut c_void);
    impl Drop for Acl {
        fn drop(&mut self) {
            unsafe {
                acl_free(self.0);
            }
        }
    }
    impl Acl {
        pub(super) fn get(path: &CStr, link: bool) -> io::Result<Self> {
            let acl = unsafe {
                if link {
                    acl_get_link_np(path.as_ptr(), 0x100)
                } else {
                    acl_get_file(path.as_ptr(), 0x100)
                }
            };
            if acl.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(acl))
            }
        }
        pub(super) fn has_entries(&self) -> bool {
            let mut entry = std::ptr::null_mut();
            unsafe { acl_get_entry(self.0, 0, &mut entry) == 0 }
        }
        pub(super) fn write(
            &self,
            out: &mut impl Write,
            numeric: bool,
            owners: &mut crate::metadata::FormatCache,
        ) -> io::Result<()> {
            for index in 0..128 {
                let mut entry = std::ptr::null_mut();
                if unsafe { acl_get_entry(self.0, if index == 0 { 0 } else { -1 }, &mut entry) }
                    != 0
                {
                    break;
                }
                let mut tag = 0;
                let mut perms = 0;
                let mut flags = std::ptr::null_mut();
                let qualifier = unsafe { acl_get_qualifier(entry) };
                if qualifier.is_null() {
                    writeln!(out, "  {index}: acl: unavailable")?;
                    continue;
                }
                // SAFETY: a successful Darwin qualifier is a 16-byte UUID;
                // copy before freeing it. Other values remain owned by Acl.
                let uuid: [u8; 16] = unsafe { std::ptr::read(qualifier.cast()) };
                unsafe {
                    acl_free(qualifier);
                }
                if unsafe { acl_get_tag_type(entry, &mut tag) } != 0
                    || unsafe { acl_get_permset_mask_np(entry, &mut perms) } != 0
                {
                    writeln!(out, "  {index}: acl: unavailable")?;
                    continue;
                }
                let mut id: libc::uid_t = 0;
                let mut id_type: c_int = 0;
                if !numeric
                    && unsafe { mbr_uuid_to_id(uuid.as_ptr(), &mut id, &mut id_type) } == 0
                    && matches!(id_type, 0 | 1)
                {
                    let group = id_type == 1;
                    let kind = if group { "group" } else { "user" };
                    write!(out, "  {index}: {kind}:{}", owners.name(id, group))?;
                } else {
                    write!(out, "  {index}: uuid:")?;
                    for (i, byte) in uuid.iter().enumerate() {
                        if [4, 6, 8, 10].contains(&i) {
                            write!(out, "-")?;
                        }
                        write!(out, "{byte:02x}")?;
                    }
                }
                write!(
                    out,
                    " {}",
                    if tag == 1 {
                        "allow"
                    } else if tag == 2 {
                        "deny"
                    } else {
                        "unknown"
                    }
                )?;
                let mut separator = " ";
                for (bit, name) in [
                    (1, "read"),
                    (2, "write"),
                    (3, "execute"),
                    (4, "delete"),
                    (5, "append"),
                    (6, "delete_child"),
                    (7, "readattr"),
                    (8, "writeattr"),
                    (9, "readextattr"),
                    (10, "writeextattr"),
                    (11, "readsecurity"),
                    (12, "writesecurity"),
                    (13, "chown"),
                    (20, "synchronize"),
                ] {
                    if perms & (1 << bit) != 0 {
                        write!(out, "{separator}{name}")?;
                        separator = ",";
                    }
                }
                if unsafe { acl_get_flagset_np(entry, &mut flags) } == 0 {
                    for (bit, name) in [
                        (4, "inherited"),
                        (5, "file_inherit"),
                        (6, "directory_inherit"),
                        (7, "limit_inherit"),
                        (8, "only_inherit"),
                    ] {
                        if unsafe { acl_get_flag_np(flags, 1 << bit) } == 1 {
                            write!(out, "{separator}{name}")?;
                            separator = ",";
                        }
                    }
                }
                writeln!(out)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn posix_acls_decode_ids_masks_and_default_entries() {
        let mut owners = crate::metadata::FormatCache::default();
        let uid = unsafe { libc::geteuid() };
        let expected_user = owners.name(uid, false).to_owned();
        let unknown_uid = u32::MAX - 12345;
        let mut bytes = 2_u32.to_le_bytes().to_vec();
        for (tag, perms, id) in [
            (1_u16, 7_u16, u32::MAX),
            (2, 4, uid),
            (2, 4, unknown_uid),
            (16, 5, u32::MAX),
        ] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(perms.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        let mut out = Vec::new();
        write_posix_acl(&mut out, &bytes, "default:", true, &mut owners).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(
                "  default:user::rwx\n  default:user:{uid}:r--\n  default:user:{unknown_uid}:r--\n  default:mask::r-x\n"
            )
        );
        let mut named = Vec::new();
        write_posix_acl(&mut named, &bytes, "default:", false, &mut owners).unwrap();
        assert_eq!(
            String::from_utf8(named).unwrap(),
            format!(
                "  default:user::rwx\n  default:user:{expected_user}:r--\n  default:user:{unknown_uid}:r--\n  default:mask::r-x\n"
            )
        );
    }
    #[test]
    fn malformed_and_oversized_acls_are_bounded() {
        let mut owners = crate::metadata::FormatCache::default();
        for bytes in [vec![], vec![0; 4], vec![2, 0, 0, 0, 1]] {
            let mut out = Vec::new();
            write_posix_acl(&mut out, &bytes, "", true, &mut owners).unwrap();
            assert!(String::from_utf8(out).unwrap().contains("invalid ACL"));
        }
        let mut bytes = 2_u32.to_le_bytes().to_vec();
        bytes.resize(4 + 8 * 300, 0);
        let mut out = Vec::new();
        write_posix_acl(&mut out, &bytes, "", true, &mut owners).unwrap();
        assert_eq!(out.iter().filter(|&&c| c == b'\n').count(), ENTRY_LIMIT + 1);
    }
}
