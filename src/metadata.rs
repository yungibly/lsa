use crate::{
    artwork::Icon,
    cli::{Options, Time},
    display::{escape, write_spaces},
    entry::{Details, Entry, Kind},
    kitty, pool,
    preview::{self, Failure, Previews},
    style::Style,
};
use std::{
    fmt::Write as _,
    fs,
    io::{self, Write},
    os::fd::AsRawFd,
    path::Path,
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Mode,
    Links,
    User,
    Group,
    Uid,
    Gid,
    Size,
    Allocated,
    Inode,
    Modified,
    Flags,
}
const FIELD_COUNT: usize = 11;

/// Columns for this listing: `--fields`, or a preset shaped by -n, -g and -o,
/// then -s and -i prepend allocated size and inode (ls order).
fn selected(opts: &Options) -> Vec<Field> {
    let mut fields = if !opts.fields.is_empty() {
        opts.fields.clone()
    } else if opts.long || opts.numeric {
        let mut fields = vec![Field::Mode, Field::Links];
        if !opts.no_owner {
            fields.push(if opts.numeric {
                Field::Uid
            } else {
                Field::User
            });
        }
        if !opts.no_group {
            fields.push(if opts.numeric {
                Field::Gid
            } else {
                Field::Group
            });
        }
        fields.extend([Field::Size, Field::Modified]);
        fields
    } else {
        // Readable details omit the group; -g shows it in place of the owner.
        let mut fields = vec![Field::Mode, Field::Size];
        match (opts.no_owner, opts.no_group) {
            (false, _) => fields.push(Field::User),
            (true, false) => fields.push(Field::Group),
            (true, true) => {}
        }
        fields.push(Field::Modified);
        fields
    };
    if opts.flags && !fields.contains(&Field::Flags) {
        let position = fields
            .iter()
            .position(|f| *f == Field::Size)
            .unwrap_or(fields.len());
        fields.insert(position, Field::Flags);
    }
    for (wanted, field) in [(opts.blocks, Field::Allocated), (opts.inode, Field::Inode)] {
        if wanted && !fields.contains(&field) {
            fields.insert(0, field);
        }
    }
    fields
}

const OWNER_SLOTS: usize = 128;

pub struct FormatCache {
    // Bounded direct-mapped caches: O(1) memory, shared across recursive
    // listings, without silently degrading UID/GID #65+ to numeric IDs.
    users: Vec<Option<(u32, String, usize)>>,
    groups: Vec<Option<(u32, String, usize)>>,
    lookup_buf: Vec<u8>,
    // Directory entries often share timestamps. Retain 64 exact-second values,
    // avoiding repeated localtime_r work in both width and output passes.
    times: [Option<(i64, Option<Timestamp>)>; 64],
}
impl Default for FormatCache {
    fn default() -> Self {
        Self {
            users: Vec::new(),
            groups: Vec::new(),
            lookup_buf: Vec::new(),
            times: std::array::from_fn(|_| None),
        }
    }
}
impl FormatCache {
    fn timestamp(&mut self, seconds: i64) -> Option<Timestamp> {
        let slot = &mut self.times[seconds.rem_euclid(64) as usize];
        if let Some((key, value)) = slot
            && *key == seconds
        {
            return *value;
        }
        let value = timestamp(seconds);
        *slot = Some((seconds, value));
        value
    }
    pub fn name(&mut self, id: u32, group: bool) -> &str {
        self.name_with_width(id, group).0
    }
    fn name_with_width(&mut self, id: u32, group: bool) -> (&str, usize) {
        use unicode_width::UnicodeWidthStr;
        let names = if group {
            &mut self.groups
        } else {
            &mut self.users
        };
        if names.is_empty() {
            names.resize_with(OWNER_SLOTS, || None);
        }
        let index = (id.wrapping_mul(0x9e37_79b9) >> 25) as usize;
        let hit = matches!(names[index], Some((cached_id, _, _)) if cached_id == id);
        if !hit {
            if self.lookup_buf.is_empty() {
                self.lookup_buf.resize(16 * 1024, 0);
            }
            let buffer = &mut self.lookup_buf;
            let name = unsafe {
                // Reentrant libc APIs write only into the supplied structs/buffer.
                // Their returned name pointer is consumed before the buffer is reused.
                if group {
                    let mut record = std::mem::MaybeUninit::<libc::group>::uninit();
                    let mut result = std::ptr::null_mut();
                    if libc::getgrgid_r(
                        id,
                        record.as_mut_ptr(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                        &mut result,
                    ) == 0
                        && !result.is_null()
                    {
                        Some(
                            std::ffi::CStr::from_ptr((*result).gr_name)
                                .to_bytes()
                                .to_vec(),
                        )
                    } else {
                        None
                    }
                } else {
                    let mut record = std::mem::MaybeUninit::<libc::passwd>::uninit();
                    let mut result = std::ptr::null_mut();
                    if libc::getpwuid_r(
                        id,
                        record.as_mut_ptr(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                        &mut result,
                    ) == 0
                        && !result.is_null()
                    {
                        Some(
                            std::ffi::CStr::from_ptr((*result).pw_name)
                                .to_bytes()
                                .to_vec(),
                        )
                    } else {
                        None
                    }
                }
            };
            use std::os::unix::ffi::OsStrExt;
            let name = name
                .map(|bytes| escape(std::ffi::OsStr::from_bytes(&bytes)))
                .unwrap_or_else(|| id.to_string());
            let width = name.width();
            names[index] = Some((id, name, width));
        }
        let (_, name, width) = names[index].as_ref().unwrap();
        (name.as_str(), *width)
    }
}

#[inline]
fn decimal_digits(n: u64) -> usize {
    n.checked_ilog10().unwrap_or(0) as usize + 1
}

impl Field {
    /// Display width for pass-1 alignment without formatting pure-ASCII fixed
    /// or integer columns, and using cached display widths for owners.
    fn width(
        self,
        scratch: &mut String,
        entry: &Entry,
        details: &[Details],
        opts: &Options,
        owners: &mut FormatCache,
        time: Option<Timestamp>,
    ) -> usize {
        let Some(m) = entry.details(details) else {
            return 1;
        };
        match self {
            Self::Mode => 10,
            Self::Links => decimal_digits(m.links),
            Self::User => owners.name_with_width(m.uid, false).1,
            Self::Group => owners.name_with_width(m.gid, true).1,
            Self::Uid => decimal_digits(u64::from(m.uid)),
            Self::Gid => decimal_digits(u64::from(m.gid)),
            Self::Inode => decimal_digits(m.inode),
            Self::Modified => time_width(time, opts.twelve_hour),
            Self::Size if entry.kind == Kind::Directory => 1,
            Self::Size if matches!(entry.kind, Kind::BlockDevice | Kind::CharDevice) => {
                decimal_digits(libc::major(m.rdev as libc::dev_t) as u64)
                    + 1
                    + decimal_digits(libc::minor(m.rdev as libc::dev_t) as u64)
            }
            Self::Size => {
                scratch.clear();
                size(scratch, m.len, opts.human);
                scratch.len()
            }
            Self::Allocated => {
                scratch.clear();
                allocated(scratch, m.blocks, opts.human, opts.kibibytes);
                scratch.len()
            }
            Self::Flags => {
                if m.flags == 0 {
                    1
                } else {
                    scratch.clear();
                    file_flags(scratch, m.flags);
                    scratch.len()
                }
            }
        }
    }

    /// Format `self` into `out` and return its terminal display width.
    fn value(
        self,
        out: &mut String,
        entry: &Entry,
        details: &[Details],
        opts: &Options,
        owners: &mut FormatCache,
        time: Option<Timestamp>,
    ) -> usize {
        out.clear();
        let Some(m) = entry.details(details) else {
            out.push('?');
            return 1;
        };
        match self {
            Self::Mode => {
                permissions(out, m.mode);
                out.len()
            }
            Self::Links => {
                write!(out, "{}", m.links).unwrap();
                out.len()
            }
            Self::User | Self::Group => {
                let id = if self == Self::Group { m.gid } else { m.uid };
                let (name, width) = owners.name_with_width(id, self == Self::Group);
                out.push_str(name);
                width
            }
            Self::Uid => {
                write!(out, "{}", m.uid).unwrap();
                out.len()
            }
            Self::Gid => {
                write!(out, "{}", m.gid).unwrap();
                out.len()
            }
            // A directory's byte count describes its index, not its contents.
            Self::Size if entry.kind == Kind::Directory => {
                out.push('-');
                1
            }
            Self::Size if matches!(entry.kind, Kind::BlockDevice | Kind::CharDevice) => {
                write!(
                    out,
                    "{},{}",
                    libc::major(m.rdev as libc::dev_t),
                    libc::minor(m.rdev as libc::dev_t)
                )
                .unwrap();
                out.len()
            }
            Self::Size => {
                size(out, m.len, opts.human);
                out.len()
            }
            Self::Allocated => {
                allocated(out, m.blocks, opts.human, opts.kibibytes);
                out.len()
            }
            Self::Inode => {
                write!(out, "{}", m.inode).unwrap();
                out.len()
            }
            Self::Modified => {
                format_time(out, time, opts.twelve_hour);
                out.len()
            }
            Self::Flags => {
                file_flags(out, m.flags);
                out.len()
            }
        }
    }
}

pub fn parse_fields(list: &str) -> Result<Vec<Field>, String> {
    let mut fields = Vec::new();
    for name in list.split(',') {
        let field = match name {
            "mode" => Field::Mode, "links" => Field::Links, "uid" => Field::Uid,
            "user" => Field::User, "group" => Field::Group,
            "gid" => Field::Gid, "size" => Field::Size, "modified" => Field::Modified,
            "allocated" => Field::Allocated, "inode" => Field::Inode, "flags" => Field::Flags,
            _ => return Err("fields must be a comma-separated list of mode, links, user, group, uid, gid, size, allocated, inode, modified, or flags; names are always shown".into()),
        };
        if fields.contains(&field) {
            return Err(format!("duplicate metadata field: {name}"));
        }
        fields.push(field);
    }
    Ok(fields)
}

fn write_mode_colored(out: &mut impl Write, text: &str) -> io::Result<()> {
    // One SGR per run of equally colored ASCII bytes, then a single reset:
    // each switch resets, so dim never carries.
    let bytes = text.as_bytes();
    let code_for = |b: u8| match b {
        b'r' => b"33".as_slice(),
        b'w' => b"31",
        b'x' | b's' | b't' => b"32",
        b'-' => b"2",
        _ => b"36",
    };
    let mut start = 0;
    while start < bytes.len() {
        let code = code_for(bytes[start]);
        let mut end = start + 1;
        while end < bytes.len() && code_for(bytes[end]) == code {
            end += 1;
        }
        out.write_all(b"\x1b[0;")?;
        out.write_all(code)?;
        out.write_all(b"m")?;
        out.write_all(&bytes[start..end])?;
        start = end;
    }
    out.write_all(b"\x1b[0m")
}

#[allow(clippy::too_many_arguments)]
pub fn write<W: Write>(
    out: &mut W,
    dir: &Path,
    dirfd: Option<&fs::File>,
    entries: &[Entry],
    details: &[Details],
    opts: &Options,
    style: &Style,
    owners: &mut FormatCache,
    previews: Option<Previews<'_, '_>>,
) -> io::Result<()> {
    let fields = &selected(opts);
    // Reuse field storage across alignment and output; retain no formatted
    // metadata strings per entry, including numeric account-cache fallbacks.
    let mut value = String::with_capacity(32);
    let mut widths = [0; FIELD_COUNT];
    let heading = |field: Field| match field {
        Field::Mode => "Permissions",
        Field::Links => "Links",
        Field::User => "Owner",
        Field::Group => "Group",
        Field::Uid => "UID",
        Field::Gid => "GID",
        Field::Size => "Size",
        Field::Allocated => "Allocated",
        Field::Inode => "Inode",
        Field::Flags => "Flags",
        Field::Modified => match opts.time {
            Time::Modified => "Modified",
            Time::Changed => "Changed",
            Time::Accessed => "Accessed",
        },
    };
    let mut probe =
        (opts.long && fields.contains(&Field::Mode) || opts.xattrs || opts.acl || opts.context)
            .then(|| crate::extended::Probe::new(dir, dirfd.map(AsRawFd::as_raw_fd)));
    // Fuller, explicitly requested listings include optional metadata markers;
    // the automatic compact long view keeps its original stat-only cost.
    let markers: Vec<_> = if opts.long && fields.contains(&Field::Mode) {
        let probe = probe.as_mut().unwrap();
        entries
            .iter()
            .map(|entry| {
                if entry.has_details() {
                    probe.marker(&entry.name, entry.kind == Kind::Link)
                } else {
                    crate::extended::Mark::default()
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    // Convert each timestamp at most once across width and output passes. Keep
    // compact civil components (24 bytes including Option), not formatted strings.
    // The bounded exact-second cache still avoids conversions for repeated times.
    let times: Vec<_> = if fields.contains(&Field::Modified) {
        entries
            .iter()
            .map(|entry| {
                entry
                    .details(details)
                    .and_then(|m| owners.timestamp(m.modified))
            })
            .collect()
    } else {
        Vec::new()
    };
    for (row, entry) in entries.iter().enumerate() {
        let time = times.get(row).copied().flatten();
        let marker = markers.get(row).and_then(|m| m.marker);
        for (i, field) in fields.iter().enumerate() {
            let mut width = field.width(&mut value, entry, details, opts, owners, time);
            if *field == Field::Mode && entry.has_details() && marker.is_some() {
                width += 1;
            }
            widths[i] = widths[i].max(width);
        }
    }
    if opts.long && !dir.as_os_str().is_empty() && opts.fields.is_empty() && !opts.header {
        let blocks = entries
            .iter()
            .filter_map(|e| e.details(details))
            .fold(0_u64, |total, d| total.saturating_add(d.blocks));
        value.clear();
        allocated(&mut value, blocks, opts.human, opts.kibibytes);
        out.write_all(b"total ")?;
        out.write_all(value.as_bytes())?;
        out.write_all(b"\n")?;
    }
    if opts.header {
        for (i, field) in fields.iter().enumerate() {
            // All headings are pure ASCII.
            widths[i] = widths[i].max(heading(*field).len());
            value.clear();
            write!(value, "{:<width$}", heading(*field), width = widths[i]).unwrap();
            style.paint(out, "1;4", &value)?;
            out.write_all(b" ")?;
        }
        style.paint(out, "1;4", "Name")?;
        out.write_all(b"\n")?;
    }
    let metadata_width = widths[..fields.len()].iter().sum::<usize>() + fields.len();
    let dir_style = style.for_dir(dir);
    let mut link_buf = Vec::new();
    let mut target_buf = String::new();
    // One-row miniatures add no height. Each occupies the name's icon gutter,
    // and narrow terminals retain the ordinary complete text listing.
    let mut mini = None;
    let mut jobs = Vec::new();
    let mut attempts = Vec::new();
    let mut none = crate::cache::Cache::new(crate::cache::Location::Off);
    let mut unlimited = preview::Budget::new(0, None);
    let (cache, mut art, budget) = match previews {
        Some(Previews {
            term,
            budget,
            cache,
            art,
        }) => {
            if term.kitty
                && term.rows >= 3
                && term.cols >= metadata_width + 4 + 12
                && budget.attempts_left > 0
                && entries.iter().any(Entry::previewable)
            {
                let w = f64::from(term.cell_width) * 3.0;
                let h = f64::from(term.cell_height);
                let scale = (96.0 / w).min(64.0 / h).min(1.0);
                let (w, h) = (
                    (w * scale).round().max(1.0) as u32,
                    (h * scale).round().max(1.0) as u32,
                );
                // Settle attempts in listing order first, exactly as drawing
                // would, so workers can decode ahead without changing output.
                let bytes = kitty::byte_len(w, h, 3, 1);
                attempts.resize(entries.len(), false);
                for (attempt, entry) in attempts.iter_mut().zip(entries) {
                    if entry.previewable() && budget.begin(bytes) {
                        budget.placed(bytes);
                        *attempt = true;
                        jobs.push(preview::Job {
                            path: entry.path(dir),
                            width: w,
                            height: h,
                        });
                    }
                }
                mini = Some((w, h));
            }
            (cache, Some(art), budget)
        }
        None => (&mut none, None, &mut unlimited),
    };
    let mut write_row = |out: &mut W,
                         row: usize,
                         entry: &Entry,
                         image: Option<Result<kitty::Payload, Failure>>,
                         art: &mut Option<&mut preview::Artwork>|
     -> io::Result<()> {
        if image.is_some() {
            // Scroll before placement, then write this entry into the
            // reserved line. Do not print spaces over the image cells.
            out.write_all(b"\r\n\x1b[1A\r")?;
        }
        let mark = markers.get(row).copied().unwrap_or_default();
        let time = times.get(row).copied().flatten();
        for (i, field) in fields.iter().enumerate() {
            let mut width = field.value(&mut value, entry, details, opts, owners, time);
            if *field == Field::Mode
                && let Some(marker) = mark.marker
            {
                value.push(marker);
                width += 1;
            }
            let padding = widths[i] - width;
            let right = matches!(
                field,
                Field::Links
                    | Field::Uid
                    | Field::Gid
                    | Field::Size
                    | Field::Allocated
                    | Field::Inode
            );
            if right && padding > 0 {
                write_spaces(out, padding)?;
            }
            if *field == Field::Mode && style.color {
                write_mode_colored(out, &value)?;
            } else {
                style.paint(
                    out,
                    match field {
                        Field::Size | Field::Allocated => "32",
                        Field::Modified => "2",
                        Field::User | Field::Group | Field::Uid | Field::Gid => "33",
                        _ => "2",
                    },
                    &value,
                )?;
            }
            if !right && padding > 0 {
                write_spaces(out, padding)?;
            }
            out.write_all(b" ")?;
        }
        if let Some((w, h)) = mini {
            if let Some(image) = image.filter(|i| !matches!(i, Err(Failure::Unavailable))) {
                match &image {
                    Ok(payload) => payload.write(out, 3, 1)?,
                    Err(_) => art
                        .as_deref_mut()
                        .expect("previews supply artwork")
                        .get(Icon::Error, w, h, style.color)
                        .write(out, 3, 1)?,
                }
                write!(out, "\x1b[{}G", metadata_width + 5)?;
            } else if style.icons != crate::style::Icons::None {
                // Every icon is verified width 1, so the 4-cell gutter needs 3 spaces.
                dir_style.write_label(out, entry, style.icon(entry))?;
                out.write_all(b"   ")?;
            } else {
                out.write_all(b"    ")?;
            }
            dir_style.write_label(out, entry, &style.name(entry))?;
        } else {
            dir_style.write_name(out, entry)?;
        }
        if entry.kind == Kind::Link {
            target_buf.clear();
            target_buf.push_str(" -> ");
            match crate::entry::read_link(dirfd, dir, &entry.name, &mut link_buf) {
                Ok(p) => {
                    target_buf.push_str(&crate::display::filename(
                        p.as_os_str(),
                        opts.quote_controls,
                    ));
                }
                Err(_) => target_buf.push('?'),
            }
            style.paint(out, style.target_code(entry), &target_buf)?;
        }
        out.write_all(b"\n")?;
        if opts.xattrs || opts.acl || opts.context {
            probe.as_mut().unwrap().write(
                out,
                &entry.name,
                entry.kind == Kind::Link,
                opts,
                owners,
                mark.no_xattrs,
            )?;
        }
        Ok(())
    };
    // Skip worker pool setup completely when no miniatures are being drawn.
    if jobs.is_empty() {
        for (row, entry) in entries.iter().enumerate() {
            write_row(out, row, entry, None, &mut art)?;
        }
        return Ok(());
    }
    let cache = Mutex::new(cache);
    preview::decoding(&jobs, || {
        pool::ordered(
            &jobs,
            pool::workers(),
            |job| preview::decode(job, &cache),
            |results| -> io::Result<()> {
                for (row, entry) in entries.iter().enumerate() {
                    // Broken previews get shared error art, unavailable ones an icon.
                    let image = if attempts[row] && !budget.out_of_time() {
                        let image = budget.take(results, out)?.unwrap_or(Err(Failure::Broken));
                        if budget.out_of_time() {
                            results.stop();
                        }
                        Some(image)
                    } else {
                        None
                    };
                    write_row(out, row, entry, image, &mut art)?;
                }
                // Decodes still running only finish for the cache.
                out.flush()
            },
        )
    })
}

/// Allocated blocks arrive in the kernel's 512-byte units. Keep readable bytes
/// by default, explicit bytes for --bytes, and rounded KiB for -k.
pub fn allocated(out: &mut String, blocks: u64, human: bool, kibibytes: bool) {
    if kibibytes {
        write!(out, "{}", blocks.div_ceil(2)).unwrap();
    } else {
        size(out, blocks.saturating_mul(512), human);
    }
}

fn file_flags(out: &mut String, flags: u32) {
    if flags == 0 {
        out.push('-');
        return;
    }
    let mut remaining = flags;
    for (bit, name) in [
        (0x1, "nodump"),
        (0x2, "uchg"),
        (0x4, "uappnd"),
        (0x8, "opaque"),
        (0x20, "compressed"),
        (0x40, "tracked"),
        (0x80, "datavault"),
        (0x8000, "hidden"),
        (0x10000, "arch"),
        (0x20000, "schg"),
        (0x40000, "sappnd"),
        (0x80000, "restricted"),
        (0x100000, "nounlink"),
        (0x800000, "firmlink"),
        (0x40000000, "dataless"),
    ] {
        if flags & bit != 0 {
            if !out.is_empty() {
                out.push(',');
            }
            out.push_str(name);
            remaining &= !bit;
        }
    }
    if remaining != 0 {
        if !out.is_empty() {
            out.push(',');
        }
        write!(out, "0x{remaining:x}").unwrap();
    }
}

fn size(out: &mut String, n: u64, human: bool) {
    if !human || n < 1024 {
        write!(out, "{n}").unwrap();
        return;
    }
    let mut v = n as f64;
    let mut unit = "";
    for u in ["K", "M", "G", "T", "P", "E"] {
        v /= 1024.0;
        unit = u;
        if v < 1023.95 {
            break;
        }
    }
    write!(out, "{v:.1}{unit}").unwrap();
}

#[derive(Clone, Copy, Debug)]
struct Timestamp {
    year: i64,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
}

fn timestamp(seconds: i64) -> Option<Timestamp> {
    // Infer the C time type; musl is transitioning the named alias to time64.
    let time = seconds as _;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers are valid, and tm is read only after success.
    if unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) }.is_null() {
        return None;
    }
    let tm = unsafe { tm.assume_init() };
    Some(Timestamp {
        year: i64::from(tm.tm_year) + 1900,
        month: (tm.tm_mon + 1) as u8,
        day: tm.tm_mday as u8,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
    })
}

fn time_width(time: Option<Timestamp>, twelve_hour: bool) -> usize {
    let year = time.map_or(4, |t| {
        let digits = t.year.unsigned_abs().checked_ilog10().unwrap_or(0) as usize + 1;
        (digits + usize::from(t.year < 0)).max(4)
    });
    year + 12 + if twelve_hour { 3 } else { 0 }
}

fn format_time(out: &mut String, time: Option<Timestamp>, twelve_hour: bool) {
    let Some(t) = time else {
        out.push_str(if twelve_hour {
            "????-??-?? ??:?? ??"
        } else {
            "????-??-?? ??:??"
        });
        return;
    };
    let hour = if twelve_hour {
        (t.hour + 11) % 12 + 1
    } else {
        t.hour
    };
    let suffix = if !twelve_hour {
        ""
    } else if t.hour < 12 {
        " AM"
    } else {
        " PM"
    };
    write!(
        out,
        "{:04}-{:02}-{:02} {:02}:{:02}{suffix}",
        t.year, t.month, t.day, hour, t.minute
    )
    .unwrap();
}

// mode_t constants are u16 on macOS and u32 on Linux; retain portable casts.
#[allow(clippy::unnecessary_cast)]
fn permissions(out: &mut String, mode: u32) {
    out.push_str(match mode & libc::S_IFMT as u32 {
        x if x == libc::S_IFDIR as u32 => "d",
        x if x == libc::S_IFLNK as u32 => "l",
        x if x == libc::S_IFIFO as u32 => "p",
        x if x == libc::S_IFSOCK as u32 => "s",
        x if x == libc::S_IFCHR as u32 => "c",
        x if x == libc::S_IFBLK as u32 => "b",
        _ => "-",
    });
    for shift in [6, 3, 0] {
        out.push(if mode & (4 << shift) != 0 { 'r' } else { '-' });
        out.push(if mode & (2 << shift) != 0 { 'w' } else { '-' });
        let exec = mode & (1 << shift) != 0;
        let special =
            mode & (if shift == 6 {
                0o4000
            } else if shift == 3 {
                0o2000
            } else {
                0o1000
            }) != 0;
        out.push(match (exec, special, shift) {
            (true, true, 0) => 't',
            (false, true, 0) => 'T',
            (true, true, _) => 's',
            (false, true, _) => 'S',
            (true, false, _) => 'x',
            _ => '-',
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_formats_midnight_noon_and_unusual_year_widths() {
        let mut value = String::new();
        for (hour, expected) in [
            (0, "12:07 AM"),
            (1, "01:07 AM"),
            (11, "11:07 AM"),
            (12, "12:07 PM"),
            (13, "01:07 PM"),
            (23, "11:07 PM"),
        ] {
            for year in [-10000, -1, 0, 2026, 10000, i64::from(i32::MAX) + 1900] {
                let time = Some(Timestamp {
                    year,
                    month: 9,
                    day: 10,
                    hour,
                    minute: 7,
                });
                value.clear();
                format_time(&mut value, time, true);
                assert!(value.ends_with(expected));
                for twelve_hour in [false, true] {
                    value.clear();
                    format_time(&mut value, time, twelve_hour);
                    assert_eq!(value.len(), time_width(time, twelve_hour));
                }
            }
        }
        for twelve_hour in [false, true] {
            value.clear();
            format_time(&mut value, None, twelve_hour);
            assert_eq!(value.len(), time_width(None, twelve_hour));
        }
    }
    #[test]
    fn missing_metadata_keeps_the_entry_and_fields() {
        let entry = Entry::new("lost", Kind::File);
        let opts = Options {
            long: true,
            fields: vec![Field::Size, Field::Mode],
            ..Options::default()
        };
        let mut out = Vec::new();
        write(
            &mut out,
            Path::new(""),
            None,
            &[entry],
            &[],
            &opts,
            &Style::default(),
            &mut FormatCache::default(),
            None,
        )
        .unwrap();
        assert_eq!(out, b"? ? lost\n");
    }
    #[test]
    fn owner_group_inode_and_allocation_presets() {
        use Field::*;
        let fields =
            |flags: &[&str]| selected(&crate::cli::parse(flags.iter().map(Into::into)).unwrap());
        assert_eq!(fields(&[]), [Mode, Size, User, Modified]);
        assert_eq!(fields(&["-l"]), [Mode, Links, User, Group, Size, Modified]);
        assert_eq!(fields(&["-o"]), [Mode, Links, User, Size, Modified]);
        assert_eq!(fields(&["-g"]), [Mode, Links, Group, Size, Modified]);
        assert_eq!(fields(&["-og"]), [Mode, Links, Size, Modified]);
        assert_eq!(fields(&["-n"]), [Mode, Links, Uid, Gid, Size, Modified]);
        assert_eq!(fields(&["-ng"]), [Mode, Links, Gid, Size, Modified]);
        assert_eq!(fields(&["-no"]), [Mode, Links, Uid, Size, Modified]);
        assert_eq!(
            fields(&["-is"]),
            [Inode, Allocated, Mode, Size, User, Modified]
        );
        assert_eq!(fields(&["-i", "--fields=size,inode"]), [Size, Inode]);
        assert_eq!(fields(&["-s", "--fields=mode"]), [Allocated, Mode]);
    }
    #[test]
    fn directories_show_no_byte_size_and_mode_colors_switch_per_run() {
        let details = |mode: u32| Details {
            mode,
            uid: 0,
            gid: 0,
            len: 736,
            links: 1,
            inode: 0,
            blocks: 0,
            rdev: 0,
            flags: 0,
            modified: 0,
            modified_nsec: 0,
        };
        let store = vec![details(0o040755), details(0o100644)];
        let mut folder = Entry::new("folder", Kind::Directory);
        folder.details = 0;
        let mut file = Entry::new("file", Kind::File);
        file.details = 1;
        let opts = Options {
            long: true,
            human: true,
            fields: vec![Field::Size, Field::Mode],
            ..Options::default()
        };
        let mut out = Vec::new();
        write(
            &mut out,
            Path::new(""),
            None,
            &[folder, file],
            &store,
            &opts,
            &Style::default(),
            &mut FormatCache::default(),
            None,
        )
        .unwrap();
        assert_eq!(out, b"  - drwxr-xr-x folder\n736 -rw-r--r-- file\n");
        let mut style = Style::default();
        style.color = true;
        let mut file = Entry::new("file", Kind::File);
        file.details = 1;
        let opts = Options {
            fields: vec![Field::Mode],
            ..opts
        };
        let mut out = Vec::new();
        write(
            &mut out,
            Path::new(""),
            None,
            &[file],
            &store,
            &opts,
            &style,
            &mut FormatCache::default(),
            None,
        )
        .unwrap();
        let expected = "\x1b[0;2m-\x1b[0;33mr\x1b[0;31mw\x1b[0;2m-\x1b[0;33mr\x1b[0;2m--\x1b[0;33mr\x1b[0;2m--\x1b[0m file\n";
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
    #[test]
    #[allow(clippy::unnecessary_cast)] // mode_t differs between macOS and Linux.
    fn unix_modes_and_sizes() {
        let mut value = String::new();
        for (mode, expected) in [
            (libc::S_IFDIR as u32 | 0o1777, "drwxrwxrwt"),
            (libc::S_IFREG as u32 | 0o4644, "-rwSr--r--"),
        ] {
            value.clear();
            permissions(&mut value, mode);
            assert_eq!(value, expected);
        }
        for (n, human, expected) in [
            (0, true, "0"),
            (1023, true, "1023"),
            (1024, true, "1.0K"),
            (1536, true, "1.5K"),
            (1536, false, "1536"),
            (1024 * 1024 - 52, true, "1023.9K"),
            (1024 * 1024 - 51, true, "1.0M"),
            (1024 * 1024 - 1, true, "1.0M"),
            (1024 * 1024, true, "1.0M"),
            (1024_u64.pow(3) - 1, true, "1.0G"),
            (u64::MAX, true, "16.0E"),
            (u64::MAX, false, "18446744073709551615"),
        ] {
            value.clear();
            size(&mut value, n, human);
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn account_cache_stays_bounded_while_resolving_past_capacity() {
        let mut owners = FormatCache::default();
        // Fill every slot, then look up the real current user and an unknown ID:
        // cache storage stays bounded at OWNER_SLOTS without degrading valid
        // owners to numeric IDs.
        for id in 0..(OWNER_SLOTS as u32 + 16) {
            let _ = owners.name(id, false);
            let _ = owners.name(id, true);
        }
        assert_eq!(owners.users.len(), OWNER_SLOTS);
        assert_eq!(owners.groups.len(), OWNER_SLOTS);
        let store = vec![Details {
            mode: 0,
            uid: u32::MAX,
            gid: 0,
            len: 0,
            links: u64::MAX,
            inode: u64::MAX,
            blocks: u64::MAX,
            rdev: 0,
            flags: 0,
            modified: 0,
            modified_nsec: 0,
        }];
        let mut entry = Entry::new("entry", Kind::File);
        entry.details = 0;
        let opts = Options::default();
        let mut value = String::new();
        for (field, expected) in [
            (Field::Links, "18446744073709551615"),
            (Field::User, "4294967295"),
            (Field::Uid, "4294967295"),
            (Field::Gid, "0"),
            (Field::Size, "0"),
            (Field::Inode, "18446744073709551615"),
            (Field::Allocated, "18446744073709551615"),
        ] {
            field.value(&mut value, &entry, &store, &opts, &mut owners, None);
            assert_eq!(value, expected);
        }
        // Current user still resolves even after >OWNER_SLOTS prior IDs.
        let uid = unsafe { libc::geteuid() };
        let expected_user = FormatCache::default().name(uid, false).to_owned();
        assert_eq!(owners.name(uid, false), expected_user);
        entry.details = crate::entry::NO_DETAILS;
        Field::User.value(&mut value, &entry, &store, &opts, &mut owners, None);
        assert_eq!(value, "?");
        assert_eq!(owners.users.len(), OWNER_SLOTS);
        assert_eq!(owners.groups.len(), OWNER_SLOTS);
    }

    #[test]
    fn allocated_units_and_file_flags_preserve_useful_information() {
        let mut value = String::new();
        for (blocks, human, kibibytes, expected) in [
            (3, true, false, "1.5K"),
            (3, false, false, "1536"),
            (3, false, true, "2"),
            (0, false, true, "0"),
            (u64::MAX, false, true, "9223372036854775808"),
        ] {
            value.clear();
            allocated(&mut value, blocks, human, kibibytes);
            assert_eq!(value, expected);
        }
        value.clear();
        file_flags(&mut value, 0);
        assert_eq!(value, "-");
        value.clear();
        file_flags(&mut value, 0x8003);
        assert_eq!(value, "nodump,uchg,hidden");
        value.clear();
        file_flags(&mut value, 0x10);
        assert_eq!(value, "0x10");
    }

    #[test]
    fn devices_show_major_minor_numbers_instead_of_size() {
        let store = vec![Details {
            mode: 0,
            uid: 0,
            gid: 0,
            len: 999,
            links: 1,
            inode: 0,
            blocks: 0,
            rdev: libc::makedev(12, 34) as u64,
            flags: 0,
            modified: 0,
            modified_nsec: 0,
        }];
        for kind in [Kind::BlockDevice, Kind::CharDevice] {
            let mut device = Entry::new("device", kind);
            device.details = 0;
            let mut value = String::new();
            Field::Size.value(
                &mut value,
                &device,
                &store,
                &Options::default(),
                &mut FormatCache::default(),
                None,
            );
            assert_eq!(value, "12,34");
        }
    }
}
