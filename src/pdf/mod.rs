//! Minimal PDF writer: A4 pages, the built-in Helvetica fonts (WinAnsi, so German
//! umlauts, ß, § and € work), lines, rectangles and RGB images. No font files needed.
//!
//! Coordinates are millimetres from the top-left corner of the page.

mod metrics;

use std::fmt::Write as _;

pub const PAGE_W: f64 = 210.0;
pub const PAGE_H: f64 = 297.0;
const PT_PER_MM: f64 = 72.0 / 25.4;

/// An image ready to embed: 8-bit RGB pixels, already deflated.
#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    deflated_rgb: std::sync::Arc<Vec<u8>>,
}

impl Image {
    /// Decode a PNG; transparency is flattened onto white. The last one stays ready, it is the
    /// logo in every document.
    pub fn from_png(data: &[u8]) -> Result<Self, String> {
        static LAST: std::sync::Mutex<Option<(Vec<u8>, Image)>> = std::sync::Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, img)) = last.as_ref().filter(|l| l.0 == data) {
            return Ok(img.clone());
        }
        let (w, h, rgb) = decode_rgb(data)?;
        let img = Self { width: w, height: h, deflated_rgb: miniz_oxide::deflate::compress_to_vec_zlib(&rgb, 6).into() };
        *last = Some((data.to_vec(), img.clone()));
        Ok(img)
    }
}

/// Decode a PNG to 8-bit RGB pixels (width, height, pixels); transparency is flattened onto white.
pub fn decode_rgb(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    {
        let mut dec = png::Decoder::new(std::io::Cursor::new(data));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut reader = dec.read_info().map_err(|e| format!("PNG: {e}"))?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or("PNG zu groß")?];
        let info = reader.next_frame(&mut buf).map_err(|e| format!("PNG: {e}"))?;
        let px = &buf[..info.buffer_size()];
        let (w, h) = (info.width, info.height);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        let blend = |c: u8, a: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
        match info.color_type {
            png::ColorType::Rgb => rgb.extend_from_slice(px),
            png::ColorType::Rgba => {
                for p in px.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&[blend(p[0], p[3]), blend(p[1], p[3]), blend(p[2], p[3])]);
                }
            }
            png::ColorType::Grayscale => {
                for &g in px {
                    rgb.extend_from_slice(&[g, g, g]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for p in px.as_chunks::<2>().0 {
                    let g = blend(p[0], p[1]);
                    rgb.extend_from_slice(&[g, g, g]);
                }
            }
            png::ColorType::Indexed => return Err("PNG-Palette wird nicht unterstützt".into()),
        }
        Ok((w, h, rgb))
    }
}

/// Text style.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Font {
    Regular,
    Bold,
    /// Courier, for numbers like the invoice number.
    Mono,
}

impl Font {
    fn name(self) -> &'static str {
        match self {
            Font::Regular => "F1",
            Font::Bold => "F2",
            Font::Mono => "F3",
        }
    }
    fn widths(self) -> &'static [u16; 256] {
        match self {
            Font::Regular => &metrics::HELVETICA,
            Font::Bold => &metrics::HELVETICA_BOLD,
            Font::Mono => &COURIER,
        }
    }
}

/// Courier is monospaced: every glyph is 600 units wide.
static COURIER: [u16; 256] = [600; 256];

/// Map a char to WinAnsiEncoding (Windows-1252); unknown characters become '?'.
fn win_ansi(c: char) -> u8 {
    let u = c as u32;
    match c {
        '€' => 0x80,
        '‚' => 0x82,
        'ƒ' => 0x83,
        '„' => 0x84,
        '…' => 0x85,
        '†' => 0x86,
        '‡' => 0x87,
        'ˆ' => 0x88,
        '‰' => 0x89,
        'Š' => 0x8A,
        '‹' => 0x8B,
        'Œ' => 0x8C,
        'Ž' => 0x8E,
        '‘' => 0x91,
        '’' => 0x92,
        '“' => 0x93,
        '”' => 0x94,
        '•' => 0x95,
        '–' => 0x96,
        '—' => 0x97,
        '˜' => 0x98,
        '™' => 0x99,
        'š' => 0x9A,
        '›' => 0x9B,
        'œ' => 0x9C,
        'ž' => 0x9E,
        'Ÿ' => 0x9F,
        '\t' => b' ',
        _ if (0x20..0x7F).contains(&u) || (0xA0..=0xFF).contains(&u) => u as u8,
        _ => b'?',
    }
}

/// Width of a text in mm.
pub fn text_width(s: &str, size_pt: f64, font: Font) -> f64 {
    let w = font.widths();
    let units: u32 = s.chars().map(|c| w[win_ansi(c) as usize] as u32).sum();
    units as f64 / 1000.0 * size_pt / PT_PER_MM
}

/// Split text into lines that fit `max_mm`; explicit line breaks are kept.
pub fn wrap(s: &str, size_pt: f64, font: Font, max_mm: f64) -> Vec<String> {
    let mut lines = Vec::new();
    for para in s.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if text_width(&candidate, size_pt, font) <= max_mm || line.is_empty() {
                line = candidate;
            } else {
                lines.push(std::mem::take(&mut line));
                line = word.to_string();
            }
            // a single word longer than the line is cut hard
            while text_width(&line, size_pt, font) > max_mm && line.chars().count() > 1 {
                let mut cut = String::new();
                let mut rest = String::new();
                for c in line.chars() {
                    if rest.is_empty() && text_width(&format!("{cut}{c}"), size_pt, font) <= max_mm {
                        cut.push(c);
                    } else {
                        rest.push(c);
                    }
                }
                if cut.is_empty() {
                    break;
                }
                lines.push(cut);
                line = rest;
            }
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn pdf_string(s: &str) -> String {
    let mut out = String::from("(");
    for c in s.chars() {
        let b = win_ansi(c);
        match b {
            b'(' | b')' | b'\\' => {
                out.push('\\');
                out.push(b as char);
            }
            0x20..=0x7E => out.push(b as char),
            _ => {
                let _ = write!(out, "\\{b:03o}");
            }
        }
    }
    out.push(')');
    out
}

fn pt(mm: f64) -> f64 {
    mm * PT_PER_MM
}

/// One page's drawing operations.
#[derive(Default)]
pub struct Page {
    ops: String,
}

impl Page {
    /// Text with its baseline at `y`.
    pub fn text(&mut self, x: f64, y: f64, size: f64, font: Font, s: &str) {
        let _ = writeln!(
            self.ops,
            "BT /{} {size:.2} Tf {:.2} {:.2} Td {} Tj ET",
            font.name(),
            pt(x),
            pt(PAGE_H - y),
            pdf_string(s)
        );
    }

    /// Text with extra space between the characters (letter spacing in mm).
    pub fn text_spaced(&mut self, x: f64, y: f64, size: f64, font: Font, s: &str, spacing: f64) {
        let _ = writeln!(
            self.ops,
            "BT /{} {size:.2} Tf {:.3} Tc {:.2} {:.2} Td {} Tj 0 Tc ET",
            font.name(),
            pt(spacing),
            pt(x),
            pt(PAGE_H - y),
            pdf_string(s)
        );
    }

    /// Rectangle with rounded corners (radius in mm), stroked.
    pub fn rounded_rect(&mut self, x: f64, y: f64, w: f64, h: f64, r: f64, width_mm: f64) {
        let k = 0.5523 * r;
        let (l, t, rr, b) = (pt(x), pt(PAGE_H - y), pt(x + w), pt(PAGE_H - y - h));
        let (r, k) = (pt(r), pt(k));
        let _ = writeln!(
            self.ops,
            "{:.2} w {:.2} {t:.2} m {:.2} {t:.2} l {:.2} {t:.2} {rr:.2} {:.2} {rr:.2} {:.2} c {rr:.2} {:.2} l \
             {rr:.2} {:.2} {:.2} {b:.2} {:.2} {b:.2} c {:.2} {b:.2} l {:.2} {b:.2} {l:.2} {:.2} {l:.2} {:.2} c \
             {l:.2} {:.2} l {l:.2} {:.2} {:.2} {t:.2} {:.2} {t:.2} c h S",
            pt(width_mm),
            l + r,
            rr - r,
            rr - r + k,
            t - r + k,
            t - r,
            b + r,
            b + r - k,
            rr - r + k,
            rr - r,
            l + r,
            l + r - k,
            b + r - k,
            b + r,
            t - r,
            t - r + k,
            l + r - k,
            l + r
        );
    }

    /// Right-aligned text ending at `x`.
    pub fn text_right(&mut self, x: f64, y: f64, size: f64, font: Font, s: &str) {
        self.text(x - text_width(s, size, font), y, size, font, s);
    }

    pub fn gray(&mut self, level: f64) {
        let _ = writeln!(self.ops, "{level:.2} g {level:.2} G");
    }

    pub fn line(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, width_mm: f64) {
        let _ = writeln!(
            self.ops,
            "{:.2} w {:.2} {:.2} m {:.2} {:.2} l S",
            pt(width_mm),
            pt(x1),
            pt(PAGE_H - y1),
            pt(x2),
            pt(PAGE_H - y2)
        );
    }

    /// Filled rectangles (x, y, w, h) as one shape, e.g. a QR code.
    pub fn fill_rects(&mut self, rects: impl Iterator<Item = [f64; 4]>) {
        for [x, y, w, h] in rects {
            let _ = writeln!(self.ops, "{:.3} {:.3} {:.3} {:.3} re", pt(x), pt(PAGE_H - y - h), pt(w), pt(h));
        }
        self.ops.push_str("f\n");
    }

    /// Image number `index` (from [`Pdf::add_image`]) in the box (x, y, w, h).
    pub fn image(&mut self, index: usize, x: f64, y: f64, w: f64, h: f64) {
        let _ = writeln!(
            self.ops,
            "q {:.2} 0 0 {:.2} {:.2} {:.2} cm /Im{index} Do Q",
            pt(w),
            pt(h),
            pt(x),
            pt(PAGE_H - y - h)
        );
    }
}

pub struct Pdf {
    pub pages: Vec<Page>,
    /// Width and height of all pages in mm, A4 unless changed.
    pub size: (f64, f64),
    images: Vec<Image>,
    title: String,
}

impl Pdf {
    pub fn new(title: &str) -> Self {
        Self { pages: Vec::new(), size: (PAGE_W, PAGE_H), images: Vec::new(), title: title.to_string() }
    }

    pub fn add_image(&mut self, img: Image) -> usize {
        self.images.push(img);
        self.images.len() - 1
    }

    /// Serialize the document.
    pub fn finish(self) -> Vec<u8> {
        // object numbers: 1 catalog, 2 pages, 3 F1, 4 F2, 5 info, images, then page + content pairs
        let n_img = self.images.len();
        let first_page = 7 + n_img;
        let mut objects: Vec<Vec<u8>> = Vec::new();
        let kids: Vec<String> = (0..self.pages.len()).map(|i| format!("{} 0 R", first_page + 2 * i)).collect();
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), self.pages.len()).into_bytes());
        for base in ["Helvetica", "Helvetica-Bold", "Courier"] {
            objects.push(
                format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} /Encoding /WinAnsiEncoding >>").into_bytes(),
            );
        }
        objects.push(format!("<< /Title {} /Producer (Layra) >>", pdf_string(&self.title)).into_bytes());
        for img in &self.images {
            let mut o = format!(
                "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 \
                 /Filter /FlateDecode /Length {} >>\nstream\n",
                img.width,
                img.height,
                img.deflated_rgb.len()
            )
            .into_bytes();
            o.extend_from_slice(&img.deflated_rgb);
            o.extend_from_slice(b"\nendstream");
            objects.push(o);
        }
        let xobjects: String = (0..n_img).map(|i| format!("/Im{i} {} 0 R ", 7 + i)).collect();
        for (i, page) in self.pages.iter().enumerate() {
            let content_id = first_page + 2 * i + 1;
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 {:.2} {:.2} {:.2}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> \
                     /XObject << {xobjects}>> >> /Contents {content_id} 0 R >>",
                    // y is always counted from the top of an A4 page, other sizes move the lower edge
                    pt(PAGE_H - self.size.1),
                    pt(self.size.0),
                    pt(PAGE_H)
                )
                .into_bytes(),
            );
            let data = miniz_oxide::deflate::compress_to_vec_zlib(page.ops.as_bytes(), 6);
            let mut o = format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", data.len()).into_bytes();
            o.extend_from_slice(&data);
            o.extend_from_slice(b"\nendstream");
            objects.push(o);
        }

        let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        let mut x = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for off in offsets {
            let _ = writeln!(x, "{off:010} 00000 n ");
        }
        let _ = write!(
            x,
            "trailer\n<< /Size {} /Root 1 0 R /Info 6 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        );
        out.extend_from_slice(x.as_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_and_wrapping() {
        // "€" and umlauts are mapped, not '?'
        assert_eq!(win_ansi('€'), 0x80);
        assert_eq!(win_ansi('ü'), 0xFC);
        assert_eq!(win_ansi('→'), b'?');
        // 10 pt "Hallo" = (722+556+222+222+556)/1000*10 pt
        let w = text_width("Hallo", 10.0, Font::Regular);
        assert!((w - 2.278 * 10.0 / PT_PER_MM).abs() < 1e-9);
        let lines = wrap("Ein etwas längerer Text, der umbrechen muss", 10.0, Font::Regular, 30.0);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|l| text_width(l, 10.0, Font::Regular) <= 30.0));
        assert_eq!(pdf_string("a(b)ä"), "(a\\(b\\)\\344)");
    }

    #[test]
    fn document_structure() {
        let mut pdf = Pdf::new("Test");
        let mut p = Page::default();
        p.text(20.0, 20.0, 12.0, Font::Bold, "Rechnung € äöü");
        p.line(20.0, 25.0, 190.0, 25.0, 0.3);
        pdf.pages.push(p);
        let bytes = pdf.finish();
        assert!(bytes.starts_with(b"%PDF-1.4"));
        assert!(bytes.ends_with(b"%%EOF\n"));
        let s = String::from_utf8_lossy(&bytes);
        assert!(s.contains("/Count 1"));
        assert!(s.contains("/BaseFont /Helvetica-Bold"));
    }
}
