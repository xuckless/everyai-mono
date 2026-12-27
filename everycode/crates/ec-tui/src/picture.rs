//! Image decoding, alpha-weighted downscaling, and Ratatui half-block
//! rendering. Ported from `skink-ui/src/picture.rs` (MIT/Apache-2.0,
//! Copyright the Skink authors): magic-byte format sniffing (PNG, JPEG,
//! WebP), safe byte/pixel caps, box-filter scaling, and universal `▀`
//! two-pixels-per-cell terminal rendering.

use crate::theme::{Depth, Rgb, Theme};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_BYTES: u64 = 64 << 20;
const MAX_PIXELS: u64 = 50_000_000;

/// Decoded RGBA pixels, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    WebP,
}

/// Detect format by magic bytes (ignores file extension).
pub fn format_of(data: &[u8]) -> Option<Format> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some(Format::Png),
        [0xff, 0xd8, 0xff, ..] => Some(Format::Jpeg),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some(Format::WebP),
        _ => None,
    }
}

pub fn is_raster_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["png", "jpg", "jpeg", "webp"].contains(&e.to_ascii_lowercase().as_str()))
}

fn check_pixels(w: u32, h: u32) -> Result<(), String> {
    if w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS {
        Ok(())
    } else {
        Err(format!("{w}x{h} pixels is too large to preview"))
    }
}

fn jpeg(data: &[u8]) -> zune_jpeg::JpegDecoder<io::Cursor<&[u8]>> {
    use zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    zune_jpeg::JpegDecoder::new_with_options(io::Cursor::new(data), opts)
}

fn err_text(e: impl std::fmt::Display) -> String {
    format!("invalid image: {e}")
}

/// Read an image file safely (must be a regular file within `MAX_BYTES`).
pub fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    if meta.len() > MAX_BYTES {
        return Err("image too large to preview".into());
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

/// Inspect image dimensions from header bytes.
pub fn size(data: &[u8]) -> Result<(u32, u32), String> {
    let (w, h) = match format_of(data).ok_or("unsupported image format")? {
        Format::Png => {
            let r = png::Decoder::new(io::Cursor::new(data))
                .read_info()
                .map_err(err_text)?;
            (r.info().width, r.info().height)
        }
        Format::Jpeg => {
            let mut d = jpeg(data);
            d.decode_headers().map_err(err_text)?;
            let i = d.info().ok_or("invalid jpeg header")?;
            (u32::from(i.width), u32::from(i.height))
        }
        Format::WebP => image_webp::WebPDecoder::new(io::Cursor::new(data))
            .map_err(err_text)?
            .dimensions(),
    };
    check_pixels(w, h)?;
    Ok((w, h))
}

/// Decode a PNG, JPEG, or WebP byte buffer into RGBA.
pub fn decode(data: &[u8]) -> Result<Rgba, String> {
    size(data)?;
    match format_of(data).ok_or("unsupported image format")? {
        Format::Png => {
            let mut d = png::Decoder::new(io::Cursor::new(data));
            d.set_transformations(png::Transformations::normalize_to_color8());
            let mut r = d.read_info().map_err(err_text)?;
            let len = r.output_buffer_size().ok_or("image too large")?;
            let mut buf = vec![0; len];
            let info = r.next_frame(&mut buf).map_err(err_text)?;
            buf.truncate(info.buffer_size());
            Ok(to_rgba(
                info.width,
                info.height,
                &buf,
                info.color_type.samples(),
            ))
        }
        Format::Jpeg => {
            let mut d = jpeg(data);
            let buf = d.decode().map_err(err_text)?;
            let i = d.info().ok_or("invalid jpeg")?;
            let (w, h) = (u32::from(i.width), u32::from(i.height));
            let channels = buf.len() / (w as usize * h as usize).max(1);
            Ok(to_rgba(w, h, &buf, channels))
        }
        Format::WebP => {
            let mut d = image_webp::WebPDecoder::new(io::Cursor::new(data)).map_err(err_text)?;
            let (w, h) = d.dimensions();
            let len = d.output_buffer_size().ok_or("image too large")?;
            let mut buf = vec![0; len];
            d.read_image(&mut buf).map_err(err_text)?;
            Ok(to_rgba(w, h, &buf, if d.has_alpha() { 4 } else { 3 }))
        }
    }
}

fn to_rgba(w: u32, h: u32, buf: &[u8], channels: usize) -> Rgba {
    let mut data: Vec<u8> = buf
        .chunks_exact(channels.max(1))
        .flat_map(|p| match *p {
            [g] => [g, g, g, 255],
            [g, a] => [g, g, g, a],
            [r, g, b] => [r, g, b, 255],
            [r, g, b, a, ..] => [r, g, b, a],
            [] => [0; 4],
        })
        .collect();
    data.resize(w as usize * h as usize * 4, 0);
    Rgba { w, h, data }
}

/// Alpha-weighted box downscale (ported from Skink `shrink`).
pub fn scale(src: &Rgba, w: u32, h: u32) -> Rgba {
    let (w, h) = (w.max(1), h.max(1));
    let mut data = vec![0u8; w as usize * h as usize * 4];
    let span = |i: u32, n: u32, of: u32| -> (u32, u32) {
        let a = (u64::from(i) * u64::from(of) / u64::from(n)) as u32;
        let b = ((u64::from(i) + 1) * u64::from(of) / u64::from(n)).max(u64::from(a) + 1) as u32;
        (a, b.min(of))
    };
    for y in 0..h {
        let (y0, y1) = span(y, h, src.h);
        for x in 0..w {
            let (x0, x1) = span(x, w, src.w);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let idx = (sy as usize * src.w as usize + sx as usize) * 4;
                    let pa = u64::from(src.data[idx + 3]);
                    r += u64::from(src.data[idx]) * pa;
                    g += u64::from(src.data[idx + 1]) * pa;
                    b += u64::from(src.data[idx + 2]) * pa;
                    a += pa;
                    n += 1;
                }
            }
            let out = (y as usize * w as usize + x as usize) * 4;
            if let Some(rr) = r.checked_div(a) {
                data[out] = rr as u8;
                data[out + 1] = g.checked_div(a).unwrap_or(0) as u8;
                data[out + 2] = b.checked_div(a).unwrap_or(0) as u8;
                data[out + 3] = (a / n.max(1)) as u8;
            }
        }
    }
    Rgba { w, h, data }
}

fn composite(rgba: [u8; 4], bg: Rgb) -> Rgb {
    let a = u16::from(rgba[3]);
    let inv = 255 - a;
    (
        ((u16::from(rgba[0]) * a + u16::from(bg.0) * inv) / 255) as u8,
        ((u16::from(rgba[1]) * a + u16::from(bg.1) * inv) / 255) as u8,
        ((u16::from(rgba[2]) * a + u16::from(bg.2) * inv) / 255) as u8,
    )
}

/// Render an RGBA image as Ratatui half-block (`▀`) lines (2 vertical pixels per cell).
pub fn render_half_blocks(img: &Rgba, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let px = |x: u32, y: u32| -> Rgb {
        if y >= img.h || x >= img.w {
            return theme.bg;
        }
        let i = (y as usize * img.w as usize + x as usize) * 4;
        composite(
            [
                img.data[i],
                img.data[i + 1],
                img.data[i + 2],
                img.data[i + 3],
            ],
            theme.bg,
        )
    };
    let mut y = 0;
    while y < img.h {
        let mut spans = Vec::with_capacity(img.w as usize);
        for x in 0..img.w {
            let top = px(x, y);
            let bot = px(x, y + 1);
            spans.push(Span::styled(
                "▀",
                Style::new().fg(theme.c(top)).bg(theme.c(bot)),
            ));
        }
        lines.push(Line::from(spans));
        y += 2;
    }
    lines
}

/// A drawn picture and its real size, or why there is none.
type Drawn = Result<(Vec<Line<'static>>, (u32, u32)), String>;
/// The file, when it last changed, and the room it was drawn for.
type Key = (PathBuf, Option<SystemTime>, u16, u16, Depth);

thread_local! {
    /// A reply that streams in is laid out many times a second; decoding its
    /// pictures each time would stall the screen.
    static DRAWN: RefCell<VecDeque<(Key, Drawn)>> = const { RefCell::new(VecDeque::new()) };
}
const DRAWN_MAX: usize = 32;

/// [`draw_file`], remembered until the file changes.
pub fn load_lines(path: &Path, max_cols: u16, max_rows: u16, theme: &Theme) -> Drawn {
    let changed = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let key = (path.to_owned(), changed, max_cols, max_rows, theme.depth);
    let known = DRAWN.with_borrow(|d| d.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()));
    known.unwrap_or_else(|| {
        let drawn = draw_file(path, max_cols, max_rows, theme);
        DRAWN.with_borrow_mut(|d| {
            d.truncate(DRAWN_MAX - 1);
            d.push_front((key, drawn.clone()));
        });
        drawn
    })
}

/// Load a local raster image and render it into at most `(max_cols, max_rows)`
/// terminal cells, preserving aspect ratio (assuming ~1:2 cell aspect).
fn draw_file(path: &Path, max_cols: u16, max_rows: u16, theme: &Theme) -> Drawn {
    let raw = read_file(path)?;
    let img = decode(&raw)?;
    let orig = (img.w, img.h);
    let max_w = u32::from(max_cols.max(4));
    let max_h = u32::from(max_rows.max(2)) * 2;
    let (tw, th) = fit_dims(img.w, img.h, max_w, max_h);
    let scaled = scale(&img, tw, th);
    Ok((render_half_blocks(&scaled, theme), orig))
}

fn fit_dims(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (1, 2);
    }
    let sx = max_w as f64 / w as f64;
    let sy = max_h as f64 / h as f64;
    let s = sx.min(sy).min(1.0);
    let tw = ((w as f64 * s).round() as u32).max(1);
    let th = ((h as f64 * s).round() as u32).max(2);
    (tw, th)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_files_fail_cleanly() {
        let mut png = Vec::new();
        let mut enc = png::Encoder::new(&mut png, 8, 8);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header()
            .unwrap()
            .write_image_data(&[200; 256])
            .unwrap();
        let mut webp = Vec::new();
        image_webp::WebPEncoder::new(&mut webp)
            .encode(&[200; 256], 8, 8, image_webp::ColorType::Rgba8)
            .unwrap();
        // A JPEG header promising a huge picture, then nothing.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0xff, 0xff, 0xff, 0xff, 1, 1, 0x11, 0, 0xff, 0xda, 0,
            8, 1, 1, 0, 0, 63, 0,
        ];
        for data in [&png[..], &webp[..], &jpeg[..]] {
            for end in 0..=data.len() {
                if let Ok(img) = decode(&data[..end]) {
                    assert_eq!(img.data.len(), (img.w * img.h * 4) as usize);
                }
            }
        }
        assert_eq!(decode(&png).map(|i| (i.w, i.h)), Ok((8, 8)));
        assert!(decode(&jpeg).is_err());
    }

    #[test]
    fn format_sniffing_and_half_block_render() {
        assert_eq!(format_of(b"\x89PNG\r\n\x1a\n"), Some(Format::Png));
        assert_eq!(format_of(b"\xff\xd8\xff\xe0"), Some(Format::Jpeg));
        assert_eq!(format_of(b"RIFF\x00\x00\x00\x00WEBP"), Some(Format::WebP));
        assert_eq!(format_of(b"plain text"), None);

        let img = Rgba {
            w: 2,
            h: 2,
            data: vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
            ],
        };
        let t = Theme::new(true);
        let lines = render_half_blocks(&img, &t);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].spans.len(), 2);
        assert_eq!(lines[0].spans[0].content, "▀");
    }
}
