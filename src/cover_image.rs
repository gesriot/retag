use std::io::Cursor;
use std::panic::{catch_unwind, resume_unwind};
use flate2::{Decompress, FlushDecompress, Status};

const MAX_PIXELS: usize = 16 * 1024 * 1024;
const MAX_DIMENSION: usize = 16_384;
const TOO_LARGE: &str = "Изображение слишком большое для безопасного декодирования";
const INVALID_PNG: &str = "PNG повреждён или обрезан – выберите исправное изображение";
const INVALID_JPEG: &str = "JPEG повреждён или обрезан – выберите исправное изображение";
pub(crate) const MAX_PREVIEW_FILE_BYTES: usize = 8 * 1024 * 1024;

pub(crate) fn preview_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        _ => None,
    }
}

fn bounded_pixels(width: usize, height: usize) -> Result<usize, &'static str> {
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return Err(TOO_LARGE);
    }
    width.checked_mul(height).filter(|pixels| *pixels <= MAX_PIXELS).ok_or(TOO_LARGE)
}

pub(crate) fn validate_png(bytes: &[u8]) -> Result<(), &'static str> {
    let mut options = png::DecodeOptions::default();
    options.set_ignore_checksums(false);
    options.set_skip_ancillary_crc_failures(false);
    // Metadata is kept as-is. It does not need to be inflated to validate pixels.
    options.set_ignore_text_chunk(true);
    options.set_ignore_iccp_chunk(true);
    let mut decoder = png::Decoder::new_with_options(Cursor::new(bytes), options);
    decoder.set_limits(png::Limits { bytes: 16 * 1024 * 1024 });
    let header = decoder.read_header_info().map_err(|_| INVALID_PNG)?;
    let pixels = bounded_pixels(header.width as usize, header.height as usize)?;
    let palette = check_png_streams(bytes, header, pixels)?;
    let depth = header.bit_depth as usize;
    let indexed = header.color_type == png::ColorType::Indexed;
    let mut reader = decoder.read_info().map_err(|_| INVALID_PNG)?;
    let frames = match reader.info().animation_control {
        Some(animation) if animation.num_frames > 0 => usize::try_from(animation.num_frames)
            .ok().and_then(|count| count.checked_add(usize::from(reader.info().frame_control.is_none())))
            .ok_or(TOO_LARGE)?,
        Some(_) => return Err(INVALID_PNG),
        None => 1,
    };
    if frames > MAX_PIXELS / pixels {
        return Err(TOO_LARGE);
    }
    let mut decoded = vec![0; reader.output_buffer_size().ok_or(TOO_LARGE)?];
    for _ in 0..frames {
        let frame = reader.next_frame(&mut decoded).map_err(|_| INVALID_PNG)?;
        if indexed {
            let mask = (1usize << depth) - 1;
            // With identity transforms the reconstructed scanlines keep packed indices.
            for row in decoded[..frame.buffer_size()].chunks_exact(frame.line_size) {
                for pixel in 0..frame.width as usize {
                    let bit = pixel * depth;
                    let color = (usize::from(row[bit / 8]) >> (8 - depth - bit % 8)) & mask;
                    if color >= palette {
                        return Err(INVALID_PNG);
                    }
                }
            }
        }
    }
    reader.finish().map_err(|_| INVALID_PNG)
}

// The PNG decoder checks CRCs, filters and interlacing. Its high-level reader
// can finish once it has enough pixels. Check each underlying zlib stream as
// well, using a fixed buffer and requiring its trailer and exact output size.
fn check_png_streams(bytes: &[u8], ihdr: &png::Info<'_>, pixels: usize) -> Result<usize, &'static str> {
    let mut chunks = bytes.strip_prefix(b"\x89PNG\r\n\x1A\n").ok_or(INVALID_PNG)?;
    let mut palette = 0;
    let mut stream = None::<PngStream>;
    let mut frame_rect = None;
    let mut default_seen = false;
    let mut previous_idat = false;
    let mut animation_frames = None;
    let mut frames_seen = 0;
    let mut buffer = [0; 16 * 1024];
    loop {
        let header = chunks.get(..8).ok_or(INVALID_PNG)?;
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = len.checked_add(12).ok_or(INVALID_PNG)?;
        let (chunk, rest) = chunks.split_at_checked(end).ok_or(INVALID_PNG)?;
        let data = &chunk[8..8 + len];
        let kind = &header[4..];
        match kind {
            b"PLTE" => {
                if default_seen || palette != 0 || len == 0 || len % 3 != 0 || len > 768
                    || matches!(ihdr.color_type, png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha)
                {
                    return Err(INVALID_PNG);
                }
                palette = len / 3;
                if ihdr.color_type == png::ColorType::Indexed && palette > 1 << (ihdr.bit_depth as usize) {
                    return Err(INVALID_PNG);
                }
            }
            b"acTL" => {
                if len != 8 || default_seen || animation_frames.is_some() {
                    return Err(INVALID_PNG);
                }
                let count = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
                if count == 0 {
                    return Err(INVALID_PNG);
                }
                if count > MAX_PIXELS / pixels {
                    return Err(TOO_LARGE);
                }
                animation_frames = Some(count);
            }
            b"fcTL" => {
                if len != 26 || frame_rect.is_some() || frames_seen >= animation_frames.ok_or(INVALID_PNG)? {
                    return Err(INVALID_PNG);
                }
                finish_png_stream(stream.take())?;
                let field = |offset| u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap());
                let (width, height, x, y) = (field(4), field(8), field(12), field(16));
                if width == 0 || height == 0 || x.checked_add(width).is_none_or(|end| end > ihdr.width)
                    || y.checked_add(height).is_none_or(|end| end > ihdr.height)
                    || (!default_seen && (width, height) != ihdr.size())
                {
                    return Err(INVALID_PNG);
                }
                frame_rect = Some((width, height));
                frames_seen += 1;
            }
            b"IDAT" => {
                if default_seen && !previous_idat {
                    return Err(INVALID_PNG);
                }
                if !default_seen {
                    if ihdr.color_type == png::ColorType::Indexed && palette == 0 {
                        return Err(INVALID_PNG);
                    }
                    frame_rect.take();
                    stream = Some(PngStream::new(ihdr, ihdr.size()));
                    default_seen = true;
                }
                stream.as_mut().ok_or(INVALID_PNG)?.feed(data, &mut buffer)?;
            }
            b"fdAT" => {
                if !default_seen || animation_frames.is_none() || frames_seen == 0 {
                    return Err(INVALID_PNG);
                }
                if let Some(size) = frame_rect.take() {
                    stream = Some(PngStream::new(ihdr, size));
                } else if stream.as_ref().is_none_or(|stream| stream.is_default) {
                    return Err(INVALID_PNG);
                }
                let current = stream.as_mut().ok_or(INVALID_PNG)?;
                current.is_default = false;
                current.feed(data.get(4..).ok_or(INVALID_PNG)?, &mut buffer)?;
            }
            b"IEND" => {
                if len != 0 || !rest.is_empty() || !default_seen || frame_rect.is_some()
                    || animation_frames.is_some_and(|count| count != frames_seen)
                {
                    return Err(INVALID_PNG);
                }
                finish_png_stream(stream)?;
                return Ok(palette);
            }
            _ => {}
        }
        previous_idat = kind == b"IDAT";
        chunks = rest;
    }
}

fn finish_png_stream(stream: Option<PngStream>) -> Result<(), &'static str> {
    if stream.is_some_and(|stream| !stream.finished || stream.decoder.total_out() != stream.expected) {
        return Err(INVALID_PNG);
    }
    Ok(())
}

struct PngStream {
    decoder: Decompress,
    expected: u64,
    finished: bool,
    is_default: bool,
}

impl PngStream {
    fn new(ihdr: &png::Info<'_>, (width, height): (u32, u32)) -> Self {
        const ADAM7: [(u32, u32, u32, u32); 7] = [
            (0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2),
        ];
        let passes = if ihdr.interlaced { &ADAM7[..] } else { &[(0, 0, 1, 1)][..] };
        let bits = ihdr.color_type.samples() as u64 * ihdr.bit_depth as u64;
        let expected = passes.iter().map(|&(x, y, dx, dy)| {
            let width = width.saturating_sub(x).div_ceil(dx) as u64;
            let height = height.saturating_sub(y).div_ceil(dy) as u64;
            if width == 0 { 0 } else { ((width * bits).div_ceil(8) + 1) * height }
        }).sum();
        Self { decoder: Decompress::new(true), expected, finished: false, is_default: true }
    }

    fn feed(&mut self, mut input: &[u8], buffer: &mut [u8]) -> Result<(), &'static str> {
        if input.is_empty() {
            return Ok(());
        }
        loop {
            if self.finished {
                return Err(INVALID_PNG);
            }
            let (before_in, before_out) = (self.decoder.total_in(), self.decoder.total_out());
            let status = self.decoder.decompress(input, buffer, FlushDecompress::None).map_err(|_| INVALID_PNG)?;
            let used = (self.decoder.total_in() - before_in) as usize;
            input = &input[used..];
            if self.decoder.total_out() > self.expected {
                return Err(INVALID_PNG);
            }
            if status == Status::StreamEnd {
                self.finished = true;
                // PNG permits unused bytes in the final IDAT after the zlib trailer.
                return if input.is_empty() || self.is_default { Ok(()) } else { Err(INVALID_PNG) };
            }
            let produced = self.decoder.total_out() - before_out;
            if input.is_empty() && produced < buffer.len() as u64 {
                return Ok(());
            }
            if used == 0 && produced == 0 {
                return Err(INVALID_PNG);
            }
        }
    }
}

struct InvalidJpeg;

// MozJPEG normally fills missing scan data and reports a warning. Treat recovery
// as failure when accepting a replacement for a user's existing cover.
extern "C-unwind" fn jpeg_error(_: &mut mozjpeg_sys::jpeg_common_struct) {
    resume_unwind(Box::new(InvalidJpeg));
}

extern "C-unwind" fn jpeg_message(info: &mut mozjpeg_sys::jpeg_common_struct, level: libc::c_int) {
    if level < 0 {
        jpeg_error(info);
    }
}

pub(crate) fn validate_jpeg(bytes: &[u8]) -> Result<(), &'static str> {
    let result = catch_unwind(|| {
        // The struct contains C pointers and scalars. libjpeg initializes the
        // table, and the wrapper owns it while the C-unwind callbacks are active.
        let mut errors = unsafe { std::mem::zeroed::<mozjpeg_sys::jpeg_error_mgr>() };
        unsafe { mozjpeg_sys::jpeg_std_error(&mut errors) };
        errors.error_exit = Some(jpeg_error);
        errors.emit_message = Some(jpeg_message);
        let decoder = mozjpeg::Decompress::with_err(errors).from_mem(bytes).map_err(|_| INVALID_JPEG)?;
        bounded_pixels(decoder.width(), decoder.height())?;
        let color_space = match decoder.color_space() {
            mozjpeg::ColorSpace::JCS_CMYK | mozjpeg::ColorSpace::JCS_YCCK => mozjpeg::ColorSpace::JCS_CMYK,
            _ => mozjpeg::ColorSpace::JCS_RGB,
        };
        use mozjpeg::ColorSpaceExt;
        let mut image = decoder.to_colorspace(color_space).map_err(|_| INVALID_JPEG)?;
        let mut row = vec![0u8; image.width() * color_space.num_components()];
        for _ in 0..image.height() {
            image.read_scanlines_into(&mut row).map_err(|_| INVALID_JPEG)?;
        }
        image.finish().map_err(|_| INVALID_JPEG)
    });
    match result {
        Ok(decoded) => decoded,
        Err(error) if error.is::<InvalidJpeg>() => Err(INVALID_JPEG),
        Err(error) => resume_unwind(error),
    }
}
