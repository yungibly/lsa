use crate::{
    cli::{IconStyle, Options},
    display::{filename, filename_width},
    entry::{Details, Entry, Kind},
    filetype::Category,
    terminal::Terminal,
};
use std::{
    borrow::Cow,
    collections::HashMap,
    env,
    ffi::OsStr,
    io::{self, Write},
    path::{Component, Path},
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Icons {
    #[default]
    None,
    Portable,
    Nerd,
}

#[derive(Default)]
pub struct Style {
    pub color: bool,
    pub icons: Icons,
    pub classify: bool,
    /// `-p`: mark only directories with `/`.
    pub slash: bool,
    quote_controls: bool,
    prefix: Prefix,
    hyperlinks: Option<Hyperlinks>,
    colors: Colors,
}

#[derive(Default)]
struct Prefix {
    inode: bool,
    blocks: bool,
    human: bool,
    kibibytes: bool,
}

/// Validated LS_COLORS rules. Type keys map directly; `*suffix` rules are
/// indexed so lookups stay constant-time with the hundreds of rules that
/// generated palettes (dircolors, vivid) contain. The last matching rule wins.
/// Value strings are sliced from `raw` to avoid per-rule heap allocations.
#[derive(Default)]
struct Colors {
    raw: String,
    types: [Option<(u32, u32)>; TYPE_KEYS.len()],
    // Populated only when at least one `*.` rule key contains ASCII uppercase.
    exact: HashMap<Box<str>, (usize, u32, u32)>,
    // ASCII-lowercased `*.` suffixes: (rule_index, value_start, value_end).
    folded: HashMap<Box<str>, (usize, u32, u32)>,
    // Other literal suffixes such as `*~`, matched by comparison.
    other: Vec<(usize, Box<str>, u32, u32)>,
    has_upper_keys: bool,
}

const TYPE_KEYS: [&str; 10] = ["di", "ln", "or", "mi", "pi", "so", "bd", "cd", "ex", "fi"];
const TYPE_DI: usize = 0;
const TYPE_LN: usize = 1;
const TYPE_OR: usize = 2;
const TYPE_MI: usize = 3;
const TYPE_PI: usize = 4;
const TYPE_SO: usize = 5;
const TYPE_BD: usize = 6;
const TYPE_CD: usize = 7;
const TYPE_EX: usize = 8;
const TYPE_FI: usize = 9;
// Bounds on untrusted environment text: rule count and key/value length.
const COLOR_RULES: usize = 4096;
const COLOR_FIELD: usize = 64;

impl Colors {
    fn read(&mut self, colors: &str) {
        let base = self.raw.len();
        self.raw.push_str(colors);
        let needs_exact = self.has_upper_keys
            || colors.split(':').take(COLOR_RULES).any(|rule| {
                rule.split_once('=')
                    .and_then(|(k, _)| k.strip_prefix("*."))
                    .is_some_and(|s| s.bytes().any(|b| b.is_ascii_uppercase()))
            });
        if needs_exact && !self.has_upper_keys {
            self.exact
                .extend(self.folded.iter().map(|(k, &v)| (k.clone(), v)));
            self.has_upper_keys = true;
        }
        // Only bounded SGR values are accepted; environment text cannot inject
        // arbitrary terminal commands.
        for (index, rule) in colors.split(':').take(COLOR_RULES).enumerate() {
            let Some((key, value)) = rule.split_once('=') else {
                continue;
            };
            if key.len() > COLOR_FIELD
                || value.len() > COLOR_FIELD
                || !value.bytes().all(|b| b.is_ascii_digit() || b == b';')
            {
                continue;
            }
            let start = (value.as_ptr() as usize - colors.as_ptr() as usize + base) as u32;
            let end = start + value.len() as u32;
            if let Some(suffix) = key.strip_prefix('*') {
                if suffix.starts_with('.') {
                    let span = (index, start, end);
                    let lowered: Box<str> = if suffix.bytes().any(|b| b.is_ascii_uppercase()) {
                        suffix.to_ascii_lowercase().into_boxed_str()
                    } else {
                        Box::from(suffix)
                    };
                    self.folded.insert(lowered, span);
                    if self.has_upper_keys {
                        self.exact.insert(Box::from(suffix), span);
                    }
                } else if !suffix.is_empty() {
                    self.other.push((index, Box::from(suffix), start, end));
                }
            } else if let Some(slot) = TYPE_KEYS.iter().position(|k| *k == key) {
                self.types[slot] = Some((start, end));
            }
        }
    }

    #[inline]
    fn slice(&self, start: u32, end: u32) -> &str {
        &self.raw[start as usize..end as usize]
    }

    #[inline]
    fn get(&self, slot: usize, default: &'static str) -> &str {
        self.types[slot].map_or(default, |(start, end)| self.slice(start, end))
    }

    /// The last matching suffix rule. Exact case wins over an ASCII
    /// case-insensitive match (`*.jpg` also colors `PHOTO.JPG`).
    fn suffix(&self, name: &str) -> Option<&str> {
        fn later(best: &mut Option<(usize, u32, u32)>, index: usize, start: u32, end: u32) {
            if best.is_none_or(|(current, _, _)| index > current) {
                *best = Some((index, start, end));
            }
        }
        if self.folded.is_empty() && self.other.is_empty() {
            return None;
        }
        let dots = || name.match_indices('.').map(|(at, _)| &name[at..]);
        let mut best = None;
        if self.has_upper_keys {
            for &(index, start, end) in dots().filter_map(|suffix| self.exact.get(suffix)) {
                later(&mut best, index, start, end);
            }
        } else {
            // Every key in `folded` is lowercase, so any all-lowercase suffix
            // hitting `folded` is an exact match.
            for &(index, start, end) in dots()
                .filter(|suffix| !suffix.bytes().any(|b| b.is_ascii_uppercase()))
                .filter_map(|suffix| self.folded.get(suffix))
            {
                later(&mut best, index, start, end);
            }
        }
        for &(index, ref suffix, start, end) in &self.other {
            if name.ends_with(suffix.as_ref()) {
                later(&mut best, index, start, end);
            }
        }
        if best.is_none()
            && !self.folded.is_empty()
            && (self.has_upper_keys || name.bytes().any(|b| b.is_ascii_uppercase()))
        {
            // Case-insensitive fallback; rule keys never exceed COLOR_FIELD.
            let mut buffer = [0; COLOR_FIELD];
            for suffix in dots().filter(|suffix| suffix.len() <= COLOR_FIELD) {
                let folded = &mut buffer[..suffix.len()];
                folded.copy_from_slice(suffix.as_bytes());
                folded.make_ascii_lowercase();
                // ASCII lowercasing keeps valid UTF-8 valid.
                if let Some(&(index, start, end)) = std::str::from_utf8(folded)
                    .ok()
                    .and_then(|folded| self.folded.get(folded))
                {
                    later(&mut best, index, start, end);
                }
            }
        }
        best.map(|(_, start, end)| self.slice(start, end))
    }
}

impl Style {
    pub fn detect(opts: &Options, term: &Terminal) -> Self {
        let interactive =
            term.tty && env::var_os("TERM").is_some_and(|v| !v.is_empty() && v != "dumb");
        let no_color = env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let mut style = Self {
            color: opts.color.enabled(interactive && !no_color),
            icons: if !opts.icons.enabled(interactive) {
                Icons::None
            } else {
                // Fonts belong to the user's terminal configuration. Terminal
                // names (including multiplexers) cannot tell us glyph support.
                match opts.icon_style {
                    IconStyle::Nerd => Icons::Nerd,
                    IconStyle::Portable => Icons::Portable,
                }
            },
            classify: opts.classify,
            slash: opts.slash,
            quote_controls: opts.quote_controls,
            prefix: Prefix {
                inode: opts.inode,
                blocks: opts.blocks,
                human: opts.human,
                kibibytes: opts.kibibytes,
            },
            // A remote file need not exist on the machine displaying the
            // terminal. Force remains available, with a hostname in every URI.
            hyperlinks: opts
                .hyperlink
                .enabled(interactive && !term.ssh)
                .then(Hyperlinks::detect)
                .flatten(),
            ..Self::default()
        };
        if style.color
            && let Ok(colors) = env::var("LS_COLORS")
        {
            style.colors.read(&colors);
        }
        style
    }

    pub fn needs_mode(&self) -> bool {
        self.color || self.icons != Icons::None || self.classify
    }

    pub fn icon(&self, entry: &Entry) -> &'static str {
        let nerd = self.icons == Icons::Nerd;
        match entry.kind {
            Kind::Directory => {
                if nerd {
                    "\u{f07b}"
                } else {
                    "▸"
                }
            }
            Kind::Link if entry.broken() => {
                if nerd {
                    "\u{f127}"
                } else {
                    "↛"
                }
            }
            Kind::Link => {
                if nerd {
                    "\u{f0c1}"
                } else {
                    "↗"
                }
            }
            Kind::Pipe => {
                if nerd {
                    "\u{f731}"
                } else {
                    "│"
                }
            }
            Kind::Socket => {
                if nerd {
                    "\u{f1e6}"
                } else {
                    "○"
                }
            }
            Kind::BlockDevice | Kind::CharDevice => {
                if nerd {
                    "\u{f0a0}"
                } else {
                    "▣"
                }
            }
            Kind::Unknown => "?",
            Kind::File if entry.executable() && entry.class.category == Category::File => {
                if nerd {
                    "\u{f489}"
                } else {
                    "*"
                }
            }
            Kind::File => match (entry.class.category, nerd) {
                (Category::Image, true) => "\u{f1c5}",
                (Category::Image, false) => "▧",
                (Category::Video, true) => "\u{f1c8}",
                (Category::Video, false) => "▷",
                (Category::Audio, true) => "\u{f001}",
                (Category::Audio, false) => "♪",
                (Category::Archive, true) => "\u{f1c6}",
                (Category::Archive, false) => "▣",
                (Category::Code, true) => "\u{f121}",
                (Category::Code, false) => "λ",
                (Category::Config, true) => "\u{e615}",
                (Category::Config, false) => "≡",
                (Category::Document, true) => "\u{f15c}",
                (Category::Document, false) => "≡",
                (_, true) => "\u{f15b}",
                (_, false) => "·",
            },
        }
    }

    // Measure the same components that write_name streams, without building an
    // icon-prefixed String just to discard it after planning the columns.
    // All icons are verified width 1; the separating space and ASCII classifier
    // reset Unicode width state, so sequences cannot cross these boundaries.
    pub fn label_width(&self, entry: &Entry) -> usize {
        filename_width(&entry.name, self.quote_controls)
            + self.suffix(entry).len()
            + if self.icons == Icons::None { 0 } else { 2 }
    }

    /// Names below a thumbnail retain classification and links, without a
    /// redundant font glyph. Long-view thumbnails use the same text path.
    pub fn name<'a>(&self, entry: &'a Entry) -> Cow<'a, str> {
        let mut name = filename(&entry.name, self.quote_controls);
        let suffix = self.suffix(entry);
        if !suffix.is_empty() {
            name.to_mut().push_str(suffix);
        }
        name
    }

    fn suffix(&self, entry: &Entry) -> &'static str {
        if !self.classify {
            return if self.slash && entry.kind == Kind::Directory {
                "/"
            } else {
                ""
            };
        }
        match entry.kind {
            Kind::Directory => "/",
            Kind::Link => "@",
            Kind::Pipe => "|",
            Kind::Socket => "=",
            Kind::File if entry.executable() => "*",
            _ => "",
        }
    }

    fn code<'a>(&'a self, entry: &Entry) -> &'a str {
        let (slot, default) = match entry.kind {
            Kind::Directory => (TYPE_DI, "1;34"),
            Kind::Link if entry.broken() => (TYPE_OR, "31"),
            Kind::Link => (TYPE_LN, "36"),
            Kind::Pipe => (TYPE_PI, "33"),
            Kind::Socket => (TYPE_SO, "35"),
            Kind::BlockDevice => (TYPE_BD, "33"),
            Kind::CharDevice => (TYPE_CD, "33"),
            Kind::Unknown => (TYPE_FI, "31"),
            Kind::File if entry.executable() && entry.class.category == Category::File => {
                (TYPE_EX, "32")
            }
            Kind::File => {
                if let Some(code) = entry
                    .name
                    .to_str()
                    .and_then(|name| self.colors.suffix(name))
                {
                    return code;
                }
                (
                    TYPE_FI,
                    // Ordinary files keep the terminal's default foreground,
                    // which stays readable on light and dark themes alike.
                    match entry.class.category {
                        Category::Image | Category::Video | Category::Audio => "35",
                        Category::Archive => "31",
                        Category::Code => "36",
                        Category::Config => "33",
                        _ => "",
                    },
                )
            }
        };
        self.colors.get(slot, default)
    }

    /// Color for a long listing's ` -> target`: dim, or `mi` when dangling.
    pub fn target_code(&self, entry: &Entry) -> &str {
        if entry.broken() {
            self.colors.get(TYPE_MI, "31")
        } else {
            "2"
        }
    }

    /// Pre-encode the listing directory's OSC 8 URI prefix once per listing.
    pub fn for_dir<'a>(&'a self, dir: &'a Path) -> DirStyle<'a> {
        let link_prefix = self
            .hyperlinks
            .as_ref()
            .filter(|_| !dir.as_os_str().is_empty())
            .map(|links| links.dir_prefix(dir));
        DirStyle {
            style: self,
            dir,
            link_prefix,
        }
    }

    #[cfg(test)]
    pub fn write_name(&self, out: &mut impl Write, dir: &Path, entry: &Entry) -> io::Result<()> {
        self.for_dir(dir).write_name(out, entry)
    }

    fn write_prefix(&self, entry: &Entry, details: &[Details], buf: &mut String) {
        use std::fmt::Write as _;
        buf.clear();
        if !self.prefix.inode && !self.prefix.blocks {
            return;
        }
        let meta = entry.details(details);
        if self.prefix.inode {
            match meta {
                Some(meta) => write!(buf, "{} ", meta.inode).unwrap(),
                None => buf.push_str("? "),
            }
        }
        if self.prefix.blocks {
            if let Some(meta) = meta {
                crate::metadata::allocated(
                    buf,
                    meta.blocks,
                    self.prefix.human,
                    self.prefix.kibibytes,
                );
                buf.push(' ');
            } else {
                buf.push_str("? ");
            }
        }
    }

    /// Compact formats carry inode/allocation prefixes without selecting long
    /// output. Long listings write those fields themselves before the name.
    pub fn entry_width(&self, entry: &Entry, details: &[Details], buf: &mut String) -> usize {
        self.write_prefix(entry, details, buf);
        buf.len() + self.label_width(entry)
    }

    // Keep one SGR/OSC frame around the complete label while writing borrowed
    // components. Safe names with icons or classification need no label buffer.
    fn write_parts(
        &self,
        out: &mut impl Write,
        dir: &Path,
        link_prefix: Option<&[u8]>,
        entry: &Entry,
        parts: &[&str],
    ) -> io::Result<()> {
        if parts.iter().all(|part| part.is_empty()) {
            return Ok(());
        }
        if let Some(links) = &self.hyperlinks {
            links.open_with_prefix(out, dir, link_prefix, &entry.name)?;
        }
        let code = if self.color { self.code(entry) } else { "" };
        if !code.is_empty() {
            out.write_all(b"\x1b[")?;
            out.write_all(code.as_bytes())?;
            out.write_all(b"m")?;
        }
        for part in parts {
            out.write_all(part.as_bytes())?;
        }
        if !code.is_empty() {
            out.write_all(b"\x1b[0m")?;
        }
        if self.hyperlinks.is_some() {
            out.write_all(b"\x1b]8;;\x1b\\")?;
        }
        Ok(())
    }

    pub fn paint(&self, out: &mut impl Write, code: &str, text: &str) -> io::Result<()> {
        if self.color && !code.is_empty() {
            out.write_all(b"\x1b[")?;
            out.write_all(code.as_bytes())?;
            out.write_all(b"m")?;
            out.write_all(text.as_bytes())?;
            out.write_all(b"\x1b[0m")
        } else {
            out.write_all(text.as_bytes())
        }
    }
}

/// Directory-scoped styling with a pre-encoded OSC 8 URI prefix so large
/// listings do not re-parse and percent-encode `dir` on every entry.
pub struct DirStyle<'a> {
    style: &'a Style,
    dir: &'a Path,
    link_prefix: Option<Vec<u8>>,
}

impl DirStyle<'_> {
    pub fn write_name(&self, out: &mut impl Write, entry: &Entry) -> io::Result<()> {
        let name = filename(&entry.name, self.style.quote_controls);
        let (icon, space) = if self.style.icons == Icons::None {
            ("", "")
        } else {
            (self.style.icon(entry), " ")
        };
        self.style.write_parts(
            out,
            self.dir,
            self.link_prefix.as_deref(),
            entry,
            &[icon, space, &name, self.style.suffix(entry)],
        )
    }

    pub fn write_entry(
        &self,
        out: &mut impl Write,
        entry: &Entry,
        details: &[Details],
        prefix_buf: &mut String,
    ) -> io::Result<()> {
        self.style.write_prefix(entry, details, prefix_buf);
        if !prefix_buf.is_empty() {
            out.write_all(prefix_buf.as_bytes())?;
        }
        self.write_name(out, entry)
    }

    // Width calculation and wrapping always operate on plain text, before SGR
    // or OSC framing. Wrapping calls this separately for each label fragment.
    pub fn write_label(&self, out: &mut impl Write, entry: &Entry, text: &str) -> io::Result<()> {
        self.style
            .write_parts(out, self.dir, self.link_prefix.as_deref(), entry, &[text])
    }
}

struct Hyperlinks {
    prefix: Vec<u8>,
    root: Vec<u8>,
}

impl Hyperlinks {
    fn detect() -> Option<Self> {
        let root = env::current_dir().ok()?;
        let mut hostname = [0u8; 256];
        // SAFETY: gethostname writes at most the supplied buffer length. Reject
        // failures and missing terminators rather than emit a partial authority.
        if unsafe { libc::gethostname(hostname.as_mut_ptr().cast(), hostname.len()) } != 0 {
            return None;
        }
        let end = hostname.iter().position(|&b| b == 0)?;
        (end > 0).then(|| Self::new(&root, &hostname[..end]))
    }

    fn new(root: &Path, hostname: &[u8]) -> Self {
        let mut prefix = b"\x1b]8;;file://".to_vec();
        write_uri_bytes(&mut prefix, hostname, false).unwrap();
        let mut encoded_root = Vec::new();
        write_uri_bytes(&mut encoded_root, root.as_os_str().as_encoded_bytes(), true).unwrap();
        if !encoded_root.ends_with(b"/") {
            encoded_root.push(b'/');
        }
        Self {
            prefix,
            root: encoded_root,
        }
    }

    fn dir_prefix(&self, dir: &Path) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(self.prefix.len() + self.root.len() + dir.as_os_str().len() + 2);
        out.extend_from_slice(&self.prefix);
        out.extend_from_slice(if dir.is_absolute() { b"/" } else { &self.root });
        let mut separator = false;
        for component in dir.components() {
            let bytes = match component {
                Component::Normal(part) => part.as_encoded_bytes(),
                Component::ParentDir => b"..",
                Component::RootDir | Component::CurDir | Component::Prefix(_) => continue,
            };
            if separator {
                out.push(b'/');
            }
            write_uri_bytes(&mut out, bytes, false).unwrap();
            separator = true;
        }
        if separator {
            out.push(b'/');
        }
        out
    }

    fn open_with_prefix(
        &self,
        out: &mut impl Write,
        dir: &Path,
        dir_prefix: Option<&[u8]>,
        name: &OsStr,
    ) -> io::Result<()> {
        if let Some(prefix) = dir_prefix {
            let bytes = name.as_encoded_bytes();
            if !bytes.is_empty() && bytes != b"." && bytes != b".." && !bytes.contains(&b'/') {
                out.write_all(prefix)?;
                write_uri_bytes(out, bytes, false)?;
                return out.write_all(b"\x1b\\");
            }
        }
        self.open(out, dir, name)
    }

    // `dir` is empty for a file operand, whose name is then its whole path.
    fn open(&self, out: &mut impl Write, dir: &Path, name: &OsStr) -> io::Result<()> {
        let name = Path::new(name);
        let absolute = if dir.as_os_str().is_empty() {
            name.is_absolute()
        } else {
            dir.is_absolute()
        };
        out.write_all(&self.prefix)?;
        out.write_all(if absolute { b"/" } else { &self.root })?;
        // Preserve symlink and .. semantics; no canonicalization or per-entry
        // path/URL allocation. `.` components never change the target, so they
        // are dropped (listing `.` would otherwise link `/cwd/./name`).
        let mut separator = false;
        for component in dir.components().chain(name.components()) {
            let bytes = match component {
                Component::Normal(part) => part.as_encoded_bytes(),
                Component::ParentDir => b"..",
                Component::RootDir | Component::CurDir | Component::Prefix(_) => continue,
            };
            if separator {
                out.write_all(b"/")?;
            }
            write_uri_bytes(out, bytes, false)?;
            separator = true;
        }
        out.write_all(b"\x1b\\")
    }
}

fn write_uri_bytes(out: &mut impl Write, bytes: &[u8], path: bool) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut start = 0;
    for (index, &b) in bytes.iter().enumerate() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (path && b == b'/') {
            continue;
        }
        out.write_all(&bytes[start..index])?;
        out.write_all(&[b'%', HEX[usize::from(b >> 4)], HEX[usize::from(b & 15)]])?;
        start = index + 1;
    }
    out.write_all(&bytes[start..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use unicode_width::UnicodeWidthStr;

    // Independent allocating reference for the streamed URI writer.
    fn file_url(path: &Path) -> String {
        use std::fmt::Write;
        let mut url = String::from("file://test-host");
        for &b in path.as_os_str().as_encoded_bytes() {
            if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
                url.push(char::from(b));
            } else {
                write!(url, "%{b:02X}").unwrap();
            }
        }
        url
    }
    fn entry(name: &str, kind: Kind) -> Entry {
        Entry::new(name, kind)
    }

    fn label(style: &Style, entry: &Entry) -> String {
        let name = style.name(entry);
        if style.icons == Icons::None {
            name.into_owned()
        } else {
            format!("{} {name}", style.icon(entry))
        }
    }
    #[test]
    fn width_is_independent_of_colors_and_all_icons_are_one_cell() {
        for icons in [Icons::Portable, Icons::Nerd] {
            let style = Style {
                icons,
                color: true,
                ..Style::default()
            };
            for name in ["x", "x.png", "x.mp3", "x.zip", "x.rs", "x.json", "x.md"] {
                let entry = entry(name, Kind::File);
                assert_eq!(style.icon(&entry).width(), 1);
                assert_eq!(style.label_width(&entry), name.width() + 2);
                let mut out = Vec::new();
                style.write_name(&mut out, Path::new(""), &entry).unwrap();
                assert!(
                    String::from_utf8(out)
                        .unwrap()
                        .contains(&label(&style, &entry))
                );
            }
        }
    }
    #[test]
    fn streamed_names_keep_complete_widths_and_single_color_link_frames() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let names = [
            OsStr::new(""),
            OsStr::new("ordinary.rs"),
            OsStr::new("桃e\u{301}👩‍💻"),
            OsStr::new("\u{fe0f}\u{20e3}1\u{fe0f}\u{20e3}"),
            OsStr::new("لاא\u{200d}ל가\u{200d}"),
            OsStr::new("line\nslash\\"),
            OsStr::from_bytes(b"raw\xff\x1b"),
        ];
        for icons in [Icons::None, Icons::Portable, Icons::Nerd] {
            for classify in [false, true] {
                for color in [false, true] {
                    for hyperlink in [false, true] {
                        let mut style = Style {
                            icons,
                            classify,
                            color,
                            hyperlinks: hyperlink
                                .then(|| Hyperlinks::new(Path::new("/lsa fixtures"), b"test-host")),
                            ..Style::default()
                        };
                        // Empty codes omit SGR entirely, while the suffix rule
                        // still styles the complete icon/name/classifier label.
                        style.colors.read("di=:*.rs=38;5;123");
                        for kind in [
                            Kind::File,
                            Kind::Directory,
                            Kind::Link,
                            Kind::Pipe,
                            Kind::Socket,
                            Kind::BlockDevice,
                            Kind::CharDevice,
                            Kind::Unknown,
                        ] {
                            for name in names {
                                let mut entry = Entry::new(name, kind);
                                entry.set_executable(true);
                                let text = label(&style, &entry);
                                assert_eq!(style.label_width(&entry), text.width());
                                let mut expected = Vec::new();
                                if !text.is_empty() {
                                    if hyperlink {
                                        write!(
                                            expected,
                                            "\x1b]8;;{}\x1b\\",
                                            file_url(
                                                &PathBuf::from("/lsa fixtures").join(&entry.name)
                                            )
                                        )
                                        .unwrap();
                                    }
                                    style
                                        .paint(&mut expected, style.code(&entry), &text)
                                        .unwrap();
                                    if hyperlink {
                                        expected.extend_from_slice(b"\x1b]8;;\x1b\\");
                                    }
                                }
                                let mut actual = Vec::new();
                                style
                                    .write_name(&mut actual, Path::new(""), &entry)
                                    .unwrap();
                                assert_eq!(actual, expected);
                            }
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn colors_cannot_inject_terminal_commands_and_last_suffix_wins() {
        let mut style = Style {
            color: true,
            ..Style::default()
        };
        style
            .colors
            .read("di=31:*.rs=35:*.rs=38;5;123:ln=\x1b]bad:fi=0:bd=34:cd=35");
        assert_eq!(style.code(&entry("src", Kind::Directory)), "31");
        assert_eq!(style.code(&entry("a.rs", Kind::File)), "38;5;123");
        assert_eq!(style.code(&entry("a", Kind::Link)), "36");
        assert_eq!(style.code(&entry("a", Kind::File)), "0");
        assert_eq!(style.code(&entry("sda", Kind::BlockDevice)), "34");
        assert_eq!(style.code(&entry("null", Kind::CharDevice)), "35");
    }
    #[test]
    fn ordinary_files_keep_the_default_foreground() {
        let style = Style {
            color: true,
            ..Style::default()
        };
        for name in ["notes.txt", "README", "unknown.weird", "no-extension"] {
            assert_eq!(style.code(&entry(name, Kind::File)), "", "{name}");
        }
        // Recognized categories and kinds keep their palette colors.
        assert_eq!(style.code(&entry("a.png", Kind::File)), "35");
        assert_eq!(style.code(&entry("a.zip", Kind::File)), "31");
        assert_eq!(style.code(&entry("dir", Kind::Directory)), "1;34");
        let mut out = Vec::new();
        style
            .write_name(&mut out, Path::new(""), &entry("notes.txt", Kind::File))
            .unwrap();
        assert_eq!(out, b"notes.txt");
    }
    #[test]
    fn dangling_links_stand_out_and_honor_orphan_colors() {
        let mut broken = entry("gone", Kind::Link);
        broken.set_broken(true);
        let working = entry("here", Kind::Link);
        let mut style = Style {
            color: true,
            icons: Icons::Nerd,
            ..Style::default()
        };
        assert_eq!((style.code(&broken), style.code(&working)), ("31", "36"));
        assert_eq!(
            (style.target_code(&broken), style.target_code(&working)),
            ("31", "2")
        );
        assert_ne!(style.icon(&broken), style.icon(&working));
        style.icons = Icons::Portable;
        assert_ne!(style.icon(&broken), style.icon(&working));
        assert_eq!(style.icon(&broken).width(), 1);
        style.colors.read("or=1;31:mi=4:ln=35");
        assert_eq!(style.code(&broken), "1;31");
        assert_eq!(style.target_code(&broken), "4");
        assert_eq!(style.code(&working), "35");
    }
    #[test]
    fn large_palettes_are_indexed_case_insensitively_and_bounded() {
        let mut style = Style {
            color: true,
            ..Style::default()
        };
        // Generated palettes hold hundreds of rules; the former 128-rule cut
        // silently dropped these later ones.
        let mut rules: Vec<String> = (0..600)
            .map(|i| format!("*.ext{i}=38;5;{}", i % 256))
            .collect();
        rules.extend([
            "*.jpg=35".into(),
            "*.JPG=36".into(),
            "*.gz=31".into(),
            "*.tar.gz=32".into(),
            "*~=2".into(),
            format!("*.{}=33", "x".repeat(64)),
            "*=7".into(),
        ]);
        style.colors.read(&rules.join(":"));
        assert_eq!(style.code(&entry("a.ext599", Kind::File)), "38;5;87");
        assert_eq!(style.code(&entry("a.jpg", Kind::File)), "35");
        assert_eq!(style.code(&entry("a.JPG", Kind::File)), "36");
        // No exact match: ASCII case-insensitive, last matching rule wins.
        assert_eq!(style.code(&entry("a.Jpg", Kind::File)), "36");
        assert_eq!(style.code(&entry("A.EXT7", Kind::File)), "38;5;7");
        assert_eq!(style.code(&entry("a.tar.gz", Kind::File)), "32");
        assert_eq!(style.code(&entry("a.gz", Kind::File)), "31");
        assert_eq!(style.code(&entry("draft.txt~", Kind::File)), "2");
        // Keys longer than 64 bytes and empty suffixes are ignored.
        assert_eq!(
            style.code(&entry(&format!("a.{}", "x".repeat(64)), Kind::File)),
            ""
        );
        assert_eq!(style.code(&entry("notes.txt", Kind::File)), "");
        // Non-UTF-8 names never match suffix rules.
        use std::os::unix::ffi::OsStrExt;
        let raw = Entry::new(OsStr::from_bytes(b"\xff.jpg"), Kind::File);
        assert_eq!(style.code(&raw), "35");
        // The rule count is bounded; later rules past the cap are ignored.
        let mut capped = Style {
            color: true,
            ..Style::default()
        };
        let mut many: Vec<String> = (0..COLOR_RULES).map(|i| format!("*.n{i}=1")).collect();
        many.push("*.late=32".into());
        capped.colors.read(&many.join(":"));
        assert_eq!(capped.code(&entry("a.n4095", Kind::File)), "1");
        assert_eq!(capped.code(&entry("a.late", Kind::File)), "");
        // Lowercase-only palettes skip exact-map duplication while preserving
        // exact-over-folded precedence on mixed-case multi-dot names.
        let mut lower = Style {
            color: true,
            ..Style::default()
        };
        lower.colors.read("*.gz=31:*.tar.gz=32");
        assert!(lower.colors.exact.is_empty());
        assert_eq!(lower.code(&entry("a.tar.gz", Kind::File)), "32");
        assert_eq!(lower.code(&entry("a.TAR.gz", Kind::File)), "31");
        assert_eq!(lower.code(&entry("a.TAR.GZ", Kind::File)), "32");
        assert_eq!(lower.code(&entry("a.txt", Kind::File)), "");
    }
    #[test]
    fn hyperlink_percent_encodes_raw_bytes_without_resolving_targets() {
        use std::os::unix::ffi::OsStrExt;
        let links = Hyperlinks::new(Path::new("/a b"), b"host/name\x1b#?");
        for (path, expected) in [
            (&b"\xff\x1b#?"[..], "/a%20b/%FF%1B%23%3F"),
            (&b"/absolute/../link"[..], "/absolute/../link"),
            (&b"link/../file"[..], "/a%20b/link/../file"),
        ] {
            let mut out = Vec::new();
            links
                .open(&mut out, Path::new(""), std::ffi::OsStr::from_bytes(path))
                .unwrap();
            assert_eq!(
                out,
                format!("\x1b]8;;file://host%2Fname%1B%23%3F{expected}\x1b\\").as_bytes()
            );
        }
    }

    #[test]
    fn hyperlinks_drop_current_directory_components_only() {
        let links = Hyperlinks::new(Path::new("/cwd"), b"host");
        for (dir, name, expected) in [
            (".", "file", "/cwd/file"),
            ("./a/./b", "file", "/cwd/a/b/file"),
            ("", "./x/../y", "/cwd/x/../y"),
            ("", ".", "/cwd/"),
            ("/", "etc", "/etc"),
            ("", "/", "/"),
            ("sub/", "file", "/cwd/sub/file"),
            ("a//b", "c", "/cwd/a/b/c"),
        ] {
            let mut out = Vec::new();
            links
                .open(&mut out, Path::new(dir), OsStr::new(name))
                .unwrap();
            assert_eq!(
                out,
                format!("\x1b]8;;file://host{expected}\x1b\\").as_bytes(),
                "{dir:?} {name:?}"
            );
            if !dir.is_empty() {
                let prefix = links.dir_prefix(Path::new(dir));
                let mut fast = Vec::new();
                links
                    .open_with_prefix(&mut fast, Path::new(dir), Some(&prefix), OsStr::new(name))
                    .unwrap();
                assert_eq!(fast, out, "prefix mismatch for {dir:?} {name:?}");
            }
        }
    }

    #[test]
    fn hyperlink_streaming_matches_reference_for_every_byte() {
        use std::os::unix::ffi::OsStrExt;
        let links = Hyperlinks::new(Path::new("/"), b"test-host");
        let bytes: Vec<u8> = (1..=255).collect();
        let path = Path::new(std::ffi::OsStr::from_bytes(&bytes));
        let mut out = Vec::new();
        links
            .open(&mut out, Path::new(""), path.as_os_str())
            .unwrap();
        assert_eq!(
            out,
            format!("\x1b]8;;{}\x1b\\", file_url(&Path::new("/").join(path))).as_bytes()
        );
    }
}
