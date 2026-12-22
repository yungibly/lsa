use crate::{
    artwork::Icon,
    cache::{Cache, Key},
    entry::Entry,
    filetype::External,
    kitty::Payload,
    pool::{Next, Results},
};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, RgbaImage, metadata::Orientation};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const INPUT_LIMIT: u64 = 32 * 1024 * 1024;
/// ImageIO reads only what it needs through callbacks (a RAW file's embedded
/// preview, for example), so its sources may be larger.
pub const SYSTEM_INPUT_LIMIT: u64 = 256 * 1024 * 1024;
pub const PIXEL_LIMIT: u64 = 16_000_000;
pub const ALLOC_LIMIT: u64 = 64 * 1024 * 1024;
pub const OUTPUT_LIMIT: usize = 128 * 1024 * 1024;
pub const PLACEMENT_LIMIT: usize = 4096;

/// Shared preview state for one invocation's grids and long-view miniatures.
pub struct Previews<'a, 'cache> {
    pub term: &'a crate::terminal::Terminal,
    pub budget: &'a mut Budget,
    pub cache: &'a Cache<'cache>,
    pub art: &'a mut Artwork,
}

/// Built-in drawings, rendered and compressed once per icon, size and color
/// for the whole invocation rather than once per tile. At most a few dozen.
#[derive(Default)]
pub struct Artwork(Vec<((Icon, u32, u32, bool), Payload)>);

impl Artwork {
    pub fn get(&mut self, icon: Icon, width: u32, height: u32, color: bool) -> &Payload {
        let key = (icon, width, height, color);
        let index = match self.0.iter().position(|(k, _)| *k == key) {
            Some(index) => index,
            None => {
                let payload = Payload::new(crate::artwork::render(icon, width, height, color));
                self.0.push((key, payload));
                self.0.len() - 1
            }
        };
        &self.0[index].1
    }
}

/// When decoding must stop, for the whole process: once a listing has run out of
/// time, no preview is wanted any more.
mod deadline {
    use std::{
        sync::{
            OnceLock,
            atomic::{AtomicU64, Ordering},
        },
        time::{Duration, Instant},
    };

    const NEVER: u64 = u64::MAX;
    /// Nanoseconds after `epoch`.
    static AT: AtomicU64 = AtomicU64::new(NEVER);

    fn now() -> Duration {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed()
    }
    pub fn set(left: Duration) {
        AT.store((now() + left).as_nanos() as u64, Ordering::Relaxed);
    }
    pub fn clear() {
        AT.store(NEVER, Ordering::Relaxed);
    }
    pub fn passed() -> bool {
        let at = AT.load(Ordering::Relaxed);
        at != NEVER && now().as_nanos() as u64 >= at
    }
}

/// Whether a running decode should give up. Checked wherever one reads its source
/// or loops over it, so that only system decoders can overrun, and only briefly.
pub fn expired() -> bool {
    deadline::passed()
}

pub struct Budget {
    pub attempts_left: usize,
    /// Videos and PDFs count separately: most may turn out to have no picture,
    /// which must not cost the images around them theirs.
    pub externals_left: usize,
    pub bytes_left: usize,
    pub placements_left: usize,
    /// How much longer output may wait for previews; `None` is unlimited.
    time_left: Option<Duration>,
}
impl Budget {
    pub fn new(attempts: usize, time: Option<Duration>) -> Self {
        Self {
            attempts_left: attempts,
            externals_left: attempts,
            bytes_left: OUTPUT_LIMIT,
            placements_left: PLACEMENT_LIMIT,
            time_left: time,
        }
    }
    /// Take the next decoded preview, charging only the time output is held up
    /// for it: slow terminals and other listing work do not shorten galleries.
    /// Once time is up this returns only what is already finished.
    pub fn take<J, W: Fn(&J) -> Result<Payload, Failure> + Sync>(
        &mut self,
        results: &mut Results<'_, J, Result<Payload, Failure>, W>,
        out: &mut impl Write,
    ) -> io::Result<Result<Payload, Failure>> {
        if self.out_of_time() && results.is_inline() {
            return Ok(Err(Failure::Unavailable));
        }
        // Show what is finished before blocking on a worker.
        if !results.is_ready() {
            out.flush()?;
        }
        let start = Instant::now();
        // An inline job runs during this call and has to stop itself.
        if let (true, Some(left)) = (results.is_inline(), self.time_left) {
            deadline::set(left);
        }
        let result = results.next(self.time_left);
        if let Some(left) = &mut self.time_left
            && !left.is_zero()
        {
            *left = left.saturating_sub(start.elapsed());
            if left.is_zero() {
                // Later listings start no previews either, and running decodes
                // give up instead of holding the prompt.
                self.attempts_left = 0;
                self.externals_left = 0;
                results.stop();
                deadline::set(Duration::ZERO);
            } else {
                deadline::clear();
            }
        }
        Ok(match result {
            Next::Done(result) => result,
            Next::Panicked => Err(Failure::Broken),
            Next::TimedOut => Err(Failure::Unavailable),
        })
    }
    pub fn out_of_time(&self) -> bool {
        self.time_left.is_some_and(|left| left.is_zero())
    }
    pub fn can_draw(&self, bytes: usize) -> bool {
        self.placements_left > 0 && bytes <= self.bytes_left
    }
    pub fn placed(&mut self, bytes: usize) {
        self.bytes_left -= bytes;
        self.placements_left -= 1;
    }
    /// Whether an entry could still have a preview attempted.
    pub fn allows(&self, entry: &Entry) -> bool {
        let left = if entry.candidate() {
            self.attempts_left
        } else {
            self.externals_left
        };
        left > 0 && entry.previewable()
    }
    pub fn begin(&mut self, entry: &Entry, bytes: usize) -> bool {
        if !self.allows(entry) || !self.can_draw(bytes) {
            return false;
        }
        if entry.candidate() {
            self.attempts_left -= 1;
        } else {
            self.externals_left -= 1;
        }
        true
    }
}

/// Why an attempted preview has no picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Failure {
    /// The image could not be read or decoded.
    Broken,
    /// Nothing is wrong with the file: a video or PDF the system has no picture
    /// of, a cloud file not on this disk, or time ran out. It keeps its ordinary
    /// artwork.
    Unavailable,
}

#[derive(Debug)]
struct Unavailable(&'static str);
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Unavailable {}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// One source preview to decode on a worker, in listing order.
pub struct Job {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Run preview workers for `jobs`, keeping system framework diagnostics out of
/// the terminal while any job decodes through a macOS framework.
pub fn decoding<R>(jobs: &[Job], work: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    let _quiet = jobs
        .iter()
        .any(|job| {
            crate::filetype::system_decoder(&job.path)
                || crate::filetype::external_preview(&job.path).is_some()
        })
        .then(crate::imageio::QuietStderr::new);
    #[cfg(not(target_os = "macos"))]
    let _ = jobs;
    work()
}

/// Decode and compress a job's thumbnail. Cache hits return the compressed
/// Kitty payload directly with no re-compression.
pub fn decode(job: &Job, cache: &Cache<'_>) -> Result<Payload, Failure> {
    load_payload_shared(&job.path, job.width, job.height, cache).map_err(|error| {
        // A video that cannot be read has always looked like any other.
        let external = crate::filetype::external_preview(&job.path).is_some();
        if external || error.is::<Unavailable>() || expired() {
            Failure::Unavailable
        } else {
            Failure::Broken
        }
    })
}

/// Whether videos and PDFs can have previews at all on this system.
pub fn externals_available() -> bool {
    #[cfg(target_os = "macos")]
    return true;
    #[cfg(not(target_os = "macos"))]
    crate::shared_thumbs::available()
}

/// A picture of a video or PDF: from system frameworks on macOS, elsewhere one
/// that a file manager already made.
fn decode_external(
    kind: External,
    path: &Path,
    file: &fs::File,
    meta: &fs::Metadata,
    width: u32,
    height: u32,
) -> Result<RgbaImage, Unavailable> {
    #[cfg(target_os = "macos")]
    {
        let _ = meta;
        let still = match kind {
            External::Pdf => crate::poster::pdf(file, width, height),
            External::Video => crate::poster::video(path, file, width, height),
        }
        .map_err(Unavailable)?;
        let (w, h) = still.dimensions();
        Ok(canvas_premultiplied(w, h, still.as_raw(), width, height))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (kind, file);
        let mut thumb = crate::shared_thumbs::find(path, meta, width, height)
            .ok_or(Unavailable("no desktop thumbnail"))?;
        let unusable = |_| Unavailable("unusable desktop thumbnail");
        let len = thumb.metadata().map_err(unusable)?.len();
        decode_file(&mut thumb, len, width, height, false)
            .map_err(|_| Unavailable("unusable desktop thumbnail"))
    }
}

/// `st_flags` of a macOS file whose contents are not on this disk (`sys/stat.h`).
const SF_DATALESS: u32 = 0x4000_0000;

/// Reading a cloud file that is not on this disk would download all of it.
/// Opening it or reading its metadata does not.
fn downloaded(meta: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    let flags = std::os::macos::fs::MetadataExt::st_flags(meta);
    #[cfg(not(target_os = "macos"))]
    let flags = {
        let _ = meta;
        0
    };
    #[cfg(test)]
    let flags = flags | tests::PRETEND_FLAGS.get();
    flags & SF_DATALESS == 0
}

#[cfg(test)]
pub fn load(
    path: &Path,
    width: u32,
    height: u32,
    cache: &Cache<'_>,
) -> Result<RgbaImage, Box<dyn std::error::Error>> {
    let payload = load_payload_shared(path, width, height, cache)?;
    Ok(payload.to_rgba()?)
}

pub fn load_payload_shared(
    path: &Path,
    width: u32,
    height: u32,
    cache: &Cache<'_>,
) -> Result<Payload, Box<dyn std::error::Error>> {
    if width == 0 || height == 0 || width > 320 || height > 240 {
        return Err(invalid("invalid thumbnail size").into());
    }
    // Precheck avoids opening known devices; O_NONBLOCK prevents a replacement
    // FIFO (including a symlink target) from hanging open. Verify the open fd too.
    if !fs::metadata(path)?.is_file() {
        return Err(invalid("not a regular file").into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    let system = crate::filetype::system_decoder(path);
    let external = crate::filetype::external_preview(path);
    let limit = if external.is_some() {
        // Never read whole: videos by index, PDFs with their own limit.
        u64::MAX
    } else if system {
        SYSTEM_INPUT_LIMIT
    } else {
        INPUT_LIMIT
    };
    if !meta.is_file() || meta.len() > limit {
        return Err(invalid("not a bounded regular file").into());
    }
    // Open/validate the source even on hits: unreadable, replaced, oversized, or
    // special files must not acquire a preview merely because storage is warm.
    // Elsewhere than on macOS, external previews come from a cache already.
    let cached = external.is_none() || cfg!(target_os = "macos");
    let key = (cached && cache.enabled()).then(|| Key::new(&meta, width, height));
    let hit = key.as_ref().and_then(|key| cache.get(key));
    if let (Some(key), Some(payload)) = (&key, hit) {
        if *key != Key::new(&file.metadata()?, width, height) {
            return Err(invalid("source changed during cache lookup").into());
        }
        return Ok(payload);
    }
    if !downloaded(&meta) {
        return Err(Unavailable("not downloaded").into());
    }
    let image = match external {
        Some(kind) => decode_external(kind, path, &file, &meta, width, height)?,
        None => decode_file(&mut file, meta.len(), width, height, system)?,
    };
    // System decoders may present a source cut off by the deadline as complete.
    if expired() {
        return Err(Unavailable("out of time").into());
    }
    let payload = Payload::new(image);
    if let Some(key) = key
        && key == Key::new(&file.metadata()?, width, height)
    {
        cache.put(&key, &payload);
    }
    Ok(payload)
}

fn decode_file(
    file: &mut fs::File,
    len: u64,
    width: u32,
    height: u32,
    system: bool,
) -> Result<RgbaImage, Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    if system {
        match crate::imageio::thumbnail(file, len, width, height, PIXEL_LIMIT) {
            Ok(thumb) => {
                let (tw, th) = thumb.dimensions();
                return Ok(canvas_premultiplied(tw, th, thumb.as_raw(), width, height));
            }
            // A JPEG ImageIO rejects, or a misnamed file, may still suit the
            // Rust decoders; ImageIO-only sizes cannot.
            Err(error) if len > INPUT_LIMIT => return Err(invalid(error).into()),
            Err(_) => {}
        }
    }
    // Without ImageIO, prefer a camera JPEG's embedded thumbnail, then the
    // JPEG's own 1/8-scale data, over decoding every pixel. Both decline
    // sources they cannot represent well; always rewind before the next step.
    if !system {
        for attempt in [try_exif_thumbnail, try_reduced_jpeg] {
            if let Some(image) = attempt(file, len, width, height) {
                return Ok(image);
            }
            file.seek(SeekFrom::Start(0))?;
        }
    }
    // ImageIO reads with pread, leaving this descriptor's offset at the start.
    let source = Bounded {
        reader: file,
        len,
        position: 0,
    };
    decode_reader(BufReader::new(source), width, height)
}

/// The box a stored image must fit so that it fits `width`×`height` upright.
fn stored_box(orientation: Orientation, width: u32, height: u32) -> (u32, u32) {
    match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    }
}

fn try_reduced_jpeg(file: &mut fs::File, len: u64, width: u32, height: u32) -> Option<RgbaImage> {
    let mut bytes = vec![0; 2];
    file.read_exact(&mut bytes).ok()?;
    if bytes != [0xff, 0xd8] {
        return None;
    }
    let rest = len.checked_sub(2)?;
    bytes.try_reserve_exact(rest as usize).ok()?;
    Bounded {
        reader: file,
        len: rest,
        position: 0,
    }
    .read_to_end(&mut bytes)
    .ok()?;
    let reduced = crate::jpeg::reduced(&bytes, |w, h, orientation| {
        // The final box filter needs some excess resolution to stay smooth.
        // Beyond PIXEL_LIMIT nothing else can decode it, so take what exists.
        let (box_w, box_h) = stored_box(orientation, width, height);
        let (fit_w, fit_h) = fit_dimensions(w, h, box_w, box_h);
        (w * 2 >= fit_w * 3 && h * 2 >= fit_h * 3) || u64::from(w) * u64::from(h) * 64 > PIXEL_LIMIT
    })?;
    drop(bytes);
    Some(finish_image(
        DynamicImage::ImageRgb8(reduced.image),
        reduced.orientation,
        width,
        height,
    ))
}

fn try_exif_thumbnail(file: &mut fs::File, len: u64, width: u32, height: u32) -> Option<RgbaImage> {
    let thumb = crate::exif::extract(file, len)?;
    let (tw, th) = thumb.thumb_dims;
    let (req_w, req_h) = stored_box(thumb.orientation, width, height);
    let (fit_w, fit_h) = fit_dimensions(tw, th, req_w, req_h);
    let oversized_main = thumb
        .main_dims
        .is_some_and(|(mw, mh)| u64::from(mw) * u64::from(mh) > PIXEL_LIMIT);
    // Reject letterboxed or differently oriented thumbnails whose aspect ratio
    // diverges from the main JPEG SOF dimensions.
    if let Some((mw, mh)) = thumb.main_dims {
        let a = u64::from(tw) * u64::from(mh);
        let b = u64::from(th) * u64::from(mw);
        if a.abs_diff(b) * 20 > a.max(b) {
            return None;
        }
    }
    // Avoid blurry upscaling when full decode stays within PIXEL_LIMIT. Above
    // PIXEL_LIMIT (e.g. 24-48 MP photos on Linux), any usable preview wins.
    if !oversized_main && (tw * 4 < fit_w * 3 || th * 4 < fit_h * 3) {
        return None;
    }
    if oversized_main && (tw < 32 || th < 32) {
        return None;
    }
    let mut reader =
        ImageReader::with_format(io::Cursor::new(thumb.bytes), image::ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(ALLOC_LIMIT);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    Some(finish_image(image, thumb.orientation, width, height))
}

/// Snapshot-length reader: a growing source cannot make a decoder read or
/// allocate beyond the validated input budget. Seeking remains bounded too.
struct Bounded<R> {
    reader: R,
    len: u64,
    position: u64,
}
impl<R: Read> Read for Bounded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if expired() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = buf.len().min((self.len - self.position) as usize);
        let read = self.reader.read(&mut buf[..count])?;
        self.position += read as u64;
        Ok(read)
    }
    // Decoders that consume the whole source (the JPEG decoder does) otherwise
    // grow their buffer by repeated reallocation: this wrapper hides the file
    // length from std. On macOS that retained ~8 MiB per decoded photo. Reserve
    // the validated remainder once; a source that grows is still cut off.
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let remaining = self.len - self.position;
        buf.try_reserve_exact(remaining as usize)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        let start = buf.len();
        // In pieces, to notice the deadline on slow storage.
        loop {
            if expired() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let wanted = (self.len - self.position).min(1 << 20);
            let read = (&mut self.reader).take(wanted).read_to_end(buf)? as u64;
            self.position += read;
            if read < wanted || wanted == 0 {
                return Ok(buf.len() - start);
            }
        }
    }
}
impl<R: Seek> Seek for Bounded<R> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        let position = match offset {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
            SeekFrom::Current(n) => i128::from(self.position) + i128::from(n),
        };
        if !(0..=i128::from(self.len)).contains(&position) {
            return Err(invalid("seek exceeds source bounds"));
        }
        self.reader.seek(SeekFrom::Start(position as u64))?;
        self.position = position as u64;
        Ok(self.position)
    }
}

fn decode_reader(
    reader: impl BufRead + Seek,
    width: u32,
    height: u32,
) -> Result<RgbaImage, Box<dyn std::error::Error>> {
    if width == 0 || height == 0 || width > 320 || height > 240 {
        return Err(invalid("invalid thumbnail size").into());
    }
    let mut reader = ImageReader::new(reader).with_guessed_format()?;
    if reader.format().is_none() {
        let mut bytes = Vec::new();
        reader
            .into_inner()
            .take(crate::svg::INPUT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        return crate::svg::decode(&bytes, width, height);
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(ALLOC_LIMIT);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > PIXEL_LIMIT || decoder.total_bytes() > ALLOC_LIMIT {
        return Err(invalid("image exceeds decode limits").into());
    }
    let orientation = decoder.orientation()?;
    let image = DynamicImage::from_decoder(decoder)?;
    Ok(finish_image(image, orientation, width, height))
}

fn fit_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let ratio = (f64::from(max_w) / f64::from(src_w)).min(f64::from(max_h) / f64::from(src_h));
    let nw = (f64::from(src_w) * ratio).round().max(1.0) as u32;
    let nh = (f64::from(src_h) * ratio).round().max(1.0) as u32;
    if nw > max_w {
        let ratio = f64::from(max_w) / f64::from(src_w);
        (max_w, (f64::from(src_h) * ratio).round().max(1.0) as u32)
    } else if nh > max_h {
        let ratio = f64::from(max_h) / f64::from(src_h);
        ((f64::from(src_w) * ratio).round().max(1.0) as u32, max_h)
    } else {
        (nw, nh)
    }
}

/// Cache-friendly sequential-scanline box downscale for RGB8 images.
/// Reads every source row once left-to-right instead of jumping across rows.
fn downscale_rgb(src: &image::RgbImage, dst_w: u32, dst_h: u32) -> image::RgbImage {
    let (src_w, src_h) = src.dimensions();
    let raw = src.as_raw();
    let stride = src_w as usize * 3;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut x_bounds = [(0usize, 0usize); 320];
    for (ox, slot) in x_bounds[..dw].iter_mut().enumerate() {
        let x0 = (ox as u64 * u64::from(src_w) / u64::from(dst_w)) as usize;
        let x1 = (((ox as u64 + 1) * u64::from(src_w)) / u64::from(dst_w))
            .max(x0 as u64 + 1)
            .min(u64::from(src_w)) as usize;
        *slot = (x0, x1);
    }
    let mut out = vec![0u8; dw * dh * 3];
    let mut sums = [[0u64; 3]; 320];
    for oy in 0..dh {
        let y0 = (oy as u64 * u64::from(src_h) / u64::from(dst_h)) as usize;
        let y1 = (((oy as u64 + 1) * u64::from(src_h)) / u64::from(dst_h))
            .max(y0 as u64 + 1)
            .min(u64::from(src_h)) as usize;
        let rows = (y1 - y0) as u64;
        sums[..dw].fill([0; 3]);
        for y in y0..y1 {
            let row = &raw[y * stride..(y + 1) * stride];
            for (sum, &(x0, x1)) in sums[..dw].iter_mut().zip(&x_bounds[..dw]) {
                let mut r = 0u64;
                let mut g = 0u64;
                let mut b = 0u64;
                for px in row[x0 * 3..x1 * 3].as_chunks::<3>().0 {
                    r += u64::from(px[0]);
                    g += u64::from(px[1]);
                    b += u64::from(px[2]);
                }
                sum[0] += r;
                sum[1] += g;
                sum[2] += b;
            }
        }
        let dst_row = &mut out[oy * dw * 3..(oy + 1) * dw * 3];
        for ((dst, sum), &(x0, x1)) in dst_row
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(&sums[..dw])
            .zip(&x_bounds[..dw])
        {
            let count = rows * (x1 - x0) as u64;
            let half = count / 2;
            dst[0] = ((sum[0] + half) / count) as u8;
            dst[1] = ((sum[1] + half) / count) as u8;
            dst[2] = ((sum[2] + half) / count) as u8;
        }
    }
    image::RgbImage::from_raw(dst_w, dst_h, out).expect("box downscale rgb buffer matches size")
}

/// Cache-friendly sequential-scanline box downscale for RGBA8 images.
fn downscale_rgba(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let raw = src.as_raw();
    let stride = src_w as usize * 4;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut x_bounds = [(0usize, 0usize); 320];
    for (ox, slot) in x_bounds[..dw].iter_mut().enumerate() {
        let x0 = (ox as u64 * u64::from(src_w) / u64::from(dst_w)) as usize;
        let x1 = (((ox as u64 + 1) * u64::from(src_w)) / u64::from(dst_w))
            .max(x0 as u64 + 1)
            .min(u64::from(src_w)) as usize;
        *slot = (x0, x1);
    }
    let mut out = vec![0u8; dw * dh * 4];
    let mut sums = [[0u64; 4]; 320];
    for oy in 0..dh {
        let y0 = (oy as u64 * u64::from(src_h) / u64::from(dst_h)) as usize;
        let y1 = (((oy as u64 + 1) * u64::from(src_h)) / u64::from(dst_h))
            .max(y0 as u64 + 1)
            .min(u64::from(src_h)) as usize;
        let rows = (y1 - y0) as u64;
        sums[..dw].fill([0; 4]);
        for y in y0..y1 {
            let row = &raw[y * stride..(y + 1) * stride];
            for (sum, &(x0, x1)) in sums[..dw].iter_mut().zip(&x_bounds[..dw]) {
                let mut r = 0u64;
                let mut g = 0u64;
                let mut b = 0u64;
                let mut a = 0u64;
                for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    r += u64::from(px[0]);
                    g += u64::from(px[1]);
                    b += u64::from(px[2]);
                    a += u64::from(px[3]);
                }
                sum[0] += r;
                sum[1] += g;
                sum[2] += b;
                sum[3] += a;
            }
        }
        let dst_row = &mut out[oy * dw * 4..(oy + 1) * dw * 4];
        for ((dst, sum), &(x0, x1)) in dst_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&sums[..dw])
            .zip(&x_bounds[..dw])
        {
            let count = rows * (x1 - x0) as u64;
            let half = count / 2;
            dst[0] = ((sum[0] + half) / count) as u8;
            dst[1] = ((sum[1] + half) / count) as u8;
            dst[2] = ((sum[2] + half) / count) as u8;
            dst[3] = ((sum[3] + half) / count) as u8;
        }
    }
    RgbaImage::from_raw(dst_w, dst_h, out).expect("box downscale rgba buffer matches size")
}

fn finish_image(
    image: DynamicImage,
    orientation: Orientation,
    width: u32,
    height: u32,
) -> RgbaImage {
    // Rotate only the thumbnail, avoiding a second full-resolution allocation
    // and a full-image rotation pass for portrait JPEGs.
    let (target_w, target_h) = stored_box(orientation, width, height);
    let (src_w, src_h) = (image.width(), image.height());
    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, target_w, target_h);
    let mut thumb = match &image {
        DynamicImage::ImageRgb8(rgb) if src_w >= dst_w && src_h >= dst_h => {
            DynamicImage::ImageRgb8(downscale_rgb(rgb, dst_w, dst_h))
        }
        DynamicImage::ImageRgba8(rgba) if src_w >= dst_w && src_h >= dst_h => {
            DynamicImage::ImageRgba8(downscale_rgba(rgba, dst_w, dst_h))
        }
        _ => image.thumbnail(target_w, target_h),
    };
    thumb.apply_orientation(orientation);
    match thumb {
        DynamicImage::ImageRgb8(rgb) => canvas_rgb(&rgb, width, height),
        other => canvas(&other.into_rgba8(), width, height),
    }
}

#[cfg(test)]
fn fit(image: &DynamicImage, width: u32, height: u32) -> RgbaImage {
    let thumb = image.thumbnail(width, height).into_rgba8();
    canvas(&thumb, width, height)
}

fn canvas_rgb(thumb: &image::RgbImage, width: u32, height: u32) -> RgbaImage {
    let (tw, th) = thumb.dimensions();
    let x = ((width - tw) / 2) as usize;
    let y = ((height - th) / 2) as usize;
    let mut out = vec![0u8; width as usize * height as usize * 4];
    let src = thumb.as_raw();
    let dst_stride = width as usize * 4;
    let src_stride = tw as usize * 3;
    for ty in 0..th as usize {
        let src_row = &src[ty * src_stride..(ty + 1) * src_stride];
        let dst_row =
            &mut out[(y + ty) * dst_stride + x * 4..(y + ty) * dst_stride + (x + tw as usize) * 4];
        for (dst, px) in dst_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src_row.as_chunks::<3>().0)
        {
            dst[0] = px[0];
            dst[1] = px[1];
            dst[2] = px[2];
            dst[3] = 255;
        }
    }
    RgbaImage::from_raw(width, height, out).expect("canvas_rgb buffer matches dimensions")
}

/// Composite straight-alpha RGBA onto the centered checker canvas, with a fast
/// path for opaque and fully transparent pixels.
pub(crate) fn canvas(thumb: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let (tw, th) = thumb.dimensions();
    let x = ((width - tw) / 2) as usize;
    let y = ((height - th) / 2) as usize;
    let mut out = vec![0u8; width as usize * height as usize * 4];
    let src = thumb.as_raw();
    let dst_stride = width as usize * 4;
    let src_stride = tw as usize * 4;
    for ty in 0..th as usize {
        let src_row = &src[ty * src_stride..(ty + 1) * src_stride];
        let dst_row =
            &mut out[(y + ty) * dst_stride + x * 4..(y + ty) * dst_stride + (x + tw as usize) * 4];
        let cy = ty / 8;
        for (tx, (dst, px)) in dst_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src_row.as_chunks::<4>().0)
            .enumerate()
        {
            let alpha = u32::from(px[3]);
            if alpha == 255 {
                *dst = *px;
            } else {
                let bg = if (tx / 8 + cy) % 2 == 0 {
                    176u32
                } else {
                    216u32
                };
                if alpha == 0 {
                    dst[0] = bg as u8;
                    dst[1] = bg as u8;
                    dst[2] = bg as u8;
                    dst[3] = 255;
                } else {
                    let inv = 255 - alpha;
                    dst[0] = ((u32::from(px[0]) * alpha + bg * inv + 127) / 255) as u8;
                    dst[1] = ((u32::from(px[1]) * alpha + bg * inv + 127) / 255) as u8;
                    dst[2] = ((u32::from(px[2]) * alpha + bg * inv + 127) / 255) as u8;
                    dst[3] = 255;
                }
            }
        }
    }
    RgbaImage::from_raw(width, height, out).expect("canvas buffer matches dimensions")
}

/// Composite premultiplied-alpha RGBA8888 directly onto the checker canvas
/// (for tiny-skia SVGs and macOS CGBitmapContext), avoiding demultiply/remultiply.
pub(crate) fn canvas_premultiplied(
    tw: u32,
    th: u32,
    premul: &[u8],
    width: u32,
    height: u32,
) -> RgbaImage {
    let x = ((width - tw) / 2) as usize;
    let y = ((height - th) / 2) as usize;
    let mut out = vec![0u8; width as usize * height as usize * 4];
    let dst_stride = width as usize * 4;
    let src_stride = tw as usize * 4;
    for ty in 0..th as usize {
        let src_row = &premul[ty * src_stride..(ty + 1) * src_stride];
        let dst_row =
            &mut out[(y + ty) * dst_stride + x * 4..(y + ty) * dst_stride + (x + tw as usize) * 4];
        let cy = ty / 8;
        for (tx, (dst, px)) in dst_row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src_row.as_chunks::<4>().0)
            .enumerate()
        {
            let alpha = u32::from(px[3]);
            if alpha == 255 {
                *dst = *px;
            } else {
                let bg = if (tx / 8 + cy) % 2 == 0 {
                    176u32
                } else {
                    216u32
                };
                if alpha == 0 {
                    dst[0] = bg as u8;
                    dst[1] = bg as u8;
                    dst[2] = bg as u8;
                    dst[3] = 255;
                } else {
                    let bg_part = ((bg * (255 - alpha) + 127) / 255) as u8;
                    dst[0] = px[0].saturating_add(bg_part);
                    dst[1] = px[1].saturating_add(bg_part);
                    dst[2] = px[2].saturating_add(bg_part);
                    dst[3] = 255;
                }
            }
        }
    }
    RgbaImage::from_raw(width, height, out).expect("canvas_premultiplied buffer matches dimensions")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    use std::io::Cursor;
    thread_local! {
        /// Only the macOS kernel can set `SF_DATALESS`, so tests add it here.
        pub static PRETEND_FLAGS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    #[test]
    fn files_not_downloaded_are_never_read() {
        let directory = std::env::temp_dir().join(format!("lsa-dataless-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let off = Cache::new(crate::cache::Location::Off, None);
        // Contents no decoder accepts: reading them would report a broken file.
        for name in ["a.png", "a.jpg", "a.heic", "a.pdf", "a.mp4"] {
            let path = directory.join(name);
            fs::write(&path, b"not really a picture").unwrap();
            let load = || load_payload_shared(&path, 40, 40, &off);
            let reason = |flags| {
                PRETEND_FLAGS.set(flags);
                load().err().unwrap().to_string()
            };
            const UF_COMPRESSED: u32 = 0x20;
            assert_eq!(reason(SF_DATALESS), "not downloaded", "{name}");
            assert_eq!(reason(SF_DATALESS | UF_COMPRESSED), "not downloaded");
            assert_ne!(reason(UF_COMPRESSED), "not downloaded", "{name}");
            assert_ne!(reason(0), "not downloaded", "{name}");
        }
        // An ordinary icon, not the error tile.
        let job = Job {
            path: directory.join("a.png"),
            width: 40,
            height: 40,
        };
        PRETEND_FLAGS.set(SF_DATALESS);
        let failure = super::decode(&job, &off).err();
        PRETEND_FLAGS.set(0);
        assert!(matches!(failure, Some(Failure::Unavailable)));
        let failure = super::decode(&job, &off).err();
        assert!(matches!(failure, Some(Failure::Broken)));
        fs::remove_dir_all(directory).unwrap();
    }
    fn decode(
        bytes: &[u8],
        width: u32,
        height: u32,
    ) -> Result<RgbaImage, Box<dyn std::error::Error>> {
        decode_reader(Cursor::new(bytes), width, height)
    }
    #[test]
    fn all_enabled_formats_decode() {
        for format in [
            image::ImageFormat::Png,
            image::ImageFormat::Jpeg,
            image::ImageFormat::Gif,
            image::ImageFormat::WebP,
            image::ImageFormat::Bmp,
            image::ImageFormat::Ico,
        ] {
            let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                12,
                8,
                image::Rgb([255, 0, 0]),
            ));
            let mut data = Cursor::new(Vec::new());
            if format == image::ImageFormat::Ico {
                DynamicImage::ImageRgba8(img.into_rgba8())
                    .write_to(&mut data, format)
                    .unwrap();
            } else {
                img.write_to(&mut data, format).unwrap();
            }
            let thumb = decode(data.get_ref(), 40, 40).unwrap();
            assert_eq!(thumb.dimensions(), (40, 40));
            assert!(thumb.get_pixel(20, 20)[0] > 240, "{format:?}");
        }
    }
    #[test]
    fn aspect_and_transparency() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(40, 20, Rgba([255, 0, 0, 0])));
        let result = fit(&img, 40, 40);
        assert_eq!(result.get_pixel(0, 0)[3], 0);
        assert_eq!(result.get_pixel(0, 10), &Rgba([176, 176, 176, 255]));
        assert_eq!(result.get_pixel(8, 10), &Rgba([216, 216, 216, 255]));
        assert_eq!(result.get_pixel(0, 30)[3], 0);
    }
    #[test]
    fn rejects_corruption_and_excessive_dimensions() {
        assert!(decode(b"not an image", 40, 40).is_err());
        let img = DynamicImage::new_rgb8(16_385, 1);
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        assert!(decode(bytes.get_ref(), 40, 40).is_err());
    }
    #[test]
    fn pixel_product_is_limited_before_decode() {
        let img = DynamicImage::new_luma8(4_001, 4_000);
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        assert!(
            decode(bytes.get_ref(), 40, 40)
                .unwrap_err()
                .to_string()
                .contains("decode limits")
        );
    }
    #[test]
    fn applies_jpeg_exif_orientation() {
        let img =
            DynamicImage::ImageRgb8(image::RgbImage::from_pixel(40, 20, image::Rgb([255, 0, 0])));
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Jpeg).unwrap();
        // APP1 Exif: little-endian TIFF, one SHORT orientation tag, value 6.
        let exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
        jpeg.extend(((exif.len() + 2) as u16).to_be_bytes());
        jpeg.extend(exif);
        jpeg.extend(&bytes.get_ref()[2..]);
        let result = decode(&jpeg, 40, 40).unwrap();
        assert_eq!(result.get_pixel(0, 20)[3], 0); // Rotated portrait, left margin.
        assert_eq!(result.get_pixel(20, 0)[3], 255);
        assert!(result.get_pixel(20, 20)[0] > 240);
    }
    #[test]
    fn gif_first_frame_uses_logical_canvas_and_ignores_later_frames() {
        let mut bytes = Vec::new();
        {
            let mut encoder =
                gif::Encoder::new(&mut bytes, 10, 10, &[255, 0, 0, 0, 0, 255]).unwrap();
            let frame = gif::Frame {
                left: 3,
                top: 4,
                width: 2,
                height: 2,
                buffer: std::borrow::Cow::Owned(vec![0; 4]),
                ..gif::Frame::default()
            };
            encoder.write_frame(&frame).unwrap();
            let second = gif::Frame {
                width: 10,
                height: 10,
                buffer: std::borrow::Cow::Owned(vec![1; 100]),
                ..gif::Frame::default()
            };
            encoder.write_frame(&second).unwrap();
        }
        let result = decode(&bytes, 10, 10).unwrap();
        assert_eq!(result.get_pixel(3, 4), &Rgba([255, 0, 0, 255]));
        assert_eq!(result.get_pixel(4, 5), &Rgba([255, 0, 0, 255]));
        assert_eq!(result.get_pixel(0, 0), &Rgba([176, 176, 176, 255]));
        assert_ne!(result.get_pixel(5, 5), &Rgba([0, 0, 255, 255]));
    }
    #[test]
    fn attempts_include_failures_and_output_is_bounded() {
        let image = Entry::new("a.png", crate::entry::Kind::File);
        let mut b = Budget::new(2, None);
        assert!(b.begin(&image, 100));
        assert!(b.begin(&image, 100));
        assert!(!b.begin(&image, 100));
        let mut b = Budget::new(10, None);
        b.bytes_left = 99;
        assert!(!b.begin(&image, 100));
        assert_eq!(b.attempts_left, 10);
        let mut b = Budget::new(4096, None);
        for _ in 0..PLACEMENT_LIMIT {
            assert!(b.can_draw(1));
            b.placed(1);
        }
        assert!(!b.can_draw(1));
        // Even maximum-size thumbnails fit 256 attempts at the default cap.
        let bytes = crate::kitty::byte_len(320, 240, 56, 12);
        assert!(bytes * 256 < OUTPUT_LIMIT);
    }
    #[test]
    fn source_reader_cannot_seek_or_read_past_validated_length() {
        let mut source = Bounded {
            reader: Cursor::new(b"123456789"),
            len: 5,
            position: 0,
        };
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"12345");
        assert!(source.seek(SeekFrom::Start(6)).is_err());
        assert!(source.seek(SeekFrom::End(-6)).is_err());
        source.seek(SeekFrom::End(-2)).unwrap();
        bytes.clear();
        source.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"45");
    }
    #[test]
    fn misnamed_sources_still_decode_by_content() {
        // A PNG named .jpg: ImageIO (macOS) refuses the content type and the
        // Rust decoders sniff it; elsewhere the Rust decoders read it directly.
        let directory =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/preview-tests");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!("{}-misnamed.jpg", std::process::id()));
        RgbaImage::from_pixel(30, 20, Rgba([200, 30, 30, 255]))
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        let cache = Cache::new(crate::cache::Location::Off, None);
        let image = load(&path, 30, 20, &cache);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(image.unwrap().get_pixel(15, 10), &Rgba([200, 30, 30, 255]));
    }
    #[test]
    fn whole_source_reads_allocate_the_validated_length_once() {
        let data = vec![7_u8; 100_000];
        // Directly, and through the BufReader that decoders receive after format
        // sniffing has already buffered the first bytes.
        let mut direct = Bounded {
            reader: Cursor::new(&data),
            len: 60_000,
            position: 0,
        };
        let mut bytes = Vec::new();
        assert_eq!(direct.read_to_end(&mut bytes).unwrap(), 60_000);
        assert_eq!((bytes.len(), bytes.capacity()), (60_000, 60_000));
        assert_eq!(direct.position, 60_000);
        let mut buffered = BufReader::new(Bounded {
            reader: Cursor::new(&data),
            len: 60_000,
            position: 0,
        });
        buffered.fill_buf().unwrap();
        let mut bytes = Vec::new();
        buffered.read_to_end(&mut bytes).unwrap();
        assert_eq!((bytes.len(), bytes.capacity()), (60_000, 60_000));
        // A partially consumed source reserves only its remainder.
        let mut partial = Bounded {
            reader: Cursor::new(&data),
            len: 60_000,
            position: 0,
        };
        partial.read_exact(&mut [0; 10_000]).unwrap();
        let mut bytes = Vec::new();
        partial.read_to_end(&mut bytes).unwrap();
        assert_eq!((bytes.len(), bytes.capacity()), (50_000, 50_000));
    }
    #[test]
    fn every_exif_orientation_preserves_asymmetric_thumbnail_content() {
        let source = DynamicImage::ImageRgb8(image::RgbImage::from_fn(120, 80, |x, y| {
            image::Rgb([
                if x < 60 { 240 } else { 10 },
                if y < 40 { 240 } else { 10 },
                0,
            ])
        }));
        let mut data = Cursor::new(Vec::new());
        source
            .write_to(&mut data, image::ImageFormat::Jpeg)
            .unwrap();
        for value in 1..=8 {
            let mut exif =
                b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0"
                    .to_vec();
            exif[24] = value;
            let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
            jpeg.extend(((exif.len() + 2) as u16).to_be_bytes());
            jpeg.extend(exif);
            jpeg.extend(&data.get_ref()[2..]);
            let mut full = image::load_from_memory(&jpeg).unwrap();
            full.apply_orientation(Orientation::from_exif(value).unwrap());
            let expected = fit(&full, 24, 16);
            let actual = decode(&jpeg, 24, 16).unwrap();
            // Area sampling reverses fractional edge bins when rotation moves
            // after resizing. Check coverage and overall color error, allowing
            // that small edge difference rather than requiring identical bins.
            assert!(
                actual
                    .pixels()
                    .zip(expected.pixels())
                    .all(|(a, e)| a[3] == e[3])
            );
            let error: u32 = actual
                .as_raw()
                .iter()
                .zip(expected.as_raw())
                .map(|(a, e)| u32::from(a.abs_diff(*e)))
                .sum();
            assert!(
                error < 5 * actual.as_raw().len() as u32,
                "orientation {value}: {error}"
            );
        }
    }

    #[test]
    fn exif_thumbnail_handles_oversized_jpegs_and_rejects_mismatched_aspect() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/preview-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let thumb_img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            160,
            120,
            image::Rgb([20, 210, 40]),
        ));
        let mut thumb_jpeg = Cursor::new(Vec::new());
        thumb_img
            .write_to(&mut thumb_jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        // 6000x4500 = 27 MP (> PIXEL_LIMIT), matching 4:3 aspect with 160x120 thumb.
        let oversized = crate::exif::tests::build_jpeg_with_exif_thumb(
            6000,
            4500,
            thumb_jpeg.get_ref(),
            6,
            false,
        );
        let path = dir.join(format!("{}-oversized-exif.jpg", std::process::id()));
        std::fs::write(&path, &oversized).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        let result = try_exif_thumbnail(&mut file, oversized.len() as u64, 48, 48);
        std::fs::remove_file(&path).unwrap();
        let image = result.expect("oversized JPEG with valid EXIF thumb previews");
        assert_eq!(image.dimensions(), (48, 48));
        // Rotated 90 deg -> portrait 36x48 inside 48x48 -> transparent left margin, green center.
        assert_eq!(image.get_pixel(0, 24)[3], 0);
        assert!(image.get_pixel(24, 24)[1] > 180);

        // 16:9 main SOF with 4:3 thumbnail must be rejected as mismatched/letterboxed.
        let mismatched = crate::exif::tests::build_jpeg_with_exif_thumb(
            3840,
            2160,
            thumb_jpeg.get_ref(),
            1,
            false,
        );
        let path = dir.join(format!("{}-mismatch-exif.jpg", std::process::id()));
        std::fs::write(&path, &mismatched).unwrap();
        let mut file = fs::File::open(&path).unwrap();
        let result = try_exif_thumbnail(&mut file, mismatched.len() as u64, 48, 48);
        std::fs::remove_file(&path).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn premultiplied_canvas_matches_straight_canvas() {
        let straight = RgbaImage::from_fn(24, 16, |x, y| {
            let a = ((x * 11 + y * 13) % 256) as u8;
            Rgba([(x * 9) as u8, (y * 15) as u8, 120, a])
        });
        let mut premul = Vec::with_capacity(24 * 16 * 4);
        for p in straight.pixels() {
            let a = u32::from(p[3]);
            premul.push(((u32::from(p[0]) * a + 127) / 255) as u8);
            premul.push(((u32::from(p[1]) * a + 127) / 255) as u8);
            premul.push(((u32::from(p[2]) * a + 127) / 255) as u8);
            premul.push(p[3]);
        }
        let a = canvas(&straight, 32, 24);
        let b = canvas_premultiplied(24, 16, &premul, 32, 24);
        for (pa, pb) in a.as_raw().iter().zip(b.as_raw()) {
            assert!(pa.abs_diff(*pb) <= 1, "{pa} vs {pb}");
        }
    }
}
