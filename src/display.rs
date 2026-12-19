use std::{borrow::Cow, ffi::OsStr, fmt::Write};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// True when `bytes` are printable ASCII requiring no escaping, which also
/// implies valid UTF-8 and display width equal to byte length.
#[inline]
pub fn is_plain_ascii(bytes: &[u8], question_marks: bool) -> bool {
    bytes
        .iter()
        .all(|&b| (0x20..0x7f).contains(&b) && (question_marks || b != b'\\'))
}

// UTF-8 remains readable; invalid bytes and terminal controls remain unambiguous.
pub fn escape(name: &OsStr) -> String {
    escaped(name).into_owned()
}

pub fn escaped(name: &OsStr) -> Cow<'_, str> {
    let bytes = name.as_encoded_bytes();
    if is_plain_ascii(bytes, false) {
        // SAFETY: every byte is in 0x20..0x7f, which is valid ASCII/UTF-8.
        return Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(bytes) });
    }
    if let Some(text) = name.to_str()
        && !text.chars().any(needs_escape)
    {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(name.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if needs_escape(c) => {
                    write!(out, "\\u{{{:x}}}", c as u32).unwrap();
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            write!(out, "\\x{b:02x}").unwrap();
        }
    }
    Cow::Owned(out)
}

/// `-q` keeps ordinary Unicode readable and replaces terminal controls and
/// invalid bytes with `?`. The default retains their unambiguous escapes.
pub fn filename(name: &OsStr, question_marks: bool) -> Cow<'_, str> {
    if !question_marks {
        return escaped(name);
    }
    let bytes = name.as_encoded_bytes();
    if is_plain_ascii(bytes, true) {
        // SAFETY: every byte is in 0x20..0x7f, which is valid ASCII/UTF-8.
        return Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(bytes) });
    }
    let unsafe_char = |c| c != '\\' && needs_escape(c);
    if let Some(text) = name.to_str()
        && !text.chars().any(unsafe_char)
    {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(name.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            out.push(if unsafe_char(c) { '?' } else { c });
        }
        for _ in chunk.invalid() {
            out.push('?');
        }
    }
    Cow::Owned(out)
}

/// Display width of `filename(name, question_marks)` without UTF-8 or Unicode
/// table lookups on the common printable-ASCII path.
#[inline]
pub fn filename_width(name: &OsStr, question_marks: bool) -> usize {
    let bytes = name.as_encoded_bytes();
    if is_plain_ascii(bytes, question_marks) {
        bytes.len()
    } else {
        filename(name, question_marks).width()
    }
}

/// Write `count` ASCII spaces without `core::fmt` padding overhead.
#[inline]
pub fn write_spaces(out: &mut impl std::io::Write, mut count: usize) -> std::io::Result<()> {
    const SPACES: [u8; 64] = [b' '; 64];
    while count > 0 {
        let chunk = count.min(SPACES.len());
        out.write_all(&SPACES[..chunk])?;
        count -= chunk;
    }
    Ok(())
}

fn needs_escape(c: char) -> bool {
    c == '\\'
        || c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

// Wrap rather than truncate, so every displayed name can be inspected inline.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for g in text.graphemes(true) {
        let w = g.width();
        if used + w > width && used > 0 {
            lines.push(String::new());
            used = 0;
        }
        lines.last_mut().unwrap().push_str(g);
        used += w;
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    #[test]
    fn safe_lossless_display() {
        assert_eq!(
            escape(OsStr::from_bytes(b"a\x1b[31m\n\\\xff")),
            "a\\u{1b}[31m\\n\\\\\\xff"
        );
        assert_eq!(escape(OsStr::new("桃👩‍💻")), "桃👩‍💻");
        assert_eq!(escape(OsStr::new("a\u{202e}b")), "a\\u{202e}b");
    }
    #[test]
    fn question_marks_never_pass_terminal_controls() {
        let name = OsStr::from_bytes(b"a\x1b[31m\n\\\xff");
        assert_eq!(filename(name, true), "a?[31m?\\?");
        assert_eq!(filename(name, false), escape(name));
        assert_eq!(filename(OsStr::new("桃\u{202e}b"), true), "桃?b");
    }
    #[test]
    fn wrap_preserves_graphemes_and_content() {
        let text = "桃e\u{301}👩‍💻.png";
        let lines = wrap(text, 4);
        assert_eq!(lines.concat(), text);
        assert!(lines.iter().all(|l| l.width() <= 4));
        assert!(lines.iter().any(|l| l.contains("👩‍💻")));
    }
}
