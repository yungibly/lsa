//! Bounded JPEG EXIF (IFD1) embedded thumbnail extraction.
//!
//! Reads at most 256 KiB of JPEG marker segments from an already-opened bounded
//! descriptor. Used on platforms without system reduced-resolution JPEG decoding
//! to preview camera/phone photos quickly and to handle JPEGs above `PIXEL_LIMIT`.
use image::metadata::Orientation;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
};

const HEADER_LIMIT: u64 = 256 * 1024;
const MAX_MARKERS: usize = 128;
const MAX_IFD_ENTRIES: usize = 128;
const MAX_THUMB_BYTES: usize = 131_072;

pub struct Thumbnail {
    pub bytes: Vec<u8>,
    pub orientation: Orientation,
    pub main_dims: Option<(u32, u32)>,
    pub thumb_dims: (u32, u32),
}

pub fn extract(file: &mut File, file_len: u64) -> Option<Thumbnail> {
    let limit = file_len.min(HEADER_LIMIT);
    if limit < 16 {
        return None;
    }
    let mut pos: u64 = 0;
    let mut soi = [0u8; 2];
    file.read_exact(&mut soi).ok()?;
    pos += 2;
    if soi != [0xff, 0xd8] {
        return None;
    }

    let mut exif_payload: Option<Vec<u8>> = None;
    let mut main_dims: Option<(u32, u32)> = None;

    for _ in 0..MAX_MARKERS {
        if pos >= limit {
            break;
        }
        let mut byte = [0u8; 1];
        // Find next 0xFF marker prefix.
        loop {
            if pos >= limit || file.read_exact(&mut byte).is_err() {
                break;
            }
            pos += 1;
            if byte[0] == 0xff {
                break;
            }
        }
        if byte[0] != 0xff || pos >= limit {
            break;
        }
        // Skip optional 0xFF fill bytes.
        let marker = loop {
            if pos >= limit || file.read_exact(&mut byte).is_err() {
                return None;
            }
            pos += 1;
            if byte[0] != 0xff {
                break byte[0];
            }
        };
        // SOS / EOI / stuffed zero ends header metadata.
        if matches!(marker, 0x00 | 0xd9 | 0xda) {
            break;
        }
        // Standalone markers carry no length field.
        if matches!(marker, 0x01 | 0xd0..=0xd8) {
            continue;
        }
        if pos + 2 > limit {
            break;
        }
        let mut len_bytes = [0u8; 2];
        file.read_exact(&mut len_bytes).ok()?;
        pos += 2;
        let seg_len = u16::from_be_bytes(len_bytes) as u64;
        if seg_len < 2 {
            break;
        }
        let payload_len = seg_len - 2;
        if pos + payload_len > limit {
            break;
        }
        if marker == 0xe1
            && exif_payload.is_none()
            && (6..=MAX_THUMB_BYTES as u64).contains(&payload_len)
        {
            let mut buf = vec![0u8; payload_len as usize];
            file.read_exact(&mut buf).ok()?;
            pos += payload_len;
            if buf.starts_with(b"Exif\0\0") {
                exif_payload = Some(buf);
            }
        } else if matches!(marker, 0xc0..=0xc2) && main_dims.is_none() && payload_len >= 5 {
            let mut sof = [0u8; 5];
            file.read_exact(&mut sof).ok()?;
            let h = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let w = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            if w > 0 && h > 0 {
                main_dims = Some((w, h));
            }
            let skip = payload_len - 5;
            if skip > 0 {
                file.seek(SeekFrom::Current(skip as i64)).ok()?;
            }
            pos += payload_len;
        } else {
            file.seek(SeekFrom::Current(payload_len as i64)).ok()?;
            pos += payload_len;
        }
        if exif_payload.is_some() && main_dims.is_some() {
            break;
        }
    }

    let payload = exif_payload?;
    let tiff = payload.get(6..)?;
    parse_tiff_thumbnail(tiff, main_dims)
}

#[derive(Clone, Copy)]
struct Endian(bool); // true = little-endian ("II"), false = big-endian ("MM")

impl Endian {
    fn u16(self, data: &[u8], off: usize) -> Option<u16> {
        let bytes: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
        Some(if self.0 {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn u32(self, data: &[u8], off: usize) -> Option<u32> {
        let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(if self.0 {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }
}

fn parse_tiff_thumbnail(tiff: &[u8], main_dims: Option<(u32, u32)>) -> Option<Thumbnail> {
    let endian = match tiff.get(..2)? {
        b"II" => Endian(true),
        b"MM" => Endian(false),
        _ => return None,
    };
    if endian.u16(tiff, 2)? != 42 {
        return None;
    }
    let ifd0_off = endian.u32(tiff, 4)? as usize;
    let ifd0_count = (endian.u16(tiff, ifd0_off)? as usize).min(MAX_IFD_ENTRIES);
    let mut ifd0_orientation = None;
    for i in 0..ifd0_count {
        let entry = ifd0_off.checked_add(2)?.checked_add(i * 12)?;
        let tag = endian.u16(tiff, entry)?;
        if tag == 0x0112 {
            let kind = endian.u16(tiff, entry + 2)?;
            let count = endian.u32(tiff, entry + 4)?;
            if kind == 3 && count == 1 {
                let value = endian.u16(tiff, entry + 8)?;
                if let Some(o) = Orientation::from_exif(value as u8) {
                    ifd0_orientation = Some(o);
                }
            }
        }
    }
    let real_ifd0_count = endian.u16(tiff, ifd0_off)? as usize;
    let next_ptr = ifd0_off
        .checked_add(2)?
        .checked_add(real_ifd0_count.checked_mul(12)?)?;
    let ifd1_off = endian.u32(tiff, next_ptr)? as usize;
    if ifd1_off == 0 || ifd1_off == ifd0_off {
        return None;
    }

    let ifd1_count = (endian.u16(tiff, ifd1_off)? as usize).min(MAX_IFD_ENTRIES);
    let mut compression = None;
    let mut thumb_off = None;
    let mut thumb_len = None;
    let mut ifd1_orientation = None;
    for i in 0..ifd1_count {
        let entry = ifd1_off.checked_add(2)?.checked_add(i * 12)?;
        let tag = endian.u16(tiff, entry)?;
        let kind = endian.u16(tiff, entry + 2)?;
        let count = endian.u32(tiff, entry + 4)?;
        if count != 1 {
            continue;
        }
        match (tag, kind) {
            (0x0103, 3) => compression = Some(endian.u16(tiff, entry + 8)?),
            (0x0201, 4) => thumb_off = Some(endian.u32(tiff, entry + 8)? as usize),
            (0x0201, 3) => thumb_off = Some(endian.u16(tiff, entry + 8)? as usize),
            (0x0202, 4) => thumb_len = Some(endian.u32(tiff, entry + 8)? as usize),
            (0x0202, 3) => thumb_len = Some(endian.u16(tiff, entry + 8)? as usize),
            (0x0112, 3) => {
                let value = endian.u16(tiff, entry + 8)?;
                if let Some(o) = Orientation::from_exif(value as u8) {
                    ifd1_orientation = Some(o);
                }
            }
            _ => {}
        }
    }
    if compression != Some(6) {
        return None;
    }
    let off = thumb_off?;
    let len = thumb_len?;
    if !(64..=MAX_THUMB_BYTES).contains(&len) {
        return None;
    }
    let bytes = tiff.get(off..off.checked_add(len)?)?;
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let thumb_dims = jpeg_sof_dimensions(bytes)?;
    if thumb_dims.0 < 16 || thumb_dims.1 < 16 {
        return None;
    }
    let orientation = ifd1_orientation
        .or(ifd0_orientation)
        .unwrap_or(Orientation::NoTransforms);
    Some(Thumbnail {
        bytes: bytes.to_vec(),
        orientation,
        main_dims,
        thumb_dims,
    })
}

fn jpeg_sof_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2) != Some(&[0xff, 0xd8][..]) {
        return None;
    }
    let mut i = 2;
    for _ in 0..MAX_MARKERS {
        while i < bytes.len() && bytes[i] != 0xff {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xff {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        if matches!(marker, 0x00 | 0xd9 | 0xda) {
            break;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd8) {
            continue;
        }
        let len = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]) as usize;
        if len < 2 || i + len > bytes.len() {
            break;
        }
        if matches!(marker, 0xc0..=0xc2) && len >= 7 {
            let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
            let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += len;
    }
    None
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat};
    use std::{
        io::Cursor,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn write_temp(bytes: &[u8]) -> (File, u64, PathBuf) {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/exif-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, bytes).unwrap();
        (File::open(&path).unwrap(), bytes.len() as u64, path)
    }

    pub(crate) fn build_jpeg_with_exif_thumb(
        main_w: u16,
        main_h: u16,
        thumb_jpeg: &[u8],
        orientation: u16,
        big_endian: bool,
    ) -> Vec<u8> {
        let put16 = |buf: &mut Vec<u8>, v: u16| {
            buf.extend_from_slice(&if big_endian {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            });
        };
        let put32 = |buf: &mut Vec<u8>, v: u32| {
            buf.extend_from_slice(&if big_endian {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            });
        };
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if big_endian { b"MM" } else { b"II" });
        put16(&mut tiff, 42);
        put32(&mut tiff, 8); // IFD0 offset
        // IFD0: 1 entry (Orientation) + next IFD1 offset.
        let ifd1_off: u32 = 8 + 2 + 12 + 4;
        put16(&mut tiff, 1);
        put16(&mut tiff, 0x0112);
        put16(&mut tiff, 3);
        put32(&mut tiff, 1);
        put16(&mut tiff, orientation);
        put16(&mut tiff, 0);
        put32(&mut tiff, ifd1_off);
        // IFD1: 3 entries (Compression=6, JPEGInterchangeFormat, Length) + next=0.
        let thumb_off: u32 = ifd1_off + 2 + 3 * 12 + 4;
        put16(&mut tiff, 3);
        put16(&mut tiff, 0x0103);
        put16(&mut tiff, 3);
        put32(&mut tiff, 1);
        put16(&mut tiff, 6);
        put16(&mut tiff, 0);
        put16(&mut tiff, 0x0201);
        put16(&mut tiff, 4);
        put32(&mut tiff, 1);
        put32(&mut tiff, thumb_off);
        put16(&mut tiff, 0x0202);
        put16(&mut tiff, 4);
        put32(&mut tiff, 1);
        put32(&mut tiff, thumb_jpeg.len() as u32);
        put32(&mut tiff, 0);
        assert_eq!(tiff.len() as u32, thumb_off);
        tiff.extend_from_slice(thumb_jpeg);

        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);

        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
        jpeg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&app1);
        // Minimal SOF0 header carrying main_w x main_h.
        jpeg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 8]);
        jpeg.extend_from_slice(&main_h.to_be_bytes());
        jpeg.extend_from_slice(&main_w.to_be_bytes());
        jpeg.extend_from_slice(&[1, 1, 0x11, 0]);
        jpeg.extend_from_slice(&[0xff, 0xd9]);
        jpeg
    }

    #[test]
    fn extracts_little_and_big_endian_exif_thumbnails() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            160,
            120,
            image::Rgb([220, 40, 30]),
        ));
        let mut thumb_bytes = Cursor::new(Vec::new());
        img.write_to(&mut thumb_bytes, ImageFormat::Jpeg).unwrap();
        for big_endian in [false, true] {
            let jpeg = build_jpeg_with_exif_thumb(6000, 4500, thumb_bytes.get_ref(), 6, big_endian);
            let (mut file, len, path) = write_temp(&jpeg);
            let extracted = extract(&mut file, len).unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(extracted.main_dims, Some((6000, 4500)));
            assert_eq!(extracted.thumb_dims, (160, 120));
            assert_eq!(extracted.orientation, Orientation::Rotate90);
            assert_eq!(extracted.bytes, *thumb_bytes.get_ref());
        }
    }

    #[test]
    fn malformed_exif_returns_none_cleanly() {
        for data in [
            &b""[..],
            &b"\x89PNG\r\n\x1a\n"[..],
            &b"\xff\xd8\xff\xe1\x00\x10Exif\0\0II\x2a\0\xff\xff\xff\xff"[..],
            &b"\xff\xd8\xff\xe1\x00\x02\xff\xd9"[..],
        ] {
            let (mut file, len, path) = write_temp(data);
            assert!(extract(&mut file, len).is_none());
            std::fs::remove_file(path).unwrap();
        }
    }
}
