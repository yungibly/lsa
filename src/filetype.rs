use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Config,
    Document,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Classification {
    pub category: Category,
    pub preview: bool,
}

pub const ORDINARY: Classification = Classification {
    category: Category::File,
    preview: false,
};

// All recognized extensions are 1..=6 ASCII bytes; copy and fold on stack for
// constant-time dispatch with no per-entry heap allocation or linear scan.
fn folded_extension(path: &Path, buf: &mut [u8; 8]) -> Option<usize> {
    let ext = path.extension()?.as_encoded_bytes();
    if ext.is_empty() || ext.len() > buf.len() || !ext.is_ascii() {
        return None;
    }
    buf[..ext.len()].copy_from_slice(ext);
    buf[..ext.len()].make_ascii_lowercase();
    Some(ext.len())
}

fn is_system_preview(ext: &[u8]) -> bool {
    matches!(
        ext,
        b"heic"
            | b"heif"
            | b"avif"
            | b"tif"
            | b"tiff"
            | b"jxl"
            | b"psd"
            | b"dng"
            | b"cr2"
            | b"cr3"
            | b"nef"
            | b"nrw"
            | b"arw"
            | b"raf"
            | b"orf"
            | b"rw2"
            | b"pef"
            | b"srw"
    )
}

/// Sources macOS decodes with ImageIO, including JPEG for its reduced-
/// resolution decoding. Content is still checked before decoding.
pub fn system_decoder(path: &Path) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let mut buf = [0u8; 8];
    let Some(len) = folded_extension(path, &mut buf) else {
        return false;
    };
    let ext = &buf[..len];
    matches!(ext, b"jpg" | b"jpeg") || is_system_preview(ext)
}

/// How a file is previewed without a decoder in lsa: a thumbnail the desktop
/// already made on Linux, a system framework on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum External {
    Pdf,
    Video,
}

/// Files with such a preview. Kept apart from [`Classification::preview`] so
/// that videos and PDFs do not count as images when choosing the layout. Only
/// containers AVFoundation reads qualify on macOS.
#[allow(dead_code)]
pub fn external_preview(path: &Path) -> Option<External> {
    let mut buf = [0u8; 8];
    let len = folded_extension(path, &mut buf)?;
    match &buf[..len] {
        b"pdf" => Some(External::Pdf),
        b"mp4" | b"mov" | b"m4v" => Some(External::Video),
        b"mkv" | b"webm" | b"avi" | b"mpeg" | b"mpg" if !cfg!(target_os = "macos") => {
            Some(External::Video)
        }
        _ => None,
    }
}

/// One filename-only classification for styling and decoder eligibility. Unknown
/// extensions remain ordinary files; no content sniffing on the text path.
pub fn classify(path: &Path) -> Classification {
    let mut buf = [0u8; 8];
    if let Some(len) = folded_extension(path, &mut buf) {
        let ext = &buf[..len];
        return match ext {
            b"jpg" | b"jpeg" | b"png" | b"gif" | b"webp" | b"bmp" | b"svg" | b"ico" => {
                Classification {
                    category: Category::Image,
                    preview: true,
                }
            }
            e if is_system_preview(e) => Classification {
                category: Category::Image,
                preview: cfg!(target_os = "macos"),
            },
            b"raw" => Classification {
                category: Category::Image,
                preview: false,
            },
            b"mp4" | b"mov" | b"mkv" | b"webm" | b"avi" | b"m4v" | b"mpeg" | b"mpg" => {
                Classification {
                    category: Category::Video,
                    preview: false,
                }
            }
            b"mp3" | b"wav" | b"flac" | b"ogg" | b"m4a" | b"aac" | b"aiff" | b"opus" => {
                Classification {
                    category: Category::Audio,
                    preview: false,
                }
            }
            b"zip" | b"gz" | b"xz" | b"bz2" | b"zst" | b"tar" | b"7z" | b"rar" | b"dmg"
            | b"iso" | b"tgz" => Classification {
                category: Category::Archive,
                preview: false,
            },
            b"rs" | b"py" | b"js" | b"ts" | b"tsx" | b"jsx" | b"go" | b"c" | b"h" | b"cpp"
            | b"hpp" | b"swift" | b"rb" | b"java" | b"sh" | b"bash" | b"zsh" | b"html" | b"css"
            | b"sql" | b"lua" | b"kt" | b"svelte" | b"vue" => Classification {
                category: Category::Code,
                preview: false,
            },
            b"json" | b"toml" | b"yaml" | b"yml" | b"xml" | b"ini" | b"conf" | b"lock" => {
                Classification {
                    category: Category::Config,
                    preview: false,
                }
            }
            b"md" | b"txt" | b"pdf" | b"doc" | b"docx" | b"rtf" | b"csv" | b"xlsx" | b"log"
            | b"odt" | b"epub" => Classification {
                category: Category::Document,
                preview: false,
            },
            _ => ORDINARY,
        };
    }
    // Special extensionless names (`.gitignore` also has no Path::extension).
    let name = path.file_name().map_or(&[][..], |s| s.as_encoded_bytes());
    match name {
        b".gitignore" | b"Makefile" | b"Dockerfile" => Classification {
            category: Category::Config,
            preview: false,
        },
        b"LICENSE" | b"README" => Classification {
            category: Category::Document,
            preview: false,
        },
        _ => ORDINARY,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recognized_images_have_consistent_styles_even_without_a_decoder() {
        for extension in ["gif", "GIF", "JpEg", "webp", "png", "bmp", "SVG", "ico"] {
            let kind = classify(Path::new(&format!("photo.{extension}")));
            assert_eq!(kind.category, Category::Image);
            assert!(kind.preview);
        }
        // System formats preview through ImageIO on macOS only.
        for extension in ["HEIC", "avif", "jxl", "tiff", "psd", "CR3", "dng"] {
            let kind = classify(Path::new(&format!("photo.{extension}")));
            assert_eq!(kind.category, Category::Image);
            assert_eq!(kind.preview, cfg!(target_os = "macos"), "{extension}");
            assert_eq!(
                system_decoder(Path::new(&format!("a.{extension}"))),
                cfg!(target_os = "macos")
            );
        }
        // A generic .raw stays an image without a decoder everywhere.
        let raw = classify(Path::new("scan.raw"));
        assert!(raw.category == Category::Image && !raw.preview);
        assert_eq!(
            system_decoder(Path::new("a.JPG")),
            cfg!(target_os = "macos")
        );
        assert!(!system_decoder(Path::new("a.png")) && !system_decoder(Path::new("a.svg")));
        assert_eq!(
            classify(Path::new("unknown.new-format")).category,
            Category::File
        );
    }
    #[test]
    fn external_previews_are_not_image_candidates() {
        for (extension, kind, everywhere) in [
            ("pdf", External::Pdf, true),
            ("MP4", External::Video, true),
            ("mov", External::Video, true),
            ("m4v", External::Video, true),
            ("mkv", External::Video, false),
            ("webm", External::Video, false),
            ("avi", External::Video, false),
            ("mpeg", External::Video, false),
            ("mpg", External::Video, false),
        ] {
            let path = format!("file.{extension}");
            let path = Path::new(&path);
            let expected = (everywhere || !cfg!(target_os = "macos")).then_some(kind);
            assert_eq!(external_preview(path), expected, "{extension}");
            assert!(!classify(path).preview, "{extension}");
        }
        for name in ["a.png", "a.heic", "a.mp3", "a.txt", "pdf", ".pdf"] {
            assert_eq!(external_preview(Path::new(name)), None, "{name}");
        }
    }
}
