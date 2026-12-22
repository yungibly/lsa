//! macOS stills for files that are not images: a PDF's first page, drawn by
//! CoreGraphics, and an early frame of a video, decoded by AVFoundation.
//!
//! The frameworks load with dlopen on first use, for the reason imageio.rs
//! gives. Prototypes, struct layouts and constants were checked against the
//! bindings objc2 0.3.2 generates from the SDK headers.
//!
//! Call [`pdf`] or [`video`] with the source preview.rs opened, holding
//! `imageio::QuietStderr` because both frameworks print diagnostics, and
//! composite the result with `canvas_premultiplied`, as for ImageIO. Videos
//! have no size limit: AVFoundation reads the index and the samples it needs.
use crate::imageio::{self, Owned, Rect, Ref, constant, dictionary, function, open};
use image::RgbaImage;
use std::{
    ffi::{CStr, c_char, c_void},
    fs::{self, File},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt},
    },
    path::Path,
    ptr,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const PDF_LIMIT: u64 = crate::preview::SYSTEM_INPUT_LIMIT;
const DEADLINE: Duration = Duration::from_secs(3);

/// The first page of a PDF, fitted to `width`×`height` over white.
pub fn pdf(file: &File, width: u32, height: u32) -> Result<RgbaImage, &'static str> {
    let len = file.metadata().map_err(|_| "cannot inspect source")?.len();
    if len > PDF_LIMIT {
        return Err("PDF exceeds the input limit");
    }
    let file = file.try_clone().map_err(|_| "cannot share source")?;
    within(DEADLINE, &STALLED, move || page(&file, len, width, height))
}

/// An upright frame from about one second into a video, or its first frame,
/// fitted to `width`×`height`. `file` must be the opened source at `path`.
pub fn video(path: &Path, file: &File, width: u32, height: u32) -> Result<RgbaImage, &'static str> {
    let source = file.metadata().map_err(|_| "cannot inspect source")?;
    // Only the containers named for this preview reach AVFoundation, whatever
    // the extension says: a playlist, for one, could make it use the network.
    let mut head = [0; 8];
    file.read_exact_at(&mut head, 0)
        .map_err(|_| "video is too short")?;
    if !matches!(
        &head[4..],
        b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip" | b"pnot"
    ) {
        return Err("not a QuickTime or MPEG-4 file");
    }
    // AVFoundation opens the path itself. Check that it still names the source,
    // so that a FIFO or device cannot have taken its place.
    let path = std::path::absolute(path).map_err(|_| "no absolute path")?;
    let named = fs::metadata(&path).map_err(|_| "source is gone")?;
    if (named.dev(), named.ino()) != (source.dev(), source.ino()) {
        return Err("source was replaced");
    }
    within(DEADLINE, &STALLED, move || frame(&path, width, height))
}

static STALLED: AtomicBool = AtomicBool::new(false);

/// Runs `work` on its own thread and stops waiting after `limit`. Neither
/// framework can be interrupted, so a stuck thread lasts until lsa exits; after
/// the first, later calls fail at once and a listing is held up only once.
fn within(
    limit: Duration,
    stalled: &AtomicBool,
    work: impl FnOnce() -> Result<RgbaImage, &'static str> + Send + 'static,
) -> Result<RgbaImage, &'static str> {
    if stalled.load(Ordering::Relaxed) {
        return Err("an earlier preview stalled");
    }
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || sender.send(work()))
        .map_err(|_| "no preview thread")?;
    let start = Instant::now();
    loop {
        // Wake up now and then in case the listing itself runs out of time.
        let left = limit.saturating_sub(start.elapsed());
        match receiver.recv_timeout(left.min(Duration::from_millis(20))) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("preview failed"),
            Err(mpsc::RecvTimeoutError::Timeout) if crate::preview::expired() => {
                return Err("out of time");
            }
            Err(mpsc::RecvTimeoutError::Timeout) if start.elapsed() >= limit => {
                stalled.store(true, Ordering::Relaxed);
                return Err("preview stalled");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Transform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

struct Pdf {
    create_with_provider: unsafe extern "C" fn(Ref) -> Ref,
    is_unlocked: unsafe extern "C" fn(Ref) -> bool,
    unlock_with_password: unsafe extern "C" fn(Ref, *const c_char) -> bool,
    get_page: unsafe extern "C" fn(Ref, usize) -> Ref,
    get_box_rect: unsafe extern "C" fn(Ref, i32) -> Rect,
    get_rotation_angle: unsafe extern "C" fn(Ref) -> i32,
    concat_ctm: unsafe extern "C" fn(Ref, Transform),
    draw_page: unsafe extern "C" fn(Ref, Ref),
}

const CROP_BOX: i32 = 1; // kCGPDFCropBox, which defaults to the media box

fn pdf_api() -> Option<&'static Pdf> {
    static API: OnceLock<Option<Pdf>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let cg = open(c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics")?;
        Some(Pdf {
            create_with_provider: function(cg, c"CGPDFDocumentCreateWithProvider")?,
            is_unlocked: function(cg, c"CGPDFDocumentIsUnlocked")?,
            unlock_with_password: function(cg, c"CGPDFDocumentUnlockWithPassword")?,
            get_page: function(cg, c"CGPDFDocumentGetPage")?,
            get_box_rect: function(cg, c"CGPDFPageGetBoxRect")?,
            get_rotation_angle: function(cg, c"CGPDFPageGetRotationAngle")?,
            concat_ctm: function(cg, c"CGContextConcatCTM")?,
            draw_page: function(cg, c"CGContextDrawPDFPage")?,
        })
    })
    .as_ref()
}

fn page(file: &File, len: u64, width: u32, height: u32) -> Result<RgbaImage, &'static str> {
    let api = imageio::api().ok_or("CoreGraphics unavailable")?;
    let pdf = pdf_api().ok_or("CoreGraphics has no PDF support")?;
    unsafe {
        let provider = imageio::provider(api, file, len)?;
        let document = Owned::new(api, (pdf.create_with_provider)(provider.0), "not a PDF")?;
        // Documents that only restrict printing or copying have an empty
        // password.
        if !(pdf.is_unlocked)(document.0) && !(pdf.unlock_with_password)(document.0, c"".as_ptr()) {
            return Err("PDF needs a password");
        }
        // Borrowed from the document. Pages count from 1.
        let page = (pdf.get_page)(document.0, 1);
        if page.is_null() {
            return Err("PDF has no first page");
        }
        let area = (pdf.get_box_rect)(page, CROP_BOX);
        let turns = ((pdf.get_rotation_angle)(page) / 90).rem_euclid(4);
        if ![area.x, area.y, area.width, area.height]
            .iter()
            .all(|value| value.is_finite())
            || area.width <= 0.0
            || area.height <= 0.0
        {
            return Err("PDF page has no area");
        }
        let mut shown = (area.width.ceil() as u64, area.height.ceil() as u64);
        if turns % 2 == 1 {
            shown = (shown.1, shown.0);
        }
        let size = imageio::fit(shown, width, height);
        imageio::bitmap(api, size, 0xff, |context| {
            (pdf.concat_ctm)(context, upright(area, turns, size));
            (pdf.draw_page)(context, page);
        })
    }
}

/// Maps a page's `area`, turned clockwise by quarter `turns`, onto a bitmap of
/// `size`. CGPDFPageGetDrawingTransform would not enlarge a small page. Both
/// coordinate systems have their origin at the bottom left.
fn upright(area: Rect, turns: i32, size: (u32, u32)) -> Transform {
    let (width, height) = (f64::from(size.0), f64::from(size.1));
    let (left, bottom) = (area.x / area.width, area.y / area.height);
    let (right, top) = (left + 1.0, bottom + 1.0);
    let straight = |x: f64, y: f64, tx: f64, ty: f64| Transform {
        a: x * width / area.width,
        b: 0.0,
        c: 0.0,
        d: y * height / area.height,
        tx: tx * width,
        ty: ty * height,
    };
    let sideways = |x: f64, y: f64, tx: f64, ty: f64| Transform {
        a: 0.0,
        b: y * height / area.width,
        c: x * width / area.height,
        d: 0.0,
        tx: tx * width,
        ty: ty * height,
    };
    match turns {
        0 => straight(1.0, 1.0, -left, -bottom),
        1 => sideways(1.0, -1.0, -bottom, right),
        2 => straight(-1.0, -1.0, right, top),
        _ => sideways(-1.0, 1.0, top, -left),
    }
}

/// CMTime, which its header packs to 4-byte alignment.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Time {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

impl Time {
    // kCMTimeFlags_Valid and kCMTimeFlags_PositiveInfinity.
    const ANY: Self = Self {
        value: 0,
        timescale: 0,
        flags: 1 | 4,
        epoch: 0,
    };
    const fn milliseconds(value: i64) -> Self {
        Self {
            value,
            timescale: 1000,
            flags: 1,
            epoch: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Size {
    width: f64,
    height: f64,
}

/// objc_msgSend under the prototype of the one method it is used for. Sending
/// the message as a variadic call, or under another method's prototype, would
/// put arguments in the wrong registers.
struct Method<F> {
    send: F,
    selector: Ref,
}

#[allow(clippy::type_complexity)]
struct Video {
    asset: Ref,
    generator: Ref,
    reference_restrictions: Ref,
    url_create: unsafe extern "C" fn(Ref, *const u8, isize, u8) -> Ref,
    pool_push: unsafe extern "C" fn() -> *mut c_void,
    pool_pop: unsafe extern "C" fn(*mut c_void),
    asset_with_url: Method<unsafe extern "C" fn(Ref, Ref, Ref, Ref) -> Ref>,
    generator_with_asset: Method<unsafe extern "C" fn(Ref, Ref, Ref) -> Ref>,
    set_applies_transform: Method<unsafe extern "C" fn(Ref, Ref, bool)>,
    set_maximum_size: Method<unsafe extern "C" fn(Ref, Ref, Size)>,
    set_tolerance_before: Method<unsafe extern "C" fn(Ref, Ref, Time)>,
    set_tolerance_after: Method<unsafe extern "C" fn(Ref, Ref, Time)>,
    copy_image: Method<unsafe extern "C" fn(Ref, Ref, Time, *mut Time, *mut Ref) -> Ref>,
    #[cfg(test)]
    show: unsafe extern "C" fn(Ref),
}

// Immutable framework functions, classes, selectors and one constant string.
unsafe impl Send for Video {}
unsafe impl Sync for Video {}

fn video_api() -> Option<&'static Video> {
    static API: OnceLock<Option<Video>> = OnceLock::new();
    API.get_or_init(|| unsafe { load_video() }).as_ref()
}

unsafe fn load_video() -> Option<Video> {
    unsafe {
        let cf = open(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
        let av = open(c"/System/Library/Frameworks/AVFoundation.framework/AVFoundation")?;
        let objc = open(c"/usr/lib/libobjc.A.dylib")?;
        let get_class: unsafe extern "C" fn(*const c_char) -> Ref =
            function(objc, c"objc_getClass")?;
        let register: unsafe extern "C" fn(*const c_char) -> Ref =
            function(objc, c"sel_registerName")?;
        let responds: unsafe extern "C" fn(Ref, Ref) -> u8 =
            function(objc, c"class_respondsToSelector")?;
        unsafe fn method<F: Copy>(
            objc: *mut c_void,
            register: unsafe extern "C" fn(*const c_char) -> Ref,
            name: &CStr,
        ) -> Option<Method<F>> {
            Some(Method {
                send: unsafe { function(objc, c"objc_msgSend")? },
                selector: unsafe { register(name.as_ptr()) },
            })
        }
        let video = Video {
            asset: get_class(c"AVURLAsset".as_ptr()),
            generator: get_class(c"AVAssetImageGenerator".as_ptr()),
            reference_restrictions: constant(av, c"AVURLAssetReferenceRestrictionsKey")?,
            url_create: function(cf, c"CFURLCreateFromFileSystemRepresentation")?,
            pool_push: function(objc, c"objc_autoreleasePoolPush")?,
            pool_pop: function(objc, c"objc_autoreleasePoolPop")?,
            asset_with_url: method(objc, register, c"URLAssetWithURL:options:")?,
            generator_with_asset: method(objc, register, c"assetImageGeneratorWithAsset:")?,
            set_applies_transform: method(objc, register, c"setAppliesPreferredTrackTransform:")?,
            set_maximum_size: method(objc, register, c"setMaximumSize:")?,
            set_tolerance_before: method(objc, register, c"setRequestedTimeToleranceBefore:")?,
            set_tolerance_after: method(objc, register, c"setRequestedTimeToleranceAfter:")?,
            copy_image: method(objc, register, c"copyCGImageAtTime:actualTime:error:")?,
            #[cfg(test)]
            show: function(cf, c"CFShow")?,
        };
        // Deprecated since macOS 15. If a later system drops it, videos should
        // lose their previews rather than raise an exception that ends lsa.
        (!video.asset.is_null()
            && !video.generator.is_null()
            && responds(video.generator, video.copy_image.selector) != 0)
            .then_some(video)
    }
}

/// Releases on drop what AVFoundation autoreleased since `new`; the preview
/// threads have no run loop to do it.
struct Pool(&'static Video, *mut c_void);
impl Pool {
    fn new(video: &'static Video) -> Self {
        Self(video, unsafe { (video.pool_push)() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { (self.0.pool_pop)(self.1) }
    }
}

fn frame(path: &Path, width: u32, height: u32) -> Result<RgbaImage, &'static str> {
    let api = imageio::api().ok_or("CoreGraphics unavailable")?;
    let av = video_api().ok_or("AVFoundation unavailable")?;
    unsafe {
        let _pool = Pool::new(av);
        let path = path.as_os_str().as_bytes();
        let url = Owned::new(
            api,
            (av.url_create)(ptr::null(), path.as_ptr(), path.len() as isize, 0),
            "no file URL",
        )?;
        // AVAssetReferenceRestrictionForbidAll: a movie may name media in other
        // files or on the network; use only what is in this one.
        let forbid_all = 0xffff_i64;
        let forbid_all = Owned::new(
            api,
            (api.number_create)(
                ptr::null(),
                imageio::NUMBER_SINT64,
                (&raw const forbid_all).cast(),
            ),
            "no option number",
        )?;
        let options = dictionary(api, [(av.reference_restrictions, forbid_all.0)])?;
        let method = &av.asset_with_url;
        let asset = (method.send)(av.asset, method.selector, url.0, options.0);
        if asset.is_null() {
            return Err("no video asset");
        }
        let method = &av.generator_with_asset;
        let generator = (method.send)(av.generator, method.selector, asset);
        if generator.is_null() {
            return Err("no frame generator");
        }
        let method = &av.set_applies_transform;
        (method.send)(generator, method.selector, true);
        // Square, so that it holds whether applied before or after rotation.
        let side = f64::from(width.max(height));
        let method = &av.set_maximum_size;
        let size = Size {
            width: side,
            height: side,
        };
        (method.send)(generator, method.selector, size);
        let copy = |time: Time, before: Time, after: Time| {
            let method = &av.set_tolerance_before;
            (method.send)(generator, method.selector, before);
            let method = &av.set_tolerance_after;
            (method.send)(generator, method.selector, after);
            let method = &av.copy_image;
            let mut error = ptr::null();
            let image = (method.send)(
                generator,
                method.selector,
                time,
                ptr::null_mut(),
                &raw mut error,
            );
            // Continuous integration may be the only place to see the reason.
            #[cfg(test)]
            if image.is_null() && !error.is_null() {
                (av.show)(error);
            }
            Owned::new(api, image, "no video frame")
        };
        // Videos often open on black or a fade. The tolerance lets AVFoundation
        // use a nearby frame that is cheaper to decode, but not the opening one.
        let image = copy(
            Time::milliseconds(1000),
            Time::milliseconds(500),
            Time::milliseconds(2000),
        )
        .or_else(|_| copy(Time::milliseconds(0), Time::ANY, Time::ANY))?;
        imageio::draw(api, image.0, width, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, path::PathBuf, sync::atomic::AtomicUsize};

    fn scratch(bytes: &[u8]) -> (File, PathBuf) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/poster-tests");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!(
            "{}-{}.mp4",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, bytes).unwrap();
        (File::open(&path).unwrap(), path)
    }

    // Made with ffmpeg and libx264 (yuv420p, BT.709, 10 frames per second) from
    // filled quarters. rotated.mp4 is 160x96 with a 90 degree track matrix.
    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    /// The colors of the top left, top right, bottom left and bottom right
    /// quarters as one letter each. All fixtures show "RGBW" when upright.
    fn quarters(image: &RgbaImage) -> String {
        assert!(image.pixels().all(|pixel| pixel[3] == 255));
        let (w, h) = image.dimensions();
        [(1, 1), (3, 1), (1, 3), (3, 3)]
            .map(
                |(x, y)| match image.get_pixel(x * w / 4, y * h / 4).0.map(|v| v > 128) {
                    [true, false, false, _] => 'R',
                    [false, true, false, _] => 'G',
                    [false, false, true, _] => 'B',
                    [true, true, true, _] => 'W',
                    _ => '?',
                },
            )
            .iter()
            .collect()
    }

    /// One page with three painted quarters, 60x40 points each; the bottom
    /// right one is left to the paper.
    fn document(page: &str, trailer: &str) -> Vec<u8> {
        let paint = "0.9 0.1 0.1 rg 0 40 60 40 re f 0.1 0.9 0.1 rg 60 40 60 40 re f \
            0.1 0.1 0.9 rg 0 0 60 40 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << >> {page} >>"),
            format!("<< /Length {} >>\nstream\n{paint}\nendstream", paint.len()),
        ];
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut table = String::from("xref\n0 5\n0000000000 65535 f \n");
        for (index, object) in objects.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", bytes.len());
            write!(bytes, "{} 0 obj\n{object}\nendobj\n", index + 1).unwrap();
        }
        let start = bytes.len();
        write!(
            bytes,
            "{table}trailer\n<< /Size 5 /Root 1 0 R {trailer} >>\nstartxref\n{start}\n%%EOF\n"
        )
        .unwrap();
        bytes
    }

    fn page_of(bytes: &[u8], width: u32, height: u32) -> Result<RgbaImage, &'static str> {
        let (file, path) = scratch(bytes);
        let result = page(&file, bytes.len() as u64, width, height);
        fs::remove_file(path).unwrap();
        result
    }

    #[test]
    fn pdf_pages_are_upright_and_cropped_over_white() {
        for (rotate, size, expected) in [
            ("", (48, 32), "RGBW"),
            ("/Rotate 90", (32, 48), "BRWG"),
            ("/Rotate 180", (48, 32), "WBGR"),
            ("/Rotate 270", (32, 48), "GWRB"),
            ("/Rotate -90", (32, 48), "GWRB"),
        ] {
            // The crop box is centered where the quarters meet.
            for area in [
                "/MediaBox [0 0 120 80]",
                "/MediaBox [-20 -20 200 200] /CropBox [30 20 90 60]",
            ] {
                let bytes = document(&format!("{area} {rotate}"), "");
                let image = page_of(&bytes, 48, 48).unwrap();
                assert_eq!(image.dimensions(), size, "{area} {rotate}");
                assert_eq!(quarters(&image), expected, "{area} {rotate}");
            }
        }
        // Small pages are enlarged, as small images are.
        let bytes = document("/MediaBox [0 0 120 80]", "");
        assert_eq!(page_of(&bytes, 240, 240).unwrap().dimensions(), (240, 160));
        // Through the public function, with its checks and its thread.
        let (file, path) = scratch(&bytes);
        assert_eq!(quarters(&pdf(&file, 48, 48).unwrap()), "RGBW");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unusable_pdfs_fail_cleanly() {
        let whole = document("/MediaBox [0 0 120 80]", "");
        assert!(page_of(b"", 48, 48).is_err());
        assert!(page_of(b"%PDF-1.4\nnothing else", 48, 48).is_err());
        assert!(page_of(&[0x5a; 4096], 48, 48).is_err());
        // These keys belong to no password, not even the empty one.
        let locked = format!(
            "/ID [<00> <00>] /Encrypt << /Filter /Standard /V 1 /R 2 /P -4 /O <{0}> /U <{0}> >>",
            "5a".repeat(32)
        );
        assert!(page_of(&document("/MediaBox [0 0 120 80]", &locked), 48, 48).is_err());
        // CoreGraphics may repair or replace these; they must only not crash.
        let _ = page_of(&whole[..whole.len() / 2], 48, 48);
        let _ = page_of(&whole[9..], 48, 48);
        let _ = page_of(&document("/MediaBox [5 5 5 5]", ""), 48, 48);
    }

    #[test]
    fn video_frames_are_upright_and_skip_the_opening() {
        // Stored sideways, as phones do, and black for the first 0.4 seconds.
        let image = frame(&fixture("rotated.mp4"), 120, 120).unwrap();
        assert_eq!(image.dimensions(), (72, 120));
        assert_eq!(quarters(&image), "RGBW");
        // Shorter than the preferred time, and smaller than the preview.
        let image = frame(&fixture("short.mp4"), 320, 240).unwrap();
        assert_eq!(image.dimensions(), (320, 192));
        assert_eq!(quarters(&image), "RGBW");
    }

    #[test]
    fn unusable_videos_fail_cleanly() {
        let whole = fs::read(fixture("short.mp4")).unwrap();
        for bytes in [&whole[..200], &[&whole[..32], &[0x5a; 4096]].concat()] {
            let (_, path) = scratch(bytes);
            assert!(frame(&path, 48, 48).is_err());
            fs::remove_file(path).unwrap();
        }
        // Refused before any framework sees them.
        let (playlist, path) = scratch(b"#EXTM3U\nhttp://example.invalid/a.ts\n");
        assert_eq!(
            video(&path, &playlist, 48, 48).unwrap_err(),
            "not a QuickTime or MPEG-4 file"
        );
        let (other, other_path) = scratch(&whole);
        assert_eq!(
            video(&path, &other, 48, 48).unwrap_err(),
            "source was replaced"
        );
        fs::remove_file(path).unwrap();
        fs::remove_file(other_path).unwrap();
    }

    #[test]
    fn a_stalled_preview_is_abandoned_once() {
        let stalled = AtomicBool::new(false);
        let quick = || Ok(RgbaImage::new(1, 1));
        let slow = || {
            thread::sleep(Duration::from_secs(5));
            Err("too late")
        };
        let start = Instant::now();
        assert!(within(Duration::from_secs(60), &stalled, quick).is_ok());
        assert_eq!(
            within(Duration::from_millis(20), &stalled, slow).unwrap_err(),
            "preview stalled"
        );
        assert_eq!(
            within(Duration::from_secs(60), &stalled, quick).unwrap_err(),
            "an earlier preview stalled"
        );
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
