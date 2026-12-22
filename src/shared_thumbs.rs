//! Previews of videos and PDFs that the desktop's file manager already made,
//! looked up as the freedesktop Thumbnail Managing Standard describes. lsa
//! only reads them: it never creates, refreshes or removes a thumbnail.
//!
//! Call [`find`] for a path `filetype::external_preview` accepts, with the
//! metadata of the opened source, and decode the PNG it returns with the same
//! limits as any other image.
use std::{
    env,
    fmt::Write,
    fs::{self, File, OpenOptions},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::OnceLock,
};

const SIZES: [(u32, &str); 4] = [
    (128, "normal"),
    (256, "large"),
    (512, "x-large"),
    (1024, "xx-large"),
];
/// Twice the uncompressed pixels of the largest standard size.
const FILE_LIMIT: u64 = 8 * 1024 * 1024;
const CHUNK_LIMIT: usize = 64;
/// More than the longest valid `Thumb::URI`: a fully escaped 4 KiB path.
const TEXT_LIMIT: u32 = 16 * 1024;

/// An up-to-date thumbnail of `path`, positioned at the start of its PNG data.
/// `source` must describe the file being previewed (a symlink's target).
pub fn find(path: &Path, source: &fs::Metadata, width: u32, height: u32) -> Option<File> {
    find_in(root()?, path, source.mtime(), width.max(height))
}

/// Whether this user has any desktop thumbnails.
pub fn available() -> bool {
    root().is_some()
}

fn root() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let absolute = |name| {
            env::var_os(name)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        let cache =
            absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?;
        Some(cache.join("thumbnails")).filter(|root| root.is_dir())
    })
    .as_deref()
}

fn find_in(root: &Path, path: &Path, mtime: i64, pixels: u32) -> Option<File> {
    // Collecting components drops `.` and repeated slashes. A `..` stays, since
    // removing it could name another file; the canonical path covers that case.
    let listed: PathBuf = std::path::absolute(path).ok()?.components().collect();
    lookup(root, &listed, mtime, pixels).or_else(|| {
        let real = fs::canonicalize(path).ok()?;
        if real == listed {
            return None;
        }
        lookup(root, &real, mtime, pixels)
    })
}

fn lookup(root: &Path, path: &Path, mtime: i64, pixels: u32) -> Option<File> {
    let uri = file_uri(path);
    let mut name = String::with_capacity(36);
    for byte in md5(uri.as_bytes()) {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".png");
    // The smallest size that needs no enlarging, or else the largest there is.
    let (small, enough) = SIZES.split_at(SIZES.partition_point(|(size, _)| *size < pixels));
    enough
        .iter()
        .chain(small.iter().rev())
        .find_map(|(_, size)| open(&root.join(size).join(&name), &uri, mtime))
}

/// The same bytes as GLib's `g_filename_to_uri`: file names are hashes of this
/// exact spelling. Compared with GLib 2.80 for every byte value.
fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"!$&'()*+,-./:=@_~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

fn open(path: &Path, uri: &str, mtime: i64) -> Option<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    // Positioned reads leave the descriptor at the start for the decoder.
    (meta.is_file() && meta.len() <= FILE_LIMIT && describes(&file, uri, mtime)?).then_some(file)
}

/// Whether the PNG says it was made from `uri` as last modified at `mtime`.
fn describes(png: &File, uri: &str, mtime: i64) -> Option<bool> {
    let mut signature = [0; 8];
    png.read_exact_at(&mut signature, 0).ok()?;
    if signature != *b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut offset = signature.len() as u64;
    let mut current = false;
    let mut text = Vec::new();
    for _ in 0..CHUNK_LIMIT {
        let mut length = [0; 4];
        let mut kind = [0; 4];
        png.read_exact_at(&mut length, offset).ok()?;
        png.read_exact_at(&mut kind, offset + 4).ok()?;
        let length = u32::from_be_bytes(length);
        match &kind {
            b"IDAT" => return Some(current),
            b"tEXt" => {
                text.resize(length.min(TEXT_LIMIT) as usize, 0);
                png.read_exact_at(&mut text, offset + 8).ok()?;
                let split = text.iter().position(|byte| *byte == 0)?;
                let value = &text[split + 1..];
                match &text[..split] {
                    b"Thumb::URI" if value != uri.as_bytes() => return None,
                    b"Thumb::MTime" => {
                        let made: i64 = std::str::from_utf8(value).ok()?.parse().ok()?;
                        if made != mtime {
                            return None;
                        }
                        current = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        offset += u64::from(length) + 12;
    }
    None
}

/// RFC 1321, only because the standard names thumbnails with it.
fn md5(message: &[u8]) -> [u8; 16] {
    const SHIFTS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let mut padded = message.to_vec();
    padded.push(0x80);
    padded.resize((message.len() + 9).next_multiple_of(64) - 8, 0);
    padded.extend((message.len() as u64 * 8).to_le_bytes());
    let mut state = [0x6745_2301_u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in padded.as_chunks::<64>().0 {
        let words = block.as_chunks::<4>().0;
        let [mut a, mut b, mut c, mut d] = state;
        for step in 0..64 {
            let (mixed, word) = match step / 16 {
                0 => ((b & c) | (!b & d), step),
                1 => ((b & d) | (c & !d), 5 * step + 1),
                2 => (b ^ c ^ d, 3 * step + 5),
                _ => (c ^ (b | !d), 7 * step),
            };
            // The RFC defines its constants as these sines.
            let sine = ((step as f64 + 1.0).sin().abs() * 4_294_967_296.0) as u32;
            let sum = a
                .wrapping_add(mixed)
                .wrapping_add(u32::from_le_bytes(words[word % 16]))
                .wrapping_add(sine);
            let turned = sum.rotate_left(SHIFTS[step / 16][step % 4]);
            (a, b, c, d) = (d, b.wrapping_add(turned), b, c);
        }
        for (total, part) in state.iter_mut().zip([a, b, c, d]) {
            *total = total.wrapping_add(part);
        }
    }
    let mut digest = [0; 16];
    for (out, word) in digest.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *out = word.to_le_bytes();
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsStr,
        io::{Cursor, Read},
        os::unix::fs::symlink,
        sync::atomic::{AtomicUsize, Ordering},
    };

    const MTIME: i64 = 1_700_000_000;

    fn scratch() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "target/shared-thumbs-tests/{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    fn png(side: u32, text: &[(&str, &str)]) -> Vec<u8> {
        let mut data = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(side, side, image::Rgba([200, 30, 30, 255]))
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        let mut bytes = data.into_inner();
        // The signature and IHDR take 33 bytes; other chunks follow.
        let rest = bytes.split_off(33);
        for (key, value) in text {
            let body = [b"tEXt", key.as_bytes(), b"\0", value.as_bytes()].concat();
            bytes.extend((body.len() as u32 - 4).to_be_bytes());
            bytes.extend(&body);
            bytes.extend(crc32fast::hash(&body).to_be_bytes());
        }
        bytes.extend(rest);
        bytes
    }

    fn thumbnail_path(root: &Path, size: &str, path: &Path) -> PathBuf {
        let name: String = md5(file_uri(path).as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        root.join(size).join(name + ".png")
    }

    fn store(root: &Path, size: &str, path: &Path, bytes: &[u8]) {
        let thumbnail = thumbnail_path(root, size, path);
        fs::create_dir_all(thumbnail.parent().unwrap()).unwrap();
        fs::write(thumbnail, bytes).unwrap();
    }

    fn side(file: Option<File>) -> Option<u32> {
        let mut bytes = Vec::new();
        file?.read_to_end(&mut bytes).unwrap();
        Some(image::load_from_memory(&bytes).unwrap().width())
    }

    #[test]
    fn md5_matches_the_rfc_1321_vectors() {
        let digits = "1234567890".repeat(8);
        for (message, digest) in [
            ("", 0xd41d8cd98f00b204e9800998ecf8427e_u128),
            ("a", 0x0cc175b9c0f1b6a831c399e269772661),
            ("abc", 0x900150983cd24fb0d6963f7d28e17f72),
            ("message digest", 0xf96b697d7cb7938d525a2f31aaf161d0),
            (
                "abcdefghijklmnopqrstuvwxyz",
                0xc3fcd3d76192e4007dfb496cca67e13b,
            ),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                0xd174ab98d277d9f5a5611c2c9f419d9f,
            ),
            (&digits, 0x57edf4a22be3c955ac49da2e2107b67a),
        ] {
            assert_eq!(md5(message.as_bytes()), digest.to_be_bytes(), "{message}");
        }
    }

    #[test]
    fn uris_escape_exactly_what_glib_does() {
        let bytes: Vec<u8> = (0x20..=0x80).chain([0x01, 0x1f, 0xc3, 0xff]).collect();
        let mut path = b"/dir/".to_vec();
        path.extend(bytes);
        // Printed by g_filename_to_uri from GLib 2.80 for the same bytes.
        let expected = "file:///dir/%20!%22%23$%25&'()*+,-./0123456789:%3B%3C=%3E%3F\
            @ABCDEFGHIJKLMNOPQRSTUVWXYZ%5B%5C%5D%5E_%60abcdefghijklmnopqrstuvwxyz\
            %7B%7C%7D~%7F%80%01%1F%C3%FF";
        assert_eq!(file_uri(Path::new(OsStr::from_bytes(&path))), expected);
    }

    #[test]
    fn the_smallest_sufficient_size_wins_and_the_largest_is_the_fallback() {
        let root = scratch();
        let clip = Path::new("/videos/a clip.mp4");
        let find = |pixels| side(find_in(&root, clip, MTIME, pixels));
        let mtime = MTIME.to_string();
        let uri = file_uri(clip);
        let text = [("Thumb::URI", uri.as_str()), ("Thumb::MTime", &mtime)];
        assert_eq!(find(128), None);
        store(&root, "normal", clip, &png(12, &text));
        store(&root, "large", clip, &png(25, &text));
        assert_eq!((find(100), find(128)), (Some(12), Some(12)));
        assert_eq!((find(129), find(320)), (Some(25), Some(25)));
        store(&root, "xx-large", clip, &png(99, &text));
        assert_eq!((find(256), find(257)), (Some(25), Some(99)));
        // A stale copy of the preferred size does not hide a usable one.
        store(&root, "normal", clip, &png(12, &[("Thumb::MTime", "5")]));
        assert_eq!(find(100), Some(25));
        // Redundant components do not change the file being asked about.
        let messy = Path::new("//videos/.//./a clip.mp4");
        assert_eq!(side(find_in(&root, messy, MTIME, 200)), Some(25));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn links_match_their_own_path_and_then_the_canonical_one() {
        let root = scratch();
        let (target, link) = (root.join("clip.mp4"), root.join("link.mp4"));
        fs::write(&target, "video").unwrap();
        symlink("clip.mp4", &link).unwrap();
        let mtime = MTIME.to_string();
        let text = [("Thumb::MTime", mtime.as_str())];
        let find = |path: &Path| side(find_in(&root, path, MTIME, 128));
        store(&root, "normal", &target, &png(12, &text));
        assert_eq!(find(&link), Some(12));
        fs::create_dir(root.join("dir")).unwrap();
        assert_eq!(find(&root.join("dir/../clip.mp4")), Some(12));
        store(&root, "normal", &link, &png(25, &text));
        assert_eq!((find(&link), find(&target)), (Some(25), Some(12)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stale_foreign_and_malformed_thumbnails_are_refused() {
        let root = scratch();
        let clip = Path::new("/videos/clip.mp4");
        let find = || find_in(&root, clip, MTIME, 128);
        let mtime = MTIME.to_string();
        let current = ("Thumb::MTime", mtime.as_str());
        let good = png(12, &[current, ("Thumb::URI", "file:///videos/clip.mp4")]);
        for (reason, bytes) in [
            ("no MTime", png(12, &[])),
            ("older", png(12, &[("Thumb::MTime", "1699999999")])),
            ("not a number", png(12, &[("Thumb::MTime", "1700000000.5")])),
            (
                "another file",
                png(12, &[current, ("Thumb::URI", "file:///videos/other.mp4")]),
            ),
            (
                "oversized URI",
                png(12, &[current, ("Thumb::URI", &"x".repeat(100_000))]),
            ),
            ("too many chunks", png(12, &[current; CHUNK_LIMIT])),
            ("not a PNG", b"\xff\xd8\xff\xe0 JPEG".repeat(9)),
            ("empty", Vec::new()),
            ("truncated", good[..60].to_vec()),
            (
                "too large",
                [&good[..], &vec![0; FILE_LIMIT as usize]].concat(),
            ),
        ] {
            store(&root, "normal", clip, &bytes);
            assert!(find().is_none(), "{reason}");
        }
        store(&root, "normal", clip, &good);
        assert!(find().is_some());

        // Neither a symlink nor a FIFO at the thumbnail's path is followed.
        let path = thumbnail_path(&root, "normal", clip);
        fs::rename(&path, root.join("elsewhere.png")).unwrap();
        symlink(root.join("elsewhere.png"), &path).unwrap();
        assert!(find().is_none());
        fs::remove_file(&path).unwrap();
        let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(find().is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
