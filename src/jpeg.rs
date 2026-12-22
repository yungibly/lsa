//! One-eighth-scale JPEG decoding for thumbnails. Each 8×8 block's DC
//! coefficient is that block's average, so the DC values alone form an exact
//! box-filtered image at 1/8 size. AC coefficients are skipped in the bit
//! stream (in progressive files, whole scans of them), and no block is ever
//! transformed: memory is a few bytes per 64 source pixels.
//!
//! Anything unusual or damaged returns `None`; the full decoder then decides.
use image::{RgbImage, metadata::Orientation};

/// 268 megapixels, which need at most 26 MiB of block averages.
const MAX_PIXELS: usize = 1 << 28;
const FAST_BITS: u32 = 11;
/// Set on a table entry that ends the block; other entries advance by at most 32.
const END: u16 = 0x8000;
/// Low DC bits a progressive first scan may leave to later ones.
const MAX_DC_SHIFT: u8 = 2;

pub struct Reduced {
    pub image: RgbImage,
    pub orientation: Orientation,
}

/// Decode at 1/8 scale if `accept` agrees to the reduced dimensions and
/// orientation, which it sees before any pixel work.
pub fn reduced(data: &[u8], accept: impl FnOnce(u32, u32, Orientation) -> bool) -> Option<Reduced> {
    let mut source = Source {
        orientation: Orientation::NoTransforms,
        frame: None,
        jfif: false,
        adobe: None,
    };
    // A progressive file that ends early still has a picture once every
    // component's first scan is in.
    let _ = source.read(data, accept);
    let frame = source.frame.filter(|f| f.has_every_component())?;
    Some(Reduced {
        image: frame.rgb(source.jfif, source.adobe)?,
        orientation: source.orientation,
    })
}

struct Source {
    orientation: Orientation,
    frame: Option<Frame>,
    jfif: bool,
    adobe: Option<u8>,
}

impl Source {
    /// Read until nothing further would change the thumbnail.
    fn read(
        &mut self,
        data: &[u8],
        accept: impl FnOnce(u32, u32, Orientation) -> bool,
    ) -> Option<()> {
        let mut accept = Some(accept);
        let mut pos = 2;
        if !data.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let mut quant = [0_u16; 4];
        let mut dc_tables: [Option<Box<Table>>; 4] = Default::default();
        let mut ac_tables: [Option<Box<Table>>; 4] = Default::default();
        let mut restart = 0;
        loop {
            if crate::preview::expired() {
                return None;
            }
            pos = next_marker(data, pos)?;
            let marker = data[pos - 1];
            // Standalone markers carry no length. A second image or an end
            // leaves nothing further to read.
            match marker {
                0x01 | 0xd0..=0xd7 => continue,
                0xd8 | 0xd9 => return None,
                _ => {}
            }
            let length = usize::from(be16(data, pos)?);
            let body = data.get(pos + 2..pos.checked_add(length)?)?;
            pos += length;
            match marker {
                0xdb => quantization(body, &mut quant)?,
                0xc4 => {
                    let progressive = self.frame.as_ref().is_some_and(|f| f.progressive);
                    huffman(body, progressive, &mut dc_tables, &mut ac_tables)?;
                }
                0xdd => restart = usize::from(be16(body, 0)?),
                0xe0 => self.jfif |= body.starts_with(b"JFIF\0"),
                0xe1 => {
                    if let Some(exif) = body.strip_prefix(b"Exif\0\0") {
                        self.orientation =
                            Orientation::from_exif_chunk(exif).unwrap_or(Orientation::NoTransforms);
                    }
                }
                0xee if body.starts_with(b"Adobe") => self.adobe = body.get(11).copied(),
                // Baseline, extended sequential and progressive Huffman frames.
                0xc0..=0xc2 => {
                    if self.frame.is_some() {
                        return None;
                    }
                    let new = Frame::new(body, marker == 0xc2)?;
                    let (width, height) = new.reduced_dimensions();
                    if !accept.take()?(width as u32, height as u32, self.orientation) {
                        return None;
                    }
                    self.frame = Some(new);
                }
                // Lossless, hierarchical and arithmetic-coded frames.
                0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => return None,
                0xda => {
                    let frame = self.frame.as_mut()?;
                    pos = frame.scan(body, data, pos, &quant, &dc_tables, &ac_tables, restart)?;
                    if frame.components.iter().all(Component::settled) {
                        return Some(());
                    }
                }
                _ => {}
            }
        }
    }
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]))
}

/// Position after the next marker code at or beyond `pos`, skipping entropy-
/// coded data, stuffed bytes and fill bytes.
fn next_marker(data: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        pos += data.get(pos..)?.iter().position(|&b| b == 0xff)? + 1;
        match data.get(pos)? {
            0x00 => pos += 1,
            0xff => {}
            _ => return Some(pos + 1),
        }
    }
}

/// Only each table's first (DC) step matters.
fn quantization(mut body: &[u8], quant: &mut [u16; 4]) -> Option<()> {
    while let Some(&spec) = body.first() {
        let wide = spec >> 4;
        let slot = quant.get_mut(usize::from(spec & 15))?;
        *slot = match wide {
            0 => u16::from(*body.get(1)?),
            1 => be16(body, 1)?,
            _ => return None,
        };
        body = body.get(1 + 64 * (1 + usize::from(wide))..)?;
    }
    Some(())
}

fn huffman(
    mut body: &[u8],
    progressive: bool,
    dc: &mut [Option<Box<Table>>; 4],
    ac: &mut [Option<Box<Table>>; 4],
) -> Option<()> {
    while let Some(&spec) = body.first() {
        let counts = body.get(1..17)?;
        let total: usize = counts.iter().map(|&n| usize::from(n)).sum();
        let symbols = body.get(17..17 + total)?;
        let (class, slot) = (spec >> 4, usize::from(spec & 15));
        match class {
            0 => *dc.get_mut(slot)? = Some(Table::new(counts, symbols, false)?),
            // Progressive scans that use AC tables are never decoded.
            1 if progressive => {}
            1 => *ac.get_mut(slot)? = Some(Table::new(counts, symbols, true)?),
            _ => return None,
        }
        body = &body[17 + total..];
    }
    Some(())
}

/// Entries pack the bits to consume (low byte) with what they mean: a DC
/// difference's size, or how far an AC symbol advances through its block.
/// AC lengths include the coefficient's own bits, which are never looked at.
struct Table {
    fast: [u16; 1 << FAST_BITS],
    /// As `fast`, but covering two AC symbols where both codes fit the lookup.
    /// An ending pair still records its first symbol's advance.
    pairs: [u16; 1 << FAST_BITS],
    /// First code past each length, left-aligned to 16 bits.
    limit: [u32; 17],
    offset: [i32; 17],
    entries: Vec<u16>,
}

impl Table {
    fn new(counts: &[u8], symbols: &[u8], ac: bool) -> Option<Box<Self>> {
        let mut table = Box::new(Self {
            fast: [0; 1 << FAST_BITS],
            pairs: [0; 1 << FAST_BITS],
            limit: [0; 17],
            offset: [0; 17],
            entries: Vec::with_capacity(symbols.len()),
        });
        let mut code = 0_u32;
        let mut code_bits = [0_u8; 1 << FAST_BITS];
        for length in 1..=16_u32 {
            let count = u32::from(counts[length as usize - 1]);
            if code + count > 1 << length {
                return None;
            }
            table.offset[length as usize] = table.entries.len() as i32 - code as i32;
            for _ in 0..count {
                let symbol = symbols[table.entries.len()];
                let entry = if ac {
                    ac_entry(length as u16, symbol)
                } else if symbol <= 11 {
                    length as u16 | u16::from(symbol) << 8
                } else {
                    return None;
                };
                table.entries.push(entry);
                if length <= FAST_BITS {
                    let shift = FAST_BITS - length;
                    let start = (code << shift) as usize;
                    table.fast[start..start + (1 << shift)].fill(entry);
                    code_bits[start..start + (1 << shift)].fill(length as u8);
                }
                code += 1;
            }
            table.limit[length as usize] = code << (16 - length);
            code <<= 1;
        }
        if ac {
            for at in 0..1 << FAST_BITS {
                let first = table.fast[at];
                let used = u32::from(first & 0xff);
                table.pairs[at] = first;
                if first & END == 0 && (1..FAST_BITS).contains(&used) {
                    let next = (at << used) & ((1 << FAST_BITS) - 1);
                    if (1..=FAST_BITS - used).contains(&u32::from(code_bits[next])) {
                        // Bit counts, advances and the end flag never overlap.
                        table.pairs[at] = first + table.fast[next];
                    }
                }
            }
        }
        Some(table)
    }

    #[inline(always)]
    fn entry(&self, bits: &Bits) -> Option<u16> {
        let entry = self.fast[(bits.window >> (64 - FAST_BITS)) as usize];
        if entry != 0 {
            return Some(entry);
        }
        self.long_entry((bits.window >> 48) as u32)
    }

    #[cold]
    fn long_entry(&self, code: u32) -> Option<u16> {
        let length = (FAST_BITS as usize + 1..=16).find(|&n| code < self.limit[n])?;
        let index = (code >> (16 - length)) as i32 + self.offset[length];
        self.entries.get(usize::try_from(index).ok()?).copied()
    }
}

fn ac_entry(length: u16, symbol: u8) -> u16 {
    let (run, size) = (u16::from(symbol >> 4), u16::from(symbol & 15));
    match (run, size) {
        (15, 0) => length | 16 << 8,
        (_, 0) => length | END,
        _ => (length + size) | (run + 1) << 8,
    }
}

/// Entropy-coded bits, most significant first, with stuffed bytes removed.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    window: u64,
    /// Valid bits in the window; negative once a scan reads past its data.
    left: i32,
}

impl Bits<'_> {
    /// Leave at least 57 valid bits, or every remaining bit before a marker.
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(chunk) = self.data.get(self.pos..self.pos + 8)
            && (0..=56).contains(&self.left)
        {
            let word = u64::from_be_bytes(chunk.try_into().unwrap());
            let inverted = !word;
            let no_ff =
                inverted.wrapping_sub(0x0101_0101_0101_0101) & !inverted & 0x8080_8080_8080_8080
                    == 0;
            if no_ff {
                // Bits below `left` repeat what the next refill will read there.
                self.window |= word >> self.left;
                let bytes = (63 - self.left) >> 3;
                self.pos += bytes as usize;
                self.left += bytes * 8;
                return;
            }
        }
        self.refill_slowly();
    }

    fn refill_slowly(&mut self) {
        while (0..=56).contains(&self.left) {
            let Some(&byte) = self.data.get(self.pos) else {
                return;
            };
            if byte == 0xff {
                if self.data.get(self.pos + 1) != Some(&0) {
                    return;
                }
                self.pos += 1;
            }
            self.pos += 1;
            self.window |= u64::from(byte) << (56 - self.left);
            self.left += 8;
        }
    }

    #[inline(always)]
    fn skip(&mut self, bits: u32) {
        self.window <<= bits;
        self.left -= bits as i32;
    }

    /// Discard padding and step over the expected restart marker.
    fn restart(&mut self) -> Option<()> {
        self.refill();
        if !(0..8).contains(&self.left) {
            return None;
        }
        while self.data.get(self.pos + 1) == Some(&0xff) {
            self.pos += 1;
        }
        if self.data.get(self.pos) != Some(&0xff)
            || !matches!(self.data.get(self.pos + 1), Some(0xd0..=0xd7))
        {
            return None;
        }
        self.pos += 2;
        self.window = 0;
        self.left = 0;
        Some(())
    }
}

struct Component {
    id: u8,
    h: usize,
    v: usize,
    quant: usize,
    /// Blocks per row including MCU padding.
    stride: usize,
    /// Blocks covering the image, used when a scan holds only this component.
    blocks: (usize, usize),
    /// Quantized DC coefficients: each block's average, in units of `step` / 8.
    dc: Vec<i16>,
    step: i32,
    /// Low bits of `dc` still missing; none known before the first scan.
    missing: Option<u8>,
}

impl Component {
    /// Whether the thumbnail would not visibly gain from later scans: what is
    /// missing amounts to at most half a level.
    fn settled(&self) -> bool {
        self.missing
            .is_some_and(|bits| ((1 << bits) - 1) * self.step <= 8)
    }

    #[inline(always)]
    fn sample(&self, at: usize) -> u8 {
        // Rounding plus the midpoint of any missing precision.
        let bias = 4 + ((1 << self.missing.unwrap_or(0)) - 1) * i64::from(self.step) / 2;
        // The DC term is eight times the block's mean, offset by 128.
        let mean = (i64::from(self.dc[at]) * i64::from(self.step) + bias) >> 3;
        (mean + 128).clamp(0, 255) as u8
    }
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    h_max: usize,
    v_max: usize,
    mcus: (usize, usize),
    components: Vec<Component>,
}

struct Plan<'a> {
    component: usize,
    /// None in a scan that only adds one more bit to each coefficient.
    dc: Option<&'a Table>,
    /// None in progressive files, whose DC scans hold nothing else.
    ac: Option<&'a Table>,
    shift: u8,
    previous: i32,
}

impl Frame {
    fn new(body: &[u8], progressive: bool) -> Option<Self> {
        let (height, width) = (usize::from(be16(body, 1)?), usize::from(be16(body, 3)?));
        let count = usize::from(*body.get(5)?);
        if body[0] != 8 || !(1..=MAX_PIXELS).contains(&(width * height)) || !matches!(count, 1 | 3)
        {
            return None;
        }
        let specs = body.get(6..6 + 3 * count)?.as_chunks::<3>().0;
        // Sampling factors of a lone component have no effect.
        let factors = |spec: &[u8; 3]| match count {
            1 => (1, 1),
            _ => (usize::from(spec[1] >> 4), usize::from(spec[1] & 15)),
        };
        if specs.iter().any(|s| {
            let (h, v) = factors(s);
            !(1..=4).contains(&h) || !(1..=4).contains(&v) || s[2] > 3
        }) {
            return None;
        }
        let h_max = specs.iter().map(|s| factors(s).0).max()?;
        let v_max = specs.iter().map(|s| factors(s).1).max()?;
        let mcus = (width.div_ceil(8 * h_max), height.div_ceil(8 * v_max));
        let components = specs
            .iter()
            .map(|spec| {
                let (h, v) = factors(spec);
                Component {
                    id: spec[0],
                    h,
                    v,
                    quant: usize::from(spec[2]),
                    stride: mcus.0 * h,
                    blocks: (
                        (width * h).div_ceil(h_max).div_ceil(8),
                        (height * v).div_ceil(v_max).div_ceil(8),
                    ),
                    dc: vec![0; mcus.0 * h * mcus.1 * v],
                    step: 0,
                    missing: None,
                }
            })
            .collect();
        Some(Self {
            width,
            height,
            progressive,
            h_max,
            v_max,
            mcus,
            components,
        })
    }

    fn has_every_component(&self) -> bool {
        self.components.iter().all(|c| c.missing.is_some())
    }

    fn reduced_dimensions(&self) -> (usize, usize) {
        (self.width.div_ceil(8), self.height.div_ceil(8))
    }

    /// Decode or skip one scan, returning the position where its data ended.
    #[allow(clippy::too_many_arguments)]
    fn scan(
        &mut self,
        body: &[u8],
        data: &[u8],
        pos: usize,
        quant: &[u16; 4],
        dc_tables: &[Option<Box<Table>>; 4],
        ac_tables: &[Option<Box<Table>>; 4],
        restart: usize,
    ) -> Option<usize> {
        let count = usize::from(*body.first()?);
        let specs = body.get(1..1 + 2 * count)?.as_chunks::<2>().0;
        let &[start, _, approximation] = body.get(1 + 2 * count..4 + 2 * count)? else {
            return None;
        };
        let (high, low) = match self.progressive {
            true if start != 0 => return Some(pos),
            true => (approximation >> 4, approximation & 15),
            false => (0, 0),
        };
        if low > MAX_DC_SHIFT {
            return None;
        }
        let mut plans = Vec::with_capacity(count);
        for spec in specs {
            let index = self.components.iter().position(|c| c.id == spec[0])?;
            let component = &mut self.components[index];
            if plans.iter().any(|p: &Plan| p.component == index) {
                return None;
            }
            let refines = high > 0;
            if refines {
                // Each later scan supplies exactly the next lower bit.
                if component.missing != Some(high) || low != high - 1 {
                    return None;
                }
            } else {
                if component.missing.is_some() {
                    return None;
                }
                component.step = i32::from(quant[component.quant]);
                if component.step == 0 {
                    return None;
                }
            }
            plans.push(Plan {
                component: index,
                dc: if refines {
                    None
                } else {
                    Some(dc_tables.get(usize::from(spec[1] >> 4))?.as_deref()?)
                },
                ac: if self.progressive {
                    None
                } else {
                    Some(ac_tables.get(usize::from(spec[1] & 15))?.as_deref()?)
                },
                shift: low,
                previous: 0,
            });
        }
        let mut bits = Bits {
            data,
            pos,
            window: 0,
            left: 0,
        };
        let (columns, rows) = match plans.as_slice() {
            [] => return None,
            [only] => self.components[only.component].blocks,
            _ => self.mcus,
        };
        let single = plans.len() == 1;
        let mut until_restart = restart;
        for y in 0..rows {
            if crate::preview::expired() {
                return None;
            }
            for x in 0..columns {
                if restart > 0 {
                    if until_restart == 0 {
                        bits.restart()?;
                        for plan in &mut plans {
                            plan.previous = 0;
                        }
                        until_restart = restart;
                    }
                    until_restart -= 1;
                }
                for plan in &mut plans {
                    let component = &mut self.components[plan.component];
                    let (h, v) = if single {
                        (1, 1)
                    } else {
                        (component.h, component.v)
                    };
                    for by in 0..v {
                        for bx in 0..h {
                            let at = (y * v + by) * component.stride + x * h + bx;
                            plan.block(&mut bits, &mut component.dc[at])?;
                        }
                    }
                }
            }
        }
        for plan in &plans {
            self.components[plan.component].missing = Some(low);
        }
        Some(bits.pos)
    }

    fn rgb(&self, jfif: bool, adobe: Option<u8>) -> Option<RgbImage> {
        let (width, height) = self.reduced_dimensions();
        let mut out = vec![0; width * height * 3];
        let ids: Vec<u8> = self.components.iter().map(|c| c.id).collect();
        // The same rules libjpeg applies.
        let stored_rgb = !jfif
            && match adobe {
                Some(transform) => transform == 0,
                None => ids == *b"RGB",
            };
        for (y, line) in out.chunks_exact_mut(width * 3).enumerate() {
            let row = |c: &Component| {
                let start = y * c.v / self.v_max * c.stride;
                (start, c.h)
            };
            if let [gray] = self.components.as_slice() {
                let (start, _) = row(gray);
                for (x, pixel) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    *pixel = [gray.sample(start + x); 3];
                }
                continue;
            }
            let [a, b, c] = self.components.as_slice() else {
                return None;
            };
            let (a_row, b_row, c_row) = (row(a), row(b), row(c));
            for (x, pixel) in line.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let at = |plane: &Component, (start, h): (usize, usize)| {
                    plane.sample(start + x * h / self.h_max)
                };
                let values = [at(a, a_row), at(b, b_row), at(c, c_row)];
                *pixel = if stored_rgb { values } else { ycbcr(values) };
            }
        }
        RgbImage::from_raw(width as u32, height as u32, out)
    }
}

impl Plan<'_> {
    /// Read one block's DC coefficient and step over the rest of the block.
    #[inline(always)]
    fn block(&mut self, bits: &mut Bits, value: &mut i16) -> Option<()> {
        bits.refill();
        let Some(dc) = self.dc else {
            *value |= ((bits.window >> 63) as i16) << self.shift;
            bits.skip(1);
            return (bits.left >= 0).then_some(());
        };
        let entry = dc.entry(bits)?;
        bits.skip(u32::from(entry & 0xff));
        let size = u32::from(entry >> 8);
        if size > 0 {
            let raw = (bits.window >> (64 - size)) as i32;
            // Values with a leading zero bit are negative.
            let negative = raw >> (size - 1) == 0;
            self.previous += raw - if negative { (1 << size) - 1 } else { 0 };
            bits.skip(size);
        }
        if let Some(ac) = self.ac {
            let mut index = 1;
            while index < 64 {
                if bits.left < 32 {
                    bits.refill();
                }
                let pair = ac.pairs[(bits.window >> (64 - FAST_BITS)) as usize];
                let next = index + (pair >> 8 & 0x7f);
                // A pair may span two blocks; near the end, take one symbol.
                let entry = if pair != 0 && next < 64 {
                    pair
                } else {
                    ac.entry(bits)?
                };
                bits.skip(u32::from(entry & 0xff));
                if entry & END != 0 {
                    break;
                }
                index += entry >> 8;
            }
            if index > 64 {
                return None;
            }
        }
        *value = i16::try_from(self.previous << self.shift).ok()?;
        (bits.left >= 0).then_some(())
    }
}

fn ycbcr([y, cb, cr]: [u8; 3]) -> [u8; 3] {
    let (y, cb, cr) = (
        i32::from(y) << 16 | 1 << 15,
        i32::from(cb) - 128,
        i32::from(cr) - 128,
    );
    [
        y + 91_881 * cr,
        y - 22_554 * cb - 46_802 * cr,
        y + 116_130 * cb,
    ]
    .map(|v| (v >> 16).clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat, imageops::FilterType};

    const FIXTURES: [(&str, &[u8]); 4] = [
        (
            "progressive-420",
            include_bytes!("../tests/fixtures/progressive-420.jpg"),
        ),
        (
            "restart-422",
            include_bytes!("../tests/fixtures/restart-422.jpg"),
        ),
        ("odd-420", include_bytes!("../tests/fixtures/odd-420.jpg")),
        (
            "stored-rgb",
            include_bytes!("../tests/fixtures/stored-rgb.jpg"),
        ),
    ];

    fn any(_: u32, _: u32, _: Orientation) -> bool {
        true
    }

    /// Largest channel difference at thumbnail size, where halved chroma
    /// resolution no longer matters. Partial blocks at the edges are left out:
    /// they would shift one image against the other by a fraction of a pixel.
    fn difference(reduced: &RgbImage, full: &DynamicImage) -> u8 {
        let (w, h) = (full.width() / 16 * 2, full.height() / 16 * 2);
        let small = |image: &DynamicImage, scale: u32| {
            image
                .crop_imm(0, 0, w * scale, h * scale)
                .resize_exact(38, 25, FilterType::Triangle)
                .into_rgb8()
                .into_raw()
        };
        small(&DynamicImage::ImageRgb8(reduced.clone()), 1)
            .iter()
            .zip(small(full, 8))
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap()
    }

    fn gradient(width: u32, height: u32) -> RgbImage {
        RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([
                (x * 255 / width) as u8,
                (y * 255 / height) as u8,
                ((x + y) * 255 / (width + height)) as u8,
            ])
        })
    }

    fn encode(image: DynamicImage) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn matches_the_full_decoder_across_layouts() {
        for (name, bytes) in FIXTURES {
            let result = reduced(bytes, any).expect(name).image;
            assert_eq!(result.dimensions(), (77, 51), "{name}");
            let full = image::load_from_memory(bytes).unwrap();
            // Subsampled chroma has fewer averages than luma, so compare those
            // only after shrinking; brightness must match block by block.
            let worst = difference(&result, &full);
            assert!(worst <= 4, "{name}: {worst}");
            let luma = |p: &image::Rgb<u8>| {
                (299 * u32::from(p[0]) + 587 * u32::from(p[1]) + 114 * u32::from(p[2])) / 1000
            };
            let full = full.into_rgb8();
            for (x, y) in (0..50).flat_map(|y| (0..76).map(move |x| (x, y))) {
                let block = image::imageops::crop_imm(&full, x * 8, y * 8, 8, 8).to_image();
                let mean = block.pixels().map(luma).sum::<u32>() / 64;
                let sample = luma(result.get_pixel(x, y));
                assert!(
                    mean.abs_diff(sample) <= 3,
                    "{name} {x},{y}: {mean} {sample}"
                );
            }
        }
        for (width, height) in [(1, 1), (7, 300), (8, 8), (640, 9), (333, 217)] {
            let image = DynamicImage::ImageRgb8(gradient(width, height));
            for image in [image.clone(), image.grayscale()] {
                let bytes = encode(image);
                let result = reduced(&bytes, any).unwrap().image;
                assert_eq!(result.dimensions(), (width.div_ceil(8), height.div_ceil(8)));
                if width > 300 && height > 200 {
                    let full = image::load_from_memory(&bytes).unwrap();
                    assert!(difference(&result, &full) <= 4);
                }
            }
        }
    }

    /// One scan per component, with chroma at half resolution: assembled from
    /// separately encoded gray planes, which share the encoder's fixed tables.
    #[test]
    fn separate_component_scans_decode_like_interleaved_ones() {
        let (width, height) = (333_u32, 217_u32);
        let plane = |w: u32, h: u32, f: &dyn Fn(u32, u32) -> u8| {
            encode(DynamicImage::ImageLuma8(image::GrayImage::from_fn(
                w,
                h,
                |x, y| image::Luma([f(x, y)]),
            )))
        };
        let planes = [
            plane(width, height, &|x, _| (40 + x * 160 / width) as u8),
            plane(width.div_ceil(2), height.div_ceil(2), &|_, y| {
                90 + y as u8 / 2
            }),
            plane(width.div_ceil(2), height.div_ceil(2), &|_, _| 160),
        ];
        let segment = |data: &[u8], code: u8| {
            let mut pos = 2;
            loop {
                pos = next_marker(data, pos).unwrap();
                if data[pos - 1] == code {
                    return pos - 2;
                }
                pos += usize::from(be16(data, pos).unwrap());
            }
        };
        let frame = segment(&planes[0], 0xc0);
        let scan = segment(&planes[0], 0xda);
        let after_frame = frame + 2 + usize::from(be16(&planes[0], frame + 2).unwrap());
        let mut bytes = planes[0][..frame].to_vec();
        bytes.extend([0xff, 0xc0, 0, 17, 8]);
        bytes.extend((height as u16).to_be_bytes());
        bytes.extend((width as u16).to_be_bytes());
        bytes.extend([3, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0]);
        bytes.extend(&planes[0][after_frame..scan]);
        for (id, plane) in (1..).zip(&planes) {
            let start = segment(plane, 0xda);
            let mut data = plane[start..plane.len() - 2].to_vec();
            data[5] = id;
            bytes.extend(data);
        }
        bytes.extend([0xff, 0xd9]);
        let result = reduced(&bytes, any).unwrap().image;
        assert_eq!(result.dimensions(), (42, 28));
        for (x, y) in [(2, 2), (20, 14), (39, 25)] {
            let luma = 40 + (x * 8 + 4) * 160 / width;
            let expected = ycbcr([luma as u8, 90 + (y * 4 + 2) as u8 / 2, 160]);
            let pixel = result.get_pixel(x, y).0;
            for (a, b) in pixel.iter().zip(expected) {
                assert!(a.abs_diff(b) <= 4, "{pixel:?} {expected:?}");
            }
        }
    }

    #[test]
    fn coarse_progressive_files_keep_their_colors() {
        let bytes = include_bytes!("../tests/fixtures/progressive-coarse.jpg");
        let full = image::load_from_memory(bytes).unwrap().into_rgb8();
        let worst = |bytes: &[u8]| {
            let image = reduced(bytes, any).unwrap().image;
            // Block centers away from the color edges, which quantization blurs.
            [(4, 4), (28, 4), (4, 20), (28, 20)]
                .into_iter()
                .flat_map(|(x, y)| {
                    let expected = full.get_pixel(x * 8 + 4, y * 8 + 4).0;
                    let pixel = image.get_pixel(x, y).0;
                    std::array::from_fn::<_, 3, _>(|i| pixel[i].abs_diff(expected[i]))
                })
                .max()
                .unwrap()
        };
        assert!(worst(bytes) <= 1, "{}", worst(bytes));
        // Cut off before the scan that completes the averages, the picture is
        // still there, only less exact.
        let mut scans = bytes
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w == b"\xff\xda");
        let second = scans.nth(1).unwrap().0;
        assert!((2..=20).contains(&worst(&bytes[..second])));
    }

    #[test]
    fn declined_sources_are_not_decoded() {
        let mut seen = None;
        let result = reduced(FIXTURES[2].1, |w, h, orientation| {
            seen = Some((w, h, orientation));
            false
        });
        assert!(result.is_none());
        assert_eq!(seen, Some((77, 51, Orientation::NoTransforms)));
    }

    #[test]
    fn huge_dimensions_and_missing_data_fail_without_large_work() {
        // A tiny file claiming the largest accepted frame, then one past it.
        let bytes = encode(DynamicImage::ImageLuma8(image::GrayImage::new(8, 8)));
        let frame = bytes
            .windows(2)
            .position(|pair| pair == [0xff, 0xc0])
            .unwrap();
        for side in [16_384_u16, 16_385, u16::MAX] {
            let mut huge = bytes.clone();
            huge[frame + 5..frame + 7].copy_from_slice(&side.to_be_bytes());
            huge[frame + 7..frame + 9].copy_from_slice(&side.to_be_bytes());
            assert!(reduced(&huge, any).is_none());
        }
        for (name, bytes) in FIXTURES {
            for keep in [0, 1, 2, 20, 200, bytes.len() / 8] {
                assert!(reduced(&bytes[..keep], any).is_none(), "{name} {keep}");
            }
        }
    }

    #[test]
    fn damaged_sources_never_panic() {
        let mut state = 0x9e37_79b9_u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as usize
        };
        for (_, bytes) in FIXTURES {
            // Most damage lands in the headers, where the structure is.
            for i in 0..600 {
                let mut damaged = bytes.to_vec();
                for _ in 0..1 + random() % 3 {
                    let range = if i % 4 == 0 { damaged.len() } else { 700 };
                    let at = random() % range;
                    damaged[at] = random() as u8;
                }
                let _ = reduced(&damaged, any);
            }
        }
    }
}
