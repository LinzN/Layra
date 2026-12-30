//! Labels with the company logo on sheets of self-adhesive labels (Artikel → Etiketten).
//!
//! The dimensions of a sheet are data, so any sheet from the shop can be entered. One label is laid
//! out once ([`layout`]) and drawn as PDF for printing and as SVG for the preview, so both match.
//! Niklas closes parcels with them: the style "siegel" keeps the middle free for the edge of the box.

mod product;
pub use product::{preview_products, render_products, ProductJob, ProductLabels, Wanted};

use crate::db::{Db, DbResult};
use crate::orders::Company;
use crate::pdf::{text_width, Font, Image, Page, Pdf};
use qrcodegen::{QrCode, QrCodeEcc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt::Write as _;

/// Most sheets in one PDF.
const MAX_PAGES: usize = 50;
/// Room between logo, text and QR code in mm.
const GAP: f64 = 4.0;
/// Free strip in the middle of a seal, where the edge of the box is.
const FOLD: f64 = 10.0;
const MM_PER_PT: f64 = 25.4 / 72.0;

/// Dimensions of a label sheet, all in mm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sheet {
    pub id: u32,
    pub name: String,
    pub page_width: f64,
    pub page_height: f64,
    pub label_width: f64,
    pub label_height: f64,
    pub columns: usize,
    pub rows: usize,
    pub margin_left: f64,
    pub margin_top: f64,
    pub gap_x: f64,
    pub gap_y: f64,
    /// Correction for a printer that prints shifted: to the right and down.
    pub offset_x: f64,
    pub offset_y: f64,
}

impl Default for Sheet {
    /// The TownStix sheet Niklas uses: 14 labels on A4.
    fn default() -> Self {
        Self {
            id: 1,
            name: "TownStix 99,1 × 38,1 mm (14 Stück)".into(),
            page_width: 210.0,
            page_height: 297.0,
            label_width: 99.1,
            label_height: 38.1,
            columns: 2,
            rows: 7,
            margin_left: 4.65,
            margin_top: 15.15,
            gap_x: 2.5,
            gap_y: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
        }
    }
}

impl Sheet {
    /// The sheet Niklas has for shipping labels: 4 labels on A4.
    fn shipping(id: u32) -> Self {
        Self {
            id,
            name: "Versandetiketten 102 × 145,5 mm (4 Stück)".into(),
            label_width: 102.0,
            label_height: 145.5,
            columns: 2,
            rows: 2,
            margin_left: 1.5,
            margin_top: 1.5,
            gap_x: 3.0,
            gap_y: 3.0,
            ..Self::default()
        }
    }

    /// Small labels for products: Avery Zweckform L7872, 80 on A4, places as in Avery's Word template.
    fn small(id: u32) -> Self {
        Self {
            id,
            name: "Avery Zweckform L7872 35,6 × 16,9 mm (80 Stück)".into(),
            label_width: 35.6,
            label_height: 16.9,
            columns: 5,
            rows: 16,
            margin_left: 11.0,
            margin_top: 13.1,
            gap_x: 2.5,
            gap_y: 0.03,
            ..Self::default()
        }
    }

    pub fn per_page(&self) -> usize {
        self.columns * self.rows
    }

    /// Top-left corner of the label at `index`, counted row by row.
    pub fn origin(&self, index: usize) -> (f64, f64) {
        let (col, row) = ((index % self.columns) as f64, (index / self.columns) as f64);
        (self.margin_left + col * (self.label_width + self.gap_x), self.margin_top + row * (self.label_height + self.gap_y))
    }

    pub fn check(&self) -> DbResult<()> {
        let name = if self.name.trim().is_empty() { "Bogen" } else { self.name.trim() };
        let within = |v: f64, min: f64, max: f64| (min..=max).contains(&v);
        if self.name.trim().is_empty() || self.name.chars().count() > 80 {
            return Err("Der Bogen braucht einen Namen (höchstens 80 Zeichen)".into());
        }
        if !within(self.page_width, 20.0, 500.0) || !within(self.page_height, 20.0, 500.0) {
            return Err(format!("{name}: Das Blatt muss zwischen 20 und 500 mm groß sein"));
        }
        if !within(self.label_width, 10.0, 500.0) || !within(self.label_height, 10.0, 500.0) {
            return Err(format!("{name}: Ein Etikett muss mindestens 10 × 10 mm groß sein"));
        }
        if !(1..=30).contains(&self.columns) || !(1..=50).contains(&self.rows) {
            return Err(format!("{name}: Es gehen 1 bis 30 Spalten und 1 bis 50 Reihen"));
        }
        if ![self.margin_left, self.margin_top, self.gap_x, self.gap_y].iter().all(|v| within(*v, 0.0, 500.0)) {
            return Err(format!("{name}: Ränder und Abstände dürfen nicht negativ sein"));
        }
        if !within(self.offset_x, -20.0, 20.0) || !within(self.offset_y, -20.0, 20.0) {
            return Err(format!("{name}: Der Versatz darf höchstens 20 mm betragen"));
        }
        let (x, y) = self.origin(self.per_page() - 1);
        // manufacturers round their numbers
        if x + self.label_width > self.page_width + 0.3 {
            return Err(format!("{name}: Die Etiketten sind zusammen breiter als das Blatt"));
        }
        if y + self.label_height > self.page_height + 0.3 {
            return Err(format!("{name}: Die Etiketten sind zusammen höher als das Blatt"));
        }
        Ok(())
    }
}

/// What is on the label. Name, tagline, website and address come from Firma & Rechnung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Design {
    pub logo: bool,
    pub name: bool,
    pub tagline: bool,
    pub website: bool,
    pub address: bool,
    /// Own text below, may have several lines.
    pub text: String,
    /// QR code to `link`, or to the website when that is empty.
    pub qr: bool,
    pub link: String,
    /// Thin line around the label.
    pub frame: bool,
    pub style: Style,
    /// Size of the logo in % of the room it can take.
    pub logo_size: f64,
    /// Distance to the edge of the label in mm.
    pub padding: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Style {
    /// Two halves with a free strip in between.
    Siegel,
    /// Logo beside the text.
    Neben,
    /// Logo above the text.
    Oben,
}

impl Default for Design {
    fn default() -> Self {
        Self {
            logo: true,
            name: true,
            tagline: false,
            website: true,
            address: false,
            text: "Danke für deine Bestellung!".into(),
            qr: true,
            link: String::new(),
            frame: true,
            style: Style::Siegel,
            logo_size: 100.0,
            padding: 4.0,
        }
    }
}

impl Design {
    fn check(&self) -> DbResult<()> {
        if self.text.chars().count() > 500 {
            return Err("Der eigene Text darf höchstens 500 Zeichen haben".into());
        }
        if self.link.chars().count() > 300 {
            return Err("Der Link für den QR-Code darf höchstens 300 Zeichen haben".into());
        }
        if !(20.0..=100.0).contains(&self.logo_size) || !(0.0..=50.0).contains(&self.padding) {
            return Err("Logogröße (20 bis 100 %) oder Abstand zum Rand (0 bis 50 mm) passt nicht".into());
        }
        Ok(())
    }

    /// The QR code; None without a link.
    fn qr_code(&self, c: &Company) -> DbResult<Option<QrCode>> {
        let link = if self.link.trim().is_empty() { c.website.trim() } else { self.link.trim() };
        if !self.qr || link.is_empty() {
            return Ok(None);
        }
        link_code(link).map(Some)
    }
}

/// QR code that opens a link.
pub(crate) fn link_code(link: &str) -> DbResult<QrCode> {
    let link = if link.contains("://") { link.to_string() } else { format!("https://{link}") };
    QrCode::encode_text(&link, QrCodeEcc::Medium).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LabelSettings {
    /// Id of the sheet chosen last.
    pub sheet: u32,
    /// Id of the sheet for shipping labels, 0 = not set up yet (before 2.54).
    pub ship_sheet: u32,
    /// Places of that sheet that are printed already, from 1.
    pub ship_used: Vec<usize>,
    pub sheets: Vec<Sheet>,
    pub design: Design,
    pub product: ProductLabels,
}

impl Default for LabelSettings {
    fn default() -> Self {
        Self {
            sheet: 1,
            ship_sheet: 2,
            ship_used: Vec::new(),
            sheets: vec![Sheet::default(), Sheet::shipping(2), Sheet::small(3)],
            design: Design::default(),
            product: ProductLabels { sheet: 3, ..Default::default() },
        }
    }
}

impl LabelSettings {
    /// Id of the sheet, which is added unless there is one of that name.
    fn add_sheet(&mut self, new: fn(u32) -> Sheet) -> u32 {
        let new = new(self.sheets.iter().map(|x| x.id).max().unwrap_or(0) + 1);
        if let Some(old) = self.sheets.iter().find(|x| x.name == new.name) {
            return old.id;
        }
        let id = new.id;
        self.sheets.push(new);
        id
    }
}

impl Db {
    pub fn label_settings(&self) -> LabelSettings {
        let saved = self.setting("labels").and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let known = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0) > 0;
        let ship_known = known(saved.as_ref().and_then(|v| v.get("ship_sheet")));
        let product_known = known(saved.as_ref().and_then(|v| v.pointer("/product/sheet")));
        let Some(mut s) = saved.and_then(|v| serde_json::from_value::<LabelSettings>(v).ok()).filter(|s| !s.sheets.is_empty()) else {
            return LabelSettings::default();
        };
        // saved before there were these labels: add their sheet once
        if !ship_known {
            s.ship_sheet = s.add_sheet(Sheet::shipping);
        }
        if !product_known {
            s.product.sheet = s.add_sheet(Sheet::small);
        }
        s
    }

    /// The printed places stay as they are, see [`Db::set_ship_used`], and so do the product labels,
    /// see [`Db::save_product_labels`].
    pub fn save_label_settings(&self, s: &LabelSettings) -> DbResult<()> {
        let old = self.label_settings();
        // another sheet is a new one
        let ship_used = if s.ship_sheet == old.ship_sheet { old.ship_used } else { Vec::new() };
        self.write_label_settings(&LabelSettings { ship_used, product: old.product, ..s.clone() })
    }

    /// Remembers which places of the sheet with shipping labels are printed.
    pub fn set_ship_used(&self, used: &[usize]) -> DbResult<Vec<usize>> {
        let mut s = self.label_settings();
        let places = s.sheets.iter().find(|x| x.id == s.ship_sheet).map_or(0, |x| x.columns * x.rows);
        s.ship_used = (1..=places).filter(|n| used.contains(n)).collect();
        self.write_label_settings(&s)?;
        Ok(s.ship_used)
    }

    fn write_label_settings(&self, s: &LabelSettings) -> DbResult<()> {
        if s.sheets.is_empty() || s.sheets.len() > 50 {
            return Err("Es muss 1 bis 50 Etikettenbögen geben".into());
        }
        for (i, sheet) in s.sheets.iter().enumerate() {
            sheet.check()?;
            if s.sheets[..i].iter().any(|o| o.id == sheet.id) {
                return Err("Zwei Etikettenbögen haben dieselbe Kennung".into());
            }
        }
        s.design.check()?;
        s.product.design.check()?;
        self.set_setting("labels", &serde_json::to_string(s).map_err(|e| e.to_string())?)
    }
}

/// What to print. A GET parameter of the PDF link, so the PDF always shows what the page shows.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Job {
    pub sheet: Sheet,
    pub design: Design,
    /// First free label on the first sheet, from 1.
    pub start: usize,
    /// Number of labels, 0 = until the sheet is full.
    pub count: usize,
    /// Print the outlines of the labels too: a test on plain paper.
    pub outline: bool,
}

/// One thing on the label, coordinates in mm from its top-left corner.
#[derive(Debug, Clone, PartialEq)]
enum Item {
    Logo { x: f64, y: f64, w: f64, h: f64 },
    Qr { x: f64, y: f64, size: f64 },
    /// Baseline at `y`, letter spacing in mm.
    Text { x: f64, y: f64, size: f64, font: Font, spacing: f64, s: String },
}

/// A run of text in one font; a line has one or two of them.
type Run = (String, Font);

/// A paragraph: size and spacing at scale 1, room above in mm at scale 1.
struct Para {
    runs: Vec<Run>,
    size: f64,
    spacing: f64,
    above: f64,
}

struct Line {
    runs: Vec<Run>,
    size: f64,
    spacing: f64,
    above: f64,
    width: f64,
}

fn run_width(s: &str, size: f64, font: Font, spacing: f64) -> f64 {
    text_width(s, size, font) + spacing * s.chars().count().saturating_sub(1) as f64
}

fn width(runs: &[Run], size: f64, spacing: f64) -> f64 {
    runs.iter().map(|(s, f)| run_width(s, size, *f, spacing)).sum()
}

/// Name and tagline, and everything else.
fn paragraphs(d: &Design, c: &Company) -> (Vec<Para>, Vec<Para>) {
    let mut out = Vec::new();
    let add = |out: &mut Vec<Para>, s: &str, font: Font, size: f64, spacing: f64, above: f64| {
        if !s.trim().is_empty() {
            out.push(Para { runs: vec![(s.trim().to_string(), font)], size, spacing, above });
        }
    };
    if d.name {
        add(&mut out, &c.name, Font::Bold, 17.0, 0.0, 0.0);
    }
    if d.tagline {
        add(&mut out, &c.tagline.to_uppercase(), Font::Mono, 6.5, 0.3, 1.2);
    }
    // as on the invoice: first word bold, the rest regular
    if d.name {
        if let Some((first, rest)) = c.name.trim().split_once(' ') {
            out[0].runs = vec![(first.into(), Font::Bold), (format!(" {rest}"), Font::Regular)];
        }
    }
    let brand = std::mem::take(&mut out);
    if d.website {
        let site = c.website.trim().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/');
        add(&mut out, site, Font::Bold, 10.0, 0.0, 2.2);
    }
    if d.address {
        let lines = [&c.owner, &c.street, &c.zip_city];
        for (i, l) in lines.iter().filter(|l| !l.trim().is_empty()).enumerate() {
            add(&mut out, l, Font::Regular, 8.5, 0.0, if i == 0 { 2.0 } else { 0.4 });
        }
    }
    for (i, l) in d.text.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        add(&mut out, l, Font::Regular, 9.5, 0.0, if i == 0 { 2.2 } else { 0.4 });
    }
    (brand, out)
}

/// The paragraphs at `scale`, broken to `max` mm; None when a word or the name is too wide.
fn lines(paras: &[Para], scale: f64, max: f64) -> Option<Vec<Line>> {
    let mut out = Vec::new();
    for p in paras {
        let (size, spacing) = (p.size * scale, p.spacing * scale);
        let mut push = |runs: Vec<Run>, above: f64| {
            let w = width(&runs, size, spacing);
            out.push(Line { runs, size, spacing, above: above * scale, width: w });
            w <= max
        };
        if width(&p.runs, size, spacing) <= max || p.runs.len() > 1 {
            if !push(p.runs.clone(), p.above) {
                return None;
            }
            continue;
        }
        let (text, font) = &p.runs[0];
        let (mut line, mut above) = (String::new(), p.above);
        for word in text.split_whitespace() {
            let longer = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if !line.is_empty() && run_width(&longer, size, *font, spacing) > max {
                // no separator dot at the end or start of a line
                if !push(vec![(line.trim_end_matches([' ', '·']).to_string(), *font)], above) {
                    return None;
                }
                above = 0.6;
                line = if word == "·" { String::new() } else { word.to_string() };
            } else {
                line = longer;
            }
        }
        if !line.is_empty() && !push(vec![(line, *font)], above) {
            return None;
        }
    }
    Some(out)
}

/// Height of a line's letters without the room around them (cap height of Helvetica plus descender).
fn line_height(size: f64) -> f64 {
    size * MM_PER_PT * 0.95
}

fn height(lines: &[Line]) -> f64 {
    lines.iter().enumerate().map(|(i, l)| line_height(l.size) + if i == 0 { 0.0 } else { l.above }).sum()
}

/// Largest text that fits into `w` × `h`. Very long text gets so small that it fits anyway.
fn fit(paras: &[Para], w: f64, h: f64) -> Vec<Line> {
    (4..=120).rev().find_map(|i| lines(paras, i as f64 * 0.025, w).filter(|l| height(l) <= h)).unwrap_or_default()
}

/// Part of a label, in mm.
#[derive(Clone, Copy)]
struct Area {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

/// A picture next to or above text: the logo (width and height) or the QR code.
#[derive(Clone, Copy)]
enum Picture {
    Logo(f64, f64, f64),
    Qr,
}

impl Picture {
    fn size(self, w: f64, h: f64) -> (f64, f64) {
        match self {
            Picture::Logo(lw, lh, percent) => {
                let s = (w / lw).min(h / lh) * percent / 100.0;
                (lw * s, lh * s)
            }
            Picture::Qr => (w.min(h), w.min(h)),
        }
    }

    fn put(self, out: &mut Vec<Item>, x: f64, y: f64, (w, h): (f64, f64)) {
        out.push(match self {
            Picture::Logo(..) => Item::Logo { x, y, w, h },
            Picture::Qr => Item::Qr { x, y, size: w },
        });
    }
}

/// Write lines from `y` down, centred in the area or from its left edge.
fn put_text(out: &mut Vec<Item>, text: Vec<Line>, a: Area, mut y: f64, centred: bool) {
    for (i, l) in text.into_iter().enumerate() {
        y += if i == 0 { 0.0 } else { l.above };
        let mut x = if centred { a.x + (a.w - l.width) / 2.0 } else { a.x };
        for (s, font) in l.runs {
            let next = x + run_width(&s, l.size, font, l.spacing);
            out.push(Item::Text { x, y: y + l.size * MM_PER_PT * 0.73, size: l.size, font, spacing: l.spacing, s });
            x = next;
        }
        y += line_height(l.size);
    }
}

/// Picture above the text, both centred in the area.
fn stacked(out: &mut Vec<Item>, a: Area, pic: Option<Picture>, paras: &[Para]) {
    let Some(pic) = pic else {
        let text = fit(paras, a.w, a.h);
        let y = a.y + (a.h - height(&text)) / 2.0;
        return put_text(out, text, a, y, true);
    };
    let gap = if paras.is_empty() { 0.0 } else { GAP.min(a.h * 0.08) };
    // the logo is the more important part, a QR code has to stay large enough to be read
    let text = fit(paras, a.w, a.h * 0.42 - gap);
    let th = height(&text);
    let (w, h) = pic.size(a.w, a.h - gap - th);
    let y = a.y + (a.h - h - gap - th) / 2.0;
    pic.put(out, a.x + (a.w - w) / 2.0, y, (w, h));
    put_text(out, text, a, y + h + gap, true);
}

/// Logo, text and QR code side by side, together in the middle of the area.
fn beside(out: &mut Vec<Item>, a: Area, logo: Option<Picture>, paras: &[Para], qr: Option<Picture>) {
    let gap = GAP.min(a.w * 0.06);
    let parts = [logo.is_some(), !paras.is_empty(), qr.is_some()].iter().filter(|p| **p).count();
    let room = a.w - gap * parts.saturating_sub(1) as f64;
    let share = if parts == 1 { 1.0 } else if paras.is_empty() { 0.5 } else if parts == 2 { 0.42 } else { 0.28 };
    let (l, q) = (logo.map(|p| (p, p.size(room * share, a.h))), qr.map(|p| (p, p.size(room * share, a.h))));
    let taken = l.map_or(0.0, |(_, s)| s.0) + q.map_or(0.0, |(_, s)| s.0);
    let text = fit(paras, (room - taken).max(1.0), a.h);
    let tw = text.iter().map(|l| l.width).fold(0.0, f64::max);
    let mut x = a.x + (room - taken - tw) / 2.0;
    if let Some((p, s)) = l {
        p.put(out, x, a.y + (a.h - s.1) / 2.0, s);
        x += s.0 + gap;
    }
    if !text.is_empty() {
        let y = a.y + (a.h - height(&text)) / 2.0;
        put_text(out, text, Area { x, w: tw, ..a }, y, parts == 1);
        x += tw + gap;
    }
    if let Some((p, s)) = q {
        p.put(out, x, a.y + (a.h - s.1) / 2.0, s);
    }
}

/// Place everything on one label. `logo` is its size in pixels.
fn layout(sheet: &Sheet, d: &Design, c: &Company, logo: Option<(f64, f64)>, qr: bool) -> Vec<Item> {
    // keep some room for the content, however large the padding is
    let pad = d.padding.min(sheet.label_width.min(sheet.label_height) * 0.4);
    let a = Area { x: pad, y: pad, w: sheet.label_width - 2.0 * pad, h: sheet.label_height - 2.0 * pad };
    let logo = logo.filter(|(w, h)| d.logo && *w > 0.0 && *h > 0.0).map(|(w, h)| Picture::Logo(w, h, d.logo_size));
    let qr = qr.then_some(Picture::Qr);
    let (mut brand, mut ad) = paragraphs(d, c);
    let mut out = Vec::new();
    match d.style {
        Style::Siegel => {
            // across the edge of the box: halves left and right, on a tall label above each other
            let wide = a.w >= a.h;
            let fold = FOLD.min(if wide { a.w } else { a.h } * 0.15);
            let (one, two) = if wide {
                let w = (a.w - fold) / 2.0;
                (Area { w, ..a }, Area { x: a.x + w + fold, w, ..a })
            } else {
                let h = (a.h - fold) / 2.0;
                (Area { h, ..a }, Area { y: a.y + h + fold, h, ..a })
            };
            if ad.is_empty() && qr.is_none() {
                std::mem::swap(&mut brand, &mut ad);
            }
            if logo.is_none() && brand.is_empty() {
                stacked(&mut out, one, qr, &[]);
                stacked(&mut out, two, None, &ad);
            } else {
                stacked(&mut out, one, logo, &brand);
                stacked(&mut out, two, qr, &ad);
            }
        }
        Style::Neben => {
            brand.append(&mut ad);
            beside(&mut out, a, logo, &brand, qr);
        }
        Style::Oben => {
            brand.append(&mut ad);
            // the QR code gets its own column
            let mut left = a;
            if let Some(q) = qr {
                let size = q.size(a.w * 0.35, a.h * 0.8);
                q.put(&mut out, a.x + a.w - size.0, a.y + (a.h - size.1) / 2.0, size);
                left.w -= size.0 + GAP.min(a.w * 0.06);
            }
            stacked(&mut out, left, logo, &brand);
        }
    }
    out
}

fn check(sheet: &Sheet, d: &Design, c: &Company, has_logo: bool) -> DbResult<()> {
    sheet.check()?;
    d.check()?;
    let (brand, ad) = paragraphs(d, c);
    if !(d.logo && has_logo) && brand.is_empty() && ad.is_empty() && d.qr_code(c)?.is_none() {
        return Err("Auf dem Etikett steht noch nichts. Wähle Logo oder Text aus, die Angaben kommen aus Einstellungen → Firma & Rechnung.".into());
    }
    Ok(())
}

const FRAME_RADIUS: f64 = 1.5;
const FRAME_LINE: f64 = 0.35;

/// Distance to the edge, width and height of the frame. Far enough inside that a printer which is
/// off by a millimetre does not cut it.
fn frame(sheet: &Sheet) -> (f64, f64, f64) {
    let inset = 2.0_f64.min(sheet.label_width.min(sheet.label_height) * 0.08);
    (inset, sheet.label_width - 2.0 * inset, sheet.label_height - 2.0 * inset)
}

/// Black parts of the code as x, y, width, height in a square of size 1.
pub(crate) fn qr_runs(code: &QrCode) -> Vec<[f64; 4]> {
    let n = code.size();
    let m = 1.0 / n as f64;
    let mut out = Vec::new();
    for y in 0..n {
        let mut x = 0;
        while x < n {
            let from = x;
            while x < n && code.get_module(x, y) {
                x += 1;
            }
            if x > from {
                out.push([from as f64 * m, y as f64 * m, (x - from) as f64 * m, m]);
            }
            x += 1;
        }
    }
    out
}

/// The edges of all labels, for a test on plain paper.
fn outlines(page: &mut Page, sheet: &Sheet) {
    page.gray(0.55);
    for i in 0..sheet.per_page() {
        let (x, y) = sheet.origin(i);
        page.rounded_rect(x + sheet.offset_x, y + sheet.offset_y, sheet.label_width, sheet.label_height, 2.0, 0.15);
    }
    page.gray(0.0);
}

/// One label with its top-left corner at `ox`, `oy`. The logo is the first image of the PDF.
fn draw(page: &mut Page, items: &[Item], modules: &[[f64; 4]], ox: f64, oy: f64) {
    for item in items {
        match item {
            Item::Qr { x, y, size } => {
                page.fill_rects(modules.iter().map(|[mx, my, w, h]| [ox + x + mx * size, oy + y + my * size, w * size, h * size]))
            }
            Item::Logo { x, y, w, h } => page.image(0, ox + x, oy + y, *w, *h),
            Item::Text { x, y, size, font, spacing, s } => page.text_spaced(ox + x, oy + y, *size, *font, s, *spacing),
        }
    }
}

/// The label sheets as PDF. `logo` is PNG data.
pub fn render(job: &Job, company: &Company, logo: Option<&[u8]>) -> DbResult<Vec<u8>> {
    let sheet = &job.sheet;
    check(sheet, &job.design, company, logo.is_some())?;
    let per_page = sheet.per_page();
    let first = job.start.max(1) - 1;
    if first >= per_page {
        return Err(format!("Der Bogen hat nur {per_page} Etiketten"));
    }
    let count = if job.count == 0 { per_page - first } else { job.count };
    if count > MAX_PAGES * per_page - first {
        return Err(format!("Höchstens {MAX_PAGES} Bögen auf einmal"));
    }
    let mut pdf = Pdf::new("Etiketten");
    pdf.size = (sheet.page_width, sheet.page_height);
    let mut size = None;
    if let Some(png) = logo.filter(|_| job.design.logo) {
        let img = Image::from_png(png)?;
        size = Some((img.width as f64, img.height as f64));
        pdf.add_image(img);
    }
    let qr = job.design.qr_code(company)?;
    let items = layout(sheet, &job.design, company, size, qr.is_some());
    let modules = qr.map(|q| qr_runs(&q)).unwrap_or_default();
    let end = first + count;
    for p in 0..end.div_ceil(per_page) {
        let mut page = Page::default();
        if job.outline {
            outlines(&mut page, sheet);
        }
        for i in 0..per_page {
            if !(first..end).contains(&(p * per_page + i)) {
                continue;
            }
            let (ox, oy) = sheet.origin(i);
            let (ox, oy) = (ox + sheet.offset_x, oy + sheet.offset_y);
            if job.design.frame {
                let (inset, w, h) = frame(sheet);
                page.rounded_rect(ox + inset, oy + inset, w, h, FRAME_RADIUS, FRAME_LINE);
            }
            draw(&mut page, &items, &modules, ox, oy);
        }
        pdf.pages.push(page);
    }
    Ok(pdf.finish())
}

/// What to change when the label is too small for its content.
fn warning(items: &[Item], d: &Design, c: &Company) -> Option<&'static str> {
    let sizes: Vec<f64> = items.iter().filter_map(|i| if let Item::Text { size, .. } = i { Some(*size) } else { None }).collect();
    let (brand, ad) = paragraphs(d, c);
    if sizes.len() < brand.len() + ad.len() {
        return Some("Der Text passt nicht auf das Etikett. Nimm etwas weg oder kürze den eigenen Text.");
    }
    if sizes.iter().any(|s| *s < 4.5) {
        return Some("Die Schrift wird sehr klein. Mit weniger Text wird sie größer.");
    }
    // 25 to 29 modules: below 12 mm phones have trouble
    if items.iter().any(|i| matches!(i, Item::Qr { size, .. } if *size < 12.0)) {
        return Some("Der QR-Code wird sehr klein und lässt sich vielleicht nicht scannen.");
    }
    None
}

/// The things on a label as SVG elements in mm.
fn svg(items: &[Item], modules: &[[f64; 4]]) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let mut out = String::new();
    for item in items {
        let _ = match item {
            Item::Logo { x, y, w, h } => {
                write!(out, r#"<image href="/api/company/logo" x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}"/>"#)
            }
            Item::Qr { x, y, size } => {
                let path: String = modules.iter().fold(String::new(), |mut p, [mx, my, w, h]| {
                    let _ = write!(p, "M{:.3} {:.3}h{:.3}v{:.3}h-{2:.3}z", x + mx * size, y + my * size, w * size, h * size);
                    p
                });
                write!(out, r##"<path fill="#000" shape-rendering="crispEdges" d="{path}"/>"##)
            }
            Item::Text { x, y, size, font, spacing, s } => {
                let (family, weight) = match font {
                    Font::Regular => ("Helvetica, Arial, sans-serif", 400),
                    Font::Bold => ("Helvetica, Arial, sans-serif", 700),
                    Font::Mono => ("'Courier New', Courier, monospace", 400),
                };
                // textLength: same width as in the PDF, whatever font the browser has
                write!(
                    out,
                    r##"<text x="{x:.2}" y="{y:.2}" font-size="{:.3}" font-family="{family}" font-weight="{weight}" fill="#000" textLength="{:.2}" xml:space="preserve">{}</text>"##,
                    size * MM_PER_PT,
                    run_width(s, *size, *font, *spacing).max(0.1),
                    esc(s)
                )
            }
        };
    }
    out
}

/// The content of one label as SVG elements in mm, and a warning when it hardly fits.
pub fn preview(sheet: &Sheet, d: &Design, company: &Company, logo: Option<&[u8]>) -> DbResult<(String, Option<&'static str>)> {
    check(sheet, d, company, logo.is_some())?;
    let size = match logo.filter(|_| d.logo) {
        Some(png) => crate::pdf::decode_rgb(png).map(|(w, h, _)| Some((w as f64, h as f64)))?,
        None => None,
    };
    let qr = d.qr_code(company)?;
    let mut out = String::new();
    if d.frame {
        let (inset, w, h) = frame(sheet);
        let _ = write!(
            out,
            r##"<rect x="{inset:.2}" y="{inset:.2}" width="{w:.2}" height="{h:.2}" rx="{FRAME_RADIUS}" fill="none" stroke="#000" stroke-width="{FRAME_LINE}"/>"##
        );
    }
    let items = layout(sheet, d, company, size, qr.is_some());
    let hint = warning(&items, d, company);
    out.push_str(&svg(&items, &qr.as_ref().map(qr_runs).unwrap_or_default()));
    Ok((out, hint))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn company() -> Company {
        Company {
            name: "Mirra's PrintLab".into(),
            tagline: "3D-Druck · Shop · eigene Modelle drucken".into(),
            owner: "Erika Mustermann".into(),
            street: "Musterweg 1".into(),
            zip_city: "12345 Musterstadt".into(),
            website: "https://www.example.de/".into(),
            ..Company::default()
        }
    }

    fn pages(pdf: &[u8]) -> usize {
        let s = String::from_utf8_lossy(pdf);
        s.split("/Count ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().parse().unwrap()
    }

    #[test]
    fn default_sheet_fills_a4() {
        let s = Sheet::default();
        s.check().unwrap();
        assert_eq!(s.per_page(), 14);
        let (x, y) = s.origin(13);
        // the same margin on the right and at the bottom
        assert!((s.page_width - x - s.label_width - s.margin_left).abs() < 1e-6);
        assert!((s.page_height - y - s.label_height - s.margin_top).abs() < 1e-6);
    }

    #[test]
    fn refuses_impossible_sheets() {
        for bad in [
            Sheet { columns: 3, ..Sheet::default() },
            Sheet { rows: 8, ..Sheet::default() },
            Sheet { columns: 0, ..Sheet::default() },
            Sheet { label_width: f64::NAN, ..Sheet::default() },
            Sheet { gap_x: -1.0, ..Sheet::default() },
            Sheet { name: " ".into(), ..Sheet::default() },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn start_and_count_decide_the_pages() {
        let job = |start, count| Job { start, count, ..Job::default() };
        let n = |start, count| pages(&render(&job(start, count), &company(), None).unwrap());
        assert_eq!(n(0, 0), 1);
        assert_eq!(n(5, 0), 1);
        assert_eq!(n(5, 10), 1);
        assert_eq!(n(5, 11), 2);
        assert!(render(&job(15, 1), &company(), None).is_err());
        assert!(render(&job(1, 14 * MAX_PAGES + 1), &company(), None).is_err());
        assert!(render(&job(1, usize::MAX), &company(), None).is_err());
        assert!(render(&Job { design: Design { text: String::new(), ..Design::default() }, ..Job::default() }, &Company::default(), None).is_err(), "empty label");
    }

    /// Nothing may stick out of the padding, whatever the label looks like.
    #[test]
    fn content_stays_on_the_label() {
        let sizes = [(99.1, 38.1), (63.5, 38.1), (38.0, 21.0), (199.6, 143.5), (50.0, 100.0)];
        let long = "Danke für deine Bestellung!\nBei Fragen einfach melden, wir helfen gerne weiter und freuen uns.";
        for (w, h) in sizes {
            let sheet = Sheet { label_width: w, label_height: h, columns: 1, rows: 1, margin_left: 0.0, margin_top: 0.0, ..Sheet::default() };
            for logo in [None, Some((400.0, 396.0)), Some((900.0, 200.0))] {
                for style in [Style::Siegel, Style::Neben, Style::Oben] {
                    for qr in [false, true] {
                        let d = Design { style, qr, address: true, text: long.into(), padding: 3.0, ..Design::default() };
                        let items = layout(&sheet, &d, &company(), logo, qr);
                        let texts = items.iter().filter(|i| matches!(i, Item::Text { .. })).count();
                        assert!(texts > 5, "{w}×{h} {style:?}: text missing");
                        for i in &items {
                            let (l, t, r, b) = match i {
                                Item::Logo { x, y, w, h } => (*x, *y, x + w, y + h),
                                Item::Qr { x, y, size } => (*x, *y, x + size, y + size),
                                Item::Text { x, y, size, font, spacing, s } => {
                                    (*x, y - size * MM_PER_PT * 0.73, x + run_width(s, *size, *font, *spacing), *y)
                                }
                            };
                            let e = 0.01;
                            assert!(l >= 3.0 - e && t >= 3.0 - e && r <= w - 3.0 + e && b <= h - 3.0 + e, "{w}×{h} {style:?}: {i:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn warns_when_the_label_is_too_small() {
        let tiny = Sheet { label_width: 20.0, label_height: 10.0, columns: 1, rows: 1, ..Sheet::default() };
        assert!(preview(&tiny, &Design::default(), &company(), None).unwrap().1.is_some());
    }

    #[test]
    fn preview_escapes_text() {
        let d = Design { text: "<script>&".into(), ..Design::default() };
        let (svg, hint) = preview(&Sheet::default(), &d, &company(), None).unwrap();
        assert!(svg.contains("&lt;script&gt;&amp;") && !svg.contains("<script"));
        assert!(svg.contains(">www.example.de<"));
        assert_eq!(hint, None);
    }

    #[test]
    fn settings_are_kept() {
        let db = Db::open_memory();
        let mut s = db.label_settings();
        assert_eq!(s, LabelSettings::default());
        s.sheets.push(Sheet { id: 4, name: "Klein".into(), label_width: 50.0, ..Sheet::default() });
        s.sheet = 4;
        db.save_label_settings(&s).unwrap();
        assert_eq!(db.label_settings(), s);
        s.sheets[1].id = 1;
        assert!(db.save_label_settings(&s).is_err());
        s.sheets.clear();
        assert!(db.save_label_settings(&s).is_err());
    }

    #[test]
    fn older_settings_get_the_sheet_for_shipping_labels_once() {
        let db = Db::open_memory();
        let old = json!({ "sheet": 5, "sheets": [Sheet { id: 5, name: "Eigener".into(), ..Sheet::default() }], "design": Design::default() });
        db.set_setting("labels", &old.to_string()).unwrap();
        let mut s = db.label_settings();
        assert_eq!((s.sheet, s.ship_sheet, s.product.sheet, s.sheets.len()), (5, 6, 7, 3));
        let ship = &s.sheets[1];
        ship.check().unwrap();
        let (x, y) = ship.origin(3);
        assert!((x + ship.label_width + 1.5 - 210.0).abs() < 1e-6 && (y + ship.label_height + 1.5 - 297.0).abs() < 1e-6);
        db.save_label_settings(&s).unwrap();
        assert_eq!(db.label_settings(), s);
        // deleted by hand: it does not come back
        s.sheets.truncate(1);
        db.save_label_settings(&s).unwrap();
        assert_eq!(db.label_settings().sheets.len(), 1);
    }

    #[test]
    fn printed_places_belong_to_the_sheet() {
        let db = Db::open_memory();
        assert_eq!(db.set_ship_used(&[2, 1, 2, 9]).unwrap(), [1, 2], "the sheet has four places");
        // the page with the labels was open all the time and knows nothing of it
        let mut s = LabelSettings { ship_used: Vec::new(), ..db.label_settings() };
        db.save_label_settings(&s).unwrap();
        assert_eq!(db.label_settings().ship_used, [1, 2]);
        s.ship_sheet = 1;
        db.save_label_settings(&s).unwrap();
        assert!(db.label_settings().ship_used.is_empty(), "another sheet");
    }
}
