//! Shipping labels of orders: the PDF (or PNG) bought on eBay is kept with the order and printed
//! on a sheet of self-adhesive labels.
//!
//! eBay.de gives a DHL label only as an A4 page with the label on one half. [`plan`] draws the
//! page, looks for the bar codes and takes that half. For printing the page itself is placed on the
//! sheet (no picture of it), so the bar codes stay sharp.

use crate::db::{now, Db, DbResult};
use crate::labels::Sheet;
use crate::sql::{params, OptionalExtension};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use hayro_write::{ChunkSettings, ExtractionQuery};
use pdf_writer::{Content, Filter, Finish, Name, Rect, Ref, TextStr};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ship_labels (
    id           INTEGER PRIMARY KEY,
    order_id     INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size         INTEGER NOT NULL DEFAULT 0,
    data         BLOB NOT NULL,
    created      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ship_labels_order ON ship_labels(order_id);
"#;

/// Columns added later (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[("ship_labels", "old", "INTEGER NOT NULL DEFAULT 0")];

const MAX_BYTES: usize = 20 * 1024 * 1024;
/// Longest side of a page in mm and of a picture in pixels.
const MAX_MM: f64 = 600.0;
const MAX_PIXELS: u32 = 8000;
const MM_PER_PT: f64 = 25.4 / 72.0;
/// Resolution for finding the label: the bars of a DHL label are 2 to 4 pixels wide.
const DPI: f64 = 200.0;
/// White room kept around the label on its sticker in mm. Most printers leave 4 to 5 mm of the
/// sheet empty, the sticker itself starts 1.5 mm from the edge.
const PADDING: f64 = 4.0;
/// A bar code has at least this many edges, all at least `BAR_MM` long.
const MIN_EDGES: usize = 40;
const BAR_MM: f64 = 7.0;
/// Below this scale the bar codes may get too fine for a scanner.
const MIN_SCALE: f64 = 0.8;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Clone, Debug, Serialize)]
pub struct ShipLabel {
    pub id: i64,
    pub order_id: i64,
    pub name: String,
    pub content_type: String,
    pub size: i64,
    pub created: String,
    /// Bought for a purchase that was cancelled.
    pub old: bool,
}

impl Db {
    pub fn add_ship_label(&self, order_id: i64, name: &str, data: &[u8]) -> DbResult<i64> {
        if self.order(order_id)?.is_none() {
            return Err("Auftrag nicht gefunden".into());
        }
        let name: String = name.rsplit(['/', '\\']).next().unwrap_or("").chars().filter(|c| !c.is_control() && *c != '"').take(120).collect();
        let name = if name.trim().is_empty() { "Versandlabel".to_string() } else { name.trim().to_string() };
        let ct = if data.starts_with(PNG_MAGIC) { "image/png" } else { "application/pdf" };
        let c = self.c();
        c.execute(
            "INSERT INTO ship_labels (order_id, name, content_type, size, data, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![order_id, name, ct, data.len() as i64, data, now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn ship_labels(&self, order_id: i64) -> DbResult<Vec<ShipLabel>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT id, order_id, name, content_type, size, created, old FROM ship_labels WHERE order_id = ?1 ORDER BY id")
            .map_err(err)?;
        let rows = st
            .query_map(params![order_id], |r| {
                Ok(ShipLabel {
                    id: r.get(0)?,
                    order_id: r.get(1)?,
                    name: r.get(2)?,
                    content_type: r.get(3)?,
                    size: r.get(4)?,
                    created: r.get(5)?,
                    old: r.get::<_, i64>(6)? != 0,
                })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Order, type and content of a label.
    pub fn ship_label(&self, id: i64) -> DbResult<Option<(i64, String, Vec<u8>)>> {
        self.c()
            .query_row("SELECT order_id, content_type, data FROM ship_labels WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(err)
    }

    pub fn delete_ship_label(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM ship_labels WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }
}

/// Runs work on a label off the async threads, one at a time. A broken file that makes the PDF
/// reader panic ends as an error.
pub async fn run<T: Send + 'static>(work: impl FnOnce() -> DbResult<T> + Send + 'static) -> DbResult<T> {
    static ONE: LazyLock<Arc<tokio::sync::Semaphore>> = LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
    let permit = ONE.clone().acquire_owned().await.map_err(err)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .map_err(|_| "Die Datei ließ sich nicht lesen".to_string())?
}

/// Part of a page in mm, from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// What to print. A GET parameter of the PDF link, as for the other labels.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Job {
    pub sheet: Sheet,
    /// Label on the sheet, from 1, row by row.
    pub position: usize,
    /// Page of the file, from 0; None = the one with the bar codes.
    pub page: Option<usize>,
    /// Part of the page with the label; None = found by Layra.
    pub area: Option<Area>,
    /// Print the outlines of the stickers too, as a test on plain paper.
    pub outline: bool,
}

/// How the label lands on its sticker.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    pub pages: usize,
    pub page: usize,
    /// Size of the page in mm.
    pub width: f64,
    pub height: f64,
    pub area: Area,
    /// Turned clockwise by 90°.
    pub turned: bool,
    /// Where on the sticker, in mm.
    pub place: Area,
    pub scale: f64,
    /// false: a picture, its real size is unknown.
    pub scale_known: bool,
    pub warnings: Vec<&'static str>,
}

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

enum Source {
    Pdf(hayro::hayro_syntax::Pdf),
    Png { w: u32, h: u32, rgb: Vec<u8> },
}

/// A page in grey, one byte per pixel.
struct Raster {
    w: usize,
    h: usize,
    px: Vec<u8>,
    mm: f64,
}

impl Source {
    fn open(data: &[u8]) -> DbResult<Self> {
        if data.len() > MAX_BYTES {
            return Err("Die Datei ist zu groß (höchstens 20 MB)".into());
        }
        if data.starts_with(PNG_MAGIC) {
            let size = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0);
            if !(1..=MAX_PIXELS).contains(&size(16)) || !(1..=MAX_PIXELS).contains(&size(20)) {
                return Err("Das Bild ist zu groß".into());
            }
            let (w, h, rgb) = crate::pdf::decode_rgb(data)?;
            return Ok(Source::Png { w, h, rgb });
        }
        // some programs write a few bytes before the header
        if !data.iter().take(1024).copied().collect::<Vec<_>>().windows(5).any(|w| w == b"%PDF-") {
            return Err("Das Versandlabel muss eine PDF- oder PNG-Datei sein".into());
        }
        let pdf = hayro::hayro_syntax::Pdf::new(data.to_vec()).map_err(|_| "Die PDF-Datei ließ sich nicht lesen".to_string())?;
        if pdf.pages().is_empty() {
            return Err("Die PDF-Datei hat keine Seiten".into());
        }
        Ok(Source::Pdf(pdf))
    }

    fn pages(&self) -> usize {
        match self {
            Source::Pdf(p) => p.pages().len(),
            Source::Png { .. } => 1,
        }
    }

    /// Size of a page in mm. A picture says nothing reliable about its size: 203 dpi, as label printers have.
    fn size(&self, page: usize) -> DbResult<(f64, f64)> {
        let (w, h) = match self {
            Source::Pdf(p) => {
                let (w, h) = p.pages().get(page).ok_or("Diese Seite gibt es nicht")?.render_dimensions();
                (w as f64 * MM_PER_PT, h as f64 * MM_PER_PT)
            }
            Source::Png { w, h, .. } => return Ok((*w as f64 * 25.4 / 203.0, *h as f64 * 25.4 / 203.0)),
        };
        if w.max(h) > MAX_MM || w.min(h) < 10.0 {
            return Err("Die Seite hat keine Größe, die zu einem Versandlabel passt".into());
        }
        Ok((w, h))
    }

    /// The page as RGB pixels.
    fn draw(&self, page: usize, dpi: f64) -> DbResult<(u32, u32, Vec<u8>)> {
        self.size(page)?;
        match self {
            Source::Png { w, h, rgb } => Ok((*w, *h, rgb.clone())),
            Source::Pdf(p) => {
                let scale = (dpi / 72.0) as f32;
                let cache = RenderCache::new();
                let px = hayro::render(
                    &p.pages()[page],
                    &cache,
                    &InterpreterSettings::default(),
                    &RenderSettings::default(),
                    &PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE },
                );
                // the background is opaque, so there is no transparency left
                let rgb = px.data().iter().flat_map(|c| [c.r, c.g, c.b]).collect();
                Ok((px.width() as u32, px.height() as u32, rgb))
            }
        }
    }

    fn raster(&self, page: usize) -> DbResult<Raster> {
        let (w, h, rgb) = self.draw(page, DPI)?;
        let px = rgb.as_chunks::<3>().0.iter().map(|c| ((c[0] as u32 * 3 + c[1] as u32 * 6 + c[2] as u32) / 10) as u8).collect();
        Ok(Raster { w: w as usize, h: h as usize, px, mm: self.size(page)?.0 / w as f64 })
    }
}

/// An edge of a bar: a straight line in mm, upright or lying.
#[derive(Debug, Clone, Copy)]
struct Edge {
    upright: bool,
    at: f64,
    from: f64,
    to: f64,
}

impl Edge {
    fn ends(&self) -> [(f64, f64); 2] {
        if self.upright {
            [(self.at, self.from), (self.at, self.to)]
        } else {
            [(self.from, self.at), (self.to, self.at)]
        }
    }
}

impl Area {
    fn contains(&self, (x, y): (f64, f64)) -> bool {
        (self.x..=self.x + self.w).contains(&x) && (self.y..=self.y + self.h).contains(&y)
    }

    /// Bar edges that lie completely in the area.
    fn edges(&self, all: &[Edge]) -> usize {
        all.iter().filter(|e| e.ends().iter().all(|p| self.contains(*p))).count()
    }
}

impl Raster {
    fn size(&self) -> (f64, f64) {
        (self.w as f64 * self.mm, self.h as f64 * self.mm)
    }

    fn dark(&self, x: usize, y: usize) -> bool {
        self.px[y * self.w + x] < 128
    }

    /// Long straight edges between dark and light. A bar code has many of them, text none, and a
    /// frame or table only a few.
    fn edges(&self) -> Vec<Edge> {
        let min = (BAR_MM / self.mm) as usize;
        let mut out = Vec::new();
        for upright in [true, false] {
            let (across, along) = if upright { (self.w, self.h) } else { (self.h, self.w) };
            let dark = |a: usize, l: usize| if upright { self.dark(a, l) } else { self.dark(l, a) };
            for a in 1..across {
                let (mut from, mut last) = (0, None);
                for l in 0..=along {
                    // Some(true): light to dark, Some(false): dark to light
                    let edge = if l < along && dark(a - 1, l) != dark(a, l) { Some(dark(a, l)) } else { None };
                    if edge != last {
                        if last.is_some() && l - from >= min {
                            out.push(Edge { upright, at: a as f64 * self.mm, from: from as f64 * self.mm, to: l as f64 * self.mm });
                        }
                        (from, last) = (l, edge);
                    }
                }
            }
        }
        out
    }

    /// Everything printed inside `a`, with a millimetre around it. None when it is empty.
    fn content(&self, a: Area) -> Option<Area> {
        let px = |v: f64, max: usize| ((v / self.mm).round().max(0.0) as usize).min(max);
        let (x0, x1, y0, y1) = (px(a.x, self.w), px(a.x + a.w, self.w), px(a.y, self.h), px(a.y + a.h, self.h));
        let mut found: Option<[usize; 4]> = None;
        for y in y0..y1 {
            for x in x0..x1 {
                if self.px[y * self.w + x] < 200 {
                    let f = found.get_or_insert([x, y, x, y]);
                    *f = [f[0].min(x), f[1], f[2].max(x), y];
                }
            }
        }
        let [l, t, r, b] = found?;
        let (w, h) = self.size();
        let (x, y) = ((l as f64 * self.mm - 1.0).max(0.0), (t as f64 * self.mm - 1.0).max(0.0));
        let (r, b) = (((r + 1) as f64 * self.mm + 1.0).min(w), ((b + 1) as f64 * self.mm + 1.0).min(h));
        Some(Area { x, y, w: r - x, h: b - y })
    }

    /// The two halves of a page as large as A4, when nothing is printed across its middle.
    fn halves(&self) -> Option<[Area; 2]> {
        let (w, h) = self.size();
        if w.max(h) < 250.0 {
            return None;
        }
        // a line to cut along may be in the middle itself
        let (wide, strip) = (w > h, 2.0);
        let (long, across) = if wide { (w, self.h) } else { (h, self.w) };
        let at = |mm: f64| (mm / self.mm) as usize;
        let dark = |l: usize, a: usize| if wide { self.dark(l, a) } else { self.dark(a, l) };
        let crossing = (0..across).filter(|a| dark(at(long / 2.0 - strip), *a) && dark(at(long / 2.0 + strip), *a)).count();
        if crossing > 0 {
            return None;
        }
        let half = long / 2.0 - strip;
        Some(if wide {
            [Area { x: 0.0, y: 0.0, w: half, h }, Area { x: w - half, y: 0.0, w: half, h }]
        } else {
            [Area { x: 0.0, y: 0.0, w, h: half }, Area { x: 0.0, y: h - half, w, h: half }]
        })
    }

    /// The part of the page with the shipping label.
    fn label(&self, edges: &[Edge]) -> Option<Area> {
        let (w, h) = self.size();
        let all = Area { x: 0.0, y: 0.0, w, h };
        if let Some(halves) = self.halves() {
            let best = if halves[1].edges(edges) > halves[0].edges(edges) { halves[1] } else { halves[0] };
            if best.edges(edges) >= MIN_EDGES {
                return self.content(best);
            }
        }
        self.content(all)
    }
}

/// Fits the area onto the sticker as large as possible, but never larger than it is.
fn place(sheet: &Sheet, a: Area, scale_known: bool) -> (bool, f64, Area) {
    let pad = PADDING.min(sheet.label_width.min(sheet.label_height) * 0.2);
    let (w, h) = (sheet.label_width - 2.0 * pad, sheet.label_height - 2.0 * pad);
    let (straight, turned) = ((w / a.w).min(h / a.h), (w / a.h).min(h / a.w));
    let limit = if scale_known { 1.0 } else { f64::MAX };
    let turn = turned.min(limit) > straight.min(limit) * 1.02;
    let scale = if turn { turned } else { straight }.min(limit);
    let (pw, ph) = if turn { (a.h * scale, a.w * scale) } else { (a.w * scale, a.h * scale) };
    (turn, scale, Area { x: (sheet.label_width - pw) / 2.0, y: (sheet.label_height - ph) / 2.0, w: pw, h: ph })
}

fn make_plan(src: &Source, job: &Job) -> DbResult<Plan> {
    job.sheet.check()?;
    let pages = src.pages();
    let (page, raster, edges) = match job.page {
        Some(p) => {
            let r = src.raster(p)?;
            let e = r.edges();
            (p, r, e)
        }
        None => {
            // instructions or a receipt may be on their own page
            let mut best: Option<(usize, Raster, Vec<Edge>)> = None;
            for p in 0..pages.min(5) {
                let r = src.raster(p)?;
                let e = r.edges();
                let done = e.len() >= MIN_EDGES;
                if best.as_ref().is_none_or(|b| e.len() > b.2.len()) {
                    best = Some((p, r, e));
                }
                if done {
                    break;
                }
            }
            best.ok_or("Die Datei hat keine Seiten")?
        }
    };
    let (width, height) = src.size(page)?;
    let whole = Area { x: 0.0, y: 0.0, w: width, h: height };
    let mut warnings = Vec::new();
    let area = match job.area {
        Some(a) => {
            let (x, y) = (a.x.clamp(0.0, width), a.y.clamp(0.0, height));
            let a = Area { x, y, w: a.w.min(width - x), h: a.h.min(height - y) };
            // also false for NaN
            if !(a.w >= 10.0 && a.h >= 10.0) {
                return Err("Der Ausschnitt ist zu klein".into());
            }
            a
        }
        None => raster.label(&edges).filter(|a| a.w >= 10.0 && a.h >= 10.0).unwrap_or(whole),
    };
    let inside = area.edges(&edges);
    let touched = edges.iter().filter(|e| !(e.ends().iter().all(|p| area.contains(*p))) && crosses(&area, e)).count();
    if inside < MIN_EDGES {
        warnings.push("Im Ausschnitt ist kein Strichcode zu erkennen. Prüfe, ob es der richtige Teil der Seite ist.");
    } else if touched >= MIN_EDGES / 2 {
        warnings.push("Der Ausschnitt schneidet einen Strichcode ab. Zieh ihn größer.");
    }
    let scale_known = matches!(src, Source::Pdf(_));
    let (turned, scale, at) = place(&job.sheet, area, scale_known);
    if scale_known && scale < MIN_SCALE {
        warnings.push("Das Label wird deutlich kleiner. Prüfe nach dem Drucken mit dem Handy, ob sich der Strichcode scannen lässt.");
    }
    Ok(Plan { pages, page, width, height, area, turned, place: at, scale, scale_known, warnings })
}

/// Does the edge run through the area without lying completely in it?
fn crosses(a: &Area, e: &Edge) -> bool {
    let (at, lo, hi, from, to) = if e.upright { (e.at, a.x, a.x + a.w, a.y, a.y + a.h) } else { (e.at, a.y, a.y + a.h, a.x, a.x + a.w) };
    (lo..=hi).contains(&at) && e.from < to && e.to > from
}

/// Checks an uploaded file.
pub fn check(data: &[u8]) -> DbResult<()> {
    let src = Source::open(data)?;
    src.size(0).map(|_| ())
}

pub fn plan(data: &[u8], job: &Job) -> DbResult<Plan> {
    make_plan(&Source::open(data)?, job)
}

/// A page as PNG for the preview.
pub fn preview(data: &[u8], page: usize) -> DbResult<Vec<u8>> {
    let (w, h, rgb) = Source::open(data)?.draw(page, 130.0)?;
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(err)?;
    wr.write_image_data(&rgb).map_err(err)?;
    wr.finish().map_err(err)?;
    Ok(out)
}

/// The sheet with the label at its position as PDF.
pub fn render(data: &[u8], job: &Job) -> DbResult<Vec<u8>> {
    let src = Source::open(data)?;
    let plan = make_plan(&src, job)?;
    let sheet = &job.sheet;
    let position = job.position.max(1) - 1;
    if position >= sheet.per_page() {
        return Err(format!("Der Bogen hat nur {} Etiketten", sheet.per_page()));
    }
    let pt = |mm: f64| mm / MM_PER_PT;
    let page_h = pt(sheet.page_height);
    let mut c = Content::new();
    if job.outline {
        c.set_stroke_gray(0.55).set_line_width(0.4);
        for i in 0..sheet.per_page() {
            let (x, y) = sheet.origin(i);
            let (x, y) = (x + sheet.offset_x, y + sheet.offset_y);
            c.rect(pt(x) as f32, (page_h - pt(y + sheet.label_height)) as f32, pt(sheet.label_width) as f32, pt(sheet.label_height) as f32);
        }
        c.stroke();
    }
    let (ox, oy) = sheet.origin(position);
    let (p, a, s) = (plan.place, plan.area, plan.scale);
    // lower left corner on the sheet and in the page, in points from below
    let (x, y) = (pt(ox + sheet.offset_x + p.x), page_h - pt(oy + sheet.offset_y + p.y + p.h));
    let (ax, ay) = (pt(a.x), pt(plan.height - a.y - a.h));
    c.save_state();
    c.rect(x as f32, y as f32, pt(p.w) as f32, pt(p.h) as f32).clip_nonzero().end_path();
    let m = if plan.turned { [0.0, -s, s, 0.0, x - s * ay, y + s * (ax + pt(a.w))] } else { [s, 0.0, 0.0, s, x - s * ax, y - s * ay] };
    c.transform(m.map(|v| v as f32));
    if let Source::Png { .. } = src {
        // a picture is drawn into a square of size 1
        c.transform([pt(plan.width) as f32, 0.0, 0.0, pt(plan.height) as f32, 0.0, 0.0]);
    }
    c.x_object(Name(b"Label"));
    c.restore_state();

    let mut next = Ref::new(1);
    let (catalog, tree, page_id, content_id, info) = (next.bump(), next.bump(), next.bump(), next.bump(), next.bump());
    let mut pdf = pdf_writer::Pdf::new();
    pdf.catalog(catalog).pages(tree);
    pdf.pages(tree).kids([page_id]).count(1);
    pdf.document_info(info).title(TextStr("Versandlabel")).producer(TextStr("Layra"));
    let label = match &src {
        Source::Pdf(file) => {
            let got = hayro_write::extract(file, Box::new(|| next.bump()), ChunkSettings::default(), &[ExtractionQuery::new_xobject(plan.page)])
                .map_err(|_| "Die Seite ließ sich nicht übernehmen")?;
            let id = got.root_refs.first().copied().and_then(Result::ok).ok_or("Die Seite ließ sich nicht übernehmen")?;
            pdf.extend(&got.chunk);
            id
        }
        Source::Png { w, h, rgb } => {
            let id = next.bump();
            let data = miniz_oxide::deflate::compress_to_vec_zlib(rgb, 6);
            let mut img = pdf.image_xobject(id, &data);
            img.filter(Filter::FlateDecode);
            img.width(*w as i32).height(*h as i32).bits_per_component(8);
            img.color_space().device_rgb();
            img.finish();
            id
        }
    };
    let mut page = pdf.page(page_id);
    page.parent(tree).media_box(Rect::new(0.0, 0.0, pt(sheet.page_width) as f32, page_h as f32)).contents(content_id);
    page.resources().x_objects().pair(Name(b"Label"), label);
    page.finish();
    pdf.stream(content_id, &c.finish());
    Ok(pdf.finish())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A page like the one from eBay: receipt on the left half, label on the right one.
    /// `rotate` sets the rotation of the page, `size` in mm.
    pub(crate) fn sample(size: (f64, f64), rotate: i32, label: Area) -> Vec<u8> {
        let pt = |v: f64| (v / MM_PER_PT) as f32;
        let mut c = Content::new();
        let y = |v: f64| pt(size.1 - v);
        let text = |c: &mut Content, x: f64, ty: f64, s: &str| {
            c.begin_text().set_font(Name(b"F"), 11.0).next_line(pt(x), y(ty)).show(pdf_writer::Str(s.as_bytes())).end_text();
        };
        if size.0 > 250.0 {
            text(&mut c, 15.0, 30.0, "Einlieferungsbeleg");
            text(&mut c, 15.0, 40.0, "Bitte aufbewahren");
            c.rect(pt(15.0), y(100.0), pt(100.0), pt(40.0)).stroke();
            c.set_dash_pattern([4.0, 4.0], 0.0).move_to(pt(size.0 / 2.0), 0.0).line_to(pt(size.0 / 2.0), pt(size.1)).stroke();
            c.set_dash_pattern([], 0.0);
        }
        let a = label;
        c.rect(pt(a.x), y(a.y + a.h), pt(a.w), pt(a.h)).stroke();
        text(&mut c, a.x + 5.0, a.y + 12.0, "Max Muster, Weg 1, 10115 Berlin");
        for (top, seed) in [(a.y + a.h * 0.45, 7u32), (a.y + a.h * 0.72, 11)] {
            let (mut x, mut n) = (a.x + 10.0, seed);
            while x < a.x + a.w - 12.0 {
                n = n.wrapping_mul(1103515245).wrapping_add(12345);
                let bar = 0.38 * (1 + (n >> 16) % 3) as f64;
                c.rect(pt(x), y(top + 25.0), pt(bar), pt(25.0)).fill_nonzero();
                x += bar + 0.38 * (1 + (n >> 20) % 3) as f64;
            }
        }
        let mut pdf = pdf_writer::Pdf::new();
        let r = |i| Ref::new(i);
        pdf.catalog(r(1)).pages(r(2));
        pdf.pages(r(2)).kids([r(3)]).count(1);
        let mut p = pdf.page(r(3));
        p.parent(r(2)).media_box(Rect::new(0.0, 0.0, pt(size.0), pt(size.1))).rotate(rotate).contents(r(4));
        p.resources().fonts().pair(Name(b"F"), r(5));
        p.finish();
        pdf.stream(r(4), &c.finish());
        pdf.type1_font(r(5)).base_font(Name(b"Helvetica"));
        pdf.finish()
    }

    const A4: (f64, f64) = (297.0, 210.0);
    const LABEL: Area = Area { x: 165.0, y: 20.0, w: 100.0, h: 150.0 };

    fn job() -> Job {
        let s = crate::labels::LabelSettings::default();
        Job { sheet: s.sheets[1].clone(), position: 1, ..Job::default() }
    }

    fn near(a: Area, b: Area) -> bool {
        [a.x - b.x, a.y - b.y, a.w - b.w, a.h - b.h].iter().all(|d| d.abs() < 0.6)
    }

    #[test]
    fn finds_the_label_on_its_half() {
        let p = plan(&sample(A4, 0, LABEL), &job()).unwrap();
        // the frame and a millimetre around it
        assert!(near(p.area, Area { x: 164.0, y: 19.0, w: 102.0, h: 152.0 }), "{p:?}");
        assert!(!p.turned && p.warnings.is_empty(), "{p:?}");
        assert!((0.90..0.93).contains(&p.scale), "{}", p.scale);
        // stays 4 mm away from the edge of the sticker
        assert!(p.place.x >= 3.99 && p.place.y >= 3.99 && p.place.x + p.place.w <= 98.01 && p.place.y + p.place.h <= 141.51, "{p:?}");
    }

    #[test]
    fn turns_a_lying_label() {
        // the same page turned by the PDF itself: A4 upright, label lying
        let p = plan(&sample(A4, 90, LABEL), &job()).unwrap();
        assert!((p.width - 210.0).abs() < 0.2 && p.turned, "{p:?}");
        assert!((p.area.w - 152.0).abs() < 0.6 && (p.area.h - 102.0).abs() < 0.6, "{p:?}");
        assert!((0.90..0.93).contains(&p.scale) && p.warnings.is_empty(), "{p:?}");
    }

    #[test]
    fn small_page_is_taken_whole_and_not_enlarged() {
        let p = plan(&sample((90.0, 120.0), 0, Area { x: 5.0, y: 5.0, w: 80.0, h: 110.0 }), &job()).unwrap();
        assert!(near(p.area, Area { x: 4.0, y: 4.0, w: 82.0, h: 112.0 }), "{p:?}");
        assert_eq!(p.scale, 1.0);
    }

    #[test]
    fn own_area_and_warnings() {
        let data = sample(A4, 0, LABEL);
        let with = |x, y, w, h| plan(&data, &Job { area: Some(Area { x, y, w, h }), ..job() });
        assert!(with(160.0, 15.0, 110.0, 160.0).unwrap().warnings.is_empty());
        assert!(with(10.0, 10.0, 100.0, 100.0).unwrap().warnings[0].contains("kein Strichcode"));
        assert!(with(160.0, 10.0, 110.0, 128.0).unwrap().warnings[0].contains("schneidet"));
        assert!(with(0.0, 0.0, 297.0, 210.0).unwrap().warnings[0].contains("kleiner"));
        assert!(with(160.0, 10.0, 2.0, 180.0).is_err());
        assert!(with(f64::NAN, 10.0, f64::NAN, 180.0).is_err());
        assert!(plan(&data, &Job { page: Some(3), ..job() }).is_err());
    }

    /// The printed sheet has the label at the chosen position and nothing else.
    #[test]
    fn prints_at_the_chosen_position() {
        for (rotate, position) in [(0, 1), (0, 4), (90, 2), (270, 3)] {
            let pdf = render(&sample(A4, rotate, LABEL), &Job { position, ..job() }).unwrap();
            let r = Source::open(&pdf).unwrap().raster(0).unwrap();
            assert!((r.size().0 - 210.0).abs() < 0.3 && (r.size().1 - 297.0).abs() < 0.3);
            let sheet = job().sheet;
            let (x, y) = sheet.origin(position - 1);
            let sticker = Area { x, y, w: sheet.label_width, h: sheet.label_height };
            let all = r.content(Area { x: 0.0, y: 0.0, w: 210.0, h: 297.0 }).unwrap();
            assert!(sticker.contains((all.x, all.y)) && sticker.contains((all.x + all.w, all.y + all.h)), "{rotate} {position} {all:?}");
            assert!(all.w > 90.0 && all.h > 134.0, "{all:?}");
            assert!(sticker.edges(&r.edges()) >= MIN_EDGES, "the bar codes are still there");
        }
        assert!(render(&sample(A4, 0, LABEL), &Job { position: 5, ..job() }).is_err());
    }

    #[test]
    fn takes_a_picture_too() {
        let png = preview(&sample((100.0, 150.0), 0, Area { x: 2.0, y: 2.0, w: 96.0, h: 146.0 }), 0).unwrap();
        check(&png).unwrap();
        let p = plan(&png, &job()).unwrap();
        assert!(!p.scale_known && p.warnings.is_empty(), "{p:?}");
        let pdf = render(&png, &Job { position: 4, ..job() }).unwrap();
        let all = Source::open(&pdf).unwrap().raster(0).unwrap().content(Area { x: 0.0, y: 0.0, w: 210.0, h: 297.0 }).unwrap();
        assert!(all.x > 107.0 && all.y > 150.0 && all.h > 130.0, "{all:?}");
    }

    #[test]
    fn refuses_other_files() {
        for bad in [&b""[..], b"<html>", b"%PDF-1.4 kaputt", b"\x89PNG\r\n\x1a\nkaputt"] {
            assert!(check(bad).is_err(), "{bad:?}");
        }
        assert!(check(&sample((900.0, 900.0), 0, LABEL)).is_err());
    }

    #[test]
    fn labels_belong_to_an_order() {
        let db = Db::open_memory();
        assert!(db.add_ship_label(1, "a.pdf", b"x").is_err());
        let o = db.create_order(&crate::orders::OrderInput { title: "x".into(), ..Default::default() }).unwrap();
        let id = db.add_ship_label(o, "C:\\tmp\\label\".pdf", b"%PDF-1").unwrap();
        let l = db.ship_labels(o).unwrap();
        assert_eq!((l[0].id, l[0].name.as_str(), l[0].content_type.as_str(), l[0].size), (id, "label.pdf", "application/pdf", 6));
        assert!(db.files(o).unwrap().is_empty(), "never among the files, which go to eBay as pictures");
        db.delete_order(o).unwrap();
        assert!(db.ship_label(id).unwrap().is_none());
    }
}
