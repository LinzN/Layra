//! The description of an article. It is kept as plain text with a few marks, which the editor in the
//! article dialog writes, and becomes HTML for eBay in one look for all articles:
//!
//! ```text
//! ## Heading
//! - list item                (a list of only "Name: Wert" becomes a table)
//! 1. step                    (goes on after an empty line)
//!   ![](bild:123)            (picture of this step, "klein" puts two next to each other)
//! > note
//! **bold**
//! ```
//!
//! An empty line begins a new paragraph. printlab-shop reads the same marks (Shop::markupToHtml).
//!
//! eBay deletes an uploaded picture after about 30 days if it is only in the description and not
//! one of the pictures of the listing. So Layra sends these again in time (see [`due`]).

use crate::db::{Db, DbResult};
use crate::ebay::{html, Api, EbaySettings};
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS text_images (
    id        INTEGER PRIMARY KEY,
    data      BLOB NOT NULL,
    eps_url   TEXT NOT NULL DEFAULT '',
    eps_until TEXT NOT NULL DEFAULT ''
);
"#;

pub const DEFAULT_COLOR: &str = "#ea7a45";
pub const DEFAULT_ABOUT: &str = "Wir sind ein kleines 3D-Druck-Gewerbe aus {ort}. Unsere Artikel entwerfen wir in der Regel selbst, nur in seltenen Fällen nutzen wir Modelle von anderen Designern, natürlich erst nach Klärung der Lizenz. Gedruckt wird alles in unserer eigenen Werkstatt.\n\nWir drucken auch im Auftrag: Du hast ein eigenes 3D-Modell oder eine Idee? Schreib uns einfach eine Nachricht über eBay, auch wenn du Fragen zum Artikel hast.";
/// Default texts of 2.114.0 and 2.114.1, which may be saved in the settings.
pub const OLD_ABOUTS: [&str; 2] = [
    "Wir sind ein kleines 3D-Druck-Gewerbe aus {ort}. Unsere Artikel drucken wir selbst in der eigenen Werkstatt.\n\nHast du eine Frage zum Artikel oder einen besonderen Wunsch? Schreib uns einfach eine Nachricht über eBay.",
    "Wir sind ein kleines 3D-Druck-Gewerbe aus {ort}. Unsere Artikel entwerfen wir in der Regel selbst, nur in seltenen Fällen nutzen wir Modelle von anderen Designern, natürlich erst nach Klärung der Lizenz. Gedruckt wird alles in unserer eigenen Werkstatt.\n\nHast du eine Frage zum Artikel oder einen besonderen Wunsch? Schreib uns einfach eine Nachricht über eBay.",
];
const ABOUT_TITLE: &str = "Über uns";
/// Begins what Layra adds below the text, to find it again in what eBay got.
const ABOUT_START: &str = "<div style=\"margin-top:32px\">";
/// A picture that no description uses is kept that long: the article may not be saved yet.
const UNUSED_DAYS: i64 = 2;
/// Pictures are sent again that long before eBay deletes them.
const SPARE_DAYS: i64 = 3;
const LOGO_ALT: &str = "Logo";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---------- the marks ----------

#[derive(Debug, PartialEq, Clone)]
enum Line {
    Text(String),
    Picture { id: i64, small: bool },
}

#[derive(Debug, PartialEq)]
enum Block {
    Heading(String),
    Text(Vec<Line>),
    List(Vec<Vec<Line>>),
    Steps(Vec<Vec<Line>>),
    Note(Vec<String>),
}

/// `![…](bild:123)` or `![…](bild:123 klein)`, alone in its line.
fn picture(line: &str) -> Option<Line> {
    let (_, target) = line.strip_prefix("![")?.strip_suffix(')')?.split_once("](bild:")?;
    let (id, size) = target.split_once(' ').unwrap_or((target, ""));
    Some(Line::Picture { id: id.parse().ok()?, small: size.trim() == "klein" })
}

/// "3. Text" → (3, "Text")
fn step(line: &str) -> Option<(u32, &str)> {
    let (n, text) = line.split_once(". ")?;
    (n.len() <= 2).then_some(())?;
    Some((n.parse().ok()?, text))
}

fn parse(text: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut gap = true;
    for raw in text.replace('\r', "").lines() {
        let t = raw.trim();
        if t.is_empty() {
            gap = true;
            continue;
        }
        let near = !std::mem::take(&mut gap);
        let indented = raw.starts_with("  ") || raw.starts_with('\t');
        if let Some(p) = picture(t) {
            match out.last_mut() {
                Some(Block::List(l) | Block::Steps(l)) if near || indented => l.last_mut().expect("never empty").push(p),
                Some(Block::Text(l)) if near => l.push(p),
                _ => out.push(Block::Text(vec![p])),
            }
            continue;
        }
        let item = |x: &str| vec![Line::Text(x.trim().to_string())];
        if let Some(h) = t.strip_prefix("## ") {
            out.push(Block::Heading(h.trim().replace("**", "")));
        } else if let Some(i) = t.strip_prefix("- ").or_else(|| t.strip_prefix("• ")) {
            match out.last_mut() {
                Some(Block::List(l)) if near => l.push(item(i)),
                _ => out.push(Block::List(vec![item(i)])),
            }
        } else if let Some(n) = t.strip_prefix('>') {
            match out.last_mut() {
                Some(Block::Note(l)) if near => l.push(n.trim().to_string()),
                _ => out.push(Block::Note(vec![n.trim().to_string()])),
            }
        } else if let (Some((_, s)), Some(Block::Steps(l))) = (step(t), out.last_mut()) {
            l.push(item(s));
        } else if let Some((1, s)) = step(t) {
            out.push(Block::Steps(vec![item(s)]));
        } else {
            let line = Line::Text(t.to_string());
            match out.last_mut() {
                Some(Block::List(l) | Block::Steps(l)) if near && indented => l.last_mut().expect("never empty").push(line),
                Some(Block::Text(l)) if near => l.push(line),
                _ => out.push(Block::Text(vec![line])),
            }
        }
    }
    out
}

/// Ids of the pictures in a description.
pub fn pictures(text: &str) -> Vec<i64> {
    text.lines()
        .filter_map(|l| match picture(l.trim()) {
            Some(Line::Picture { id, .. }) => Some(id),
            _ => None,
        })
        .collect()
}

/// For marketplaces and mails that know text only: without pictures and bold.
pub fn without_pictures(text: &str) -> String {
    let keep = |l: &&str| picture(l.trim()).is_none();
    text.replace('\r', "").lines().filter(keep).map(|l| l.replace("**", "")).collect::<Vec<_>>().join("\n")
}

// ---------- HTML ----------

/// What is the same in every description.
#[derive(Default)]
pub struct Look {
    pub color: String,
    /// Address of the logo, empty for none.
    pub logo: String,
    /// Stands next to the logo.
    pub name: String,
    /// Text about the seller below the description, empty for none.
    pub about: String,
}

fn color(c: &str) -> &str {
    let ok = c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit());
    if ok { c } else { DEFAULT_COLOR }
}

fn inline(text: &str) -> String {
    let t = html(text);
    if t.matches("**").count() % 2 == 1 {
        return t;
    }
    t.split("**").enumerate().map(|(i, x)| if i % 2 == 1 && !x.is_empty() { format!("<b>{x}</b>") } else { x.to_string() }).collect()
}

/// "Material: PLA" → ("Material", "PLA")
fn fact(item: &[Line]) -> Option<(&str, &str)> {
    let [Line::Text(t)] = item else { return None };
    let (k, v) = t.split_once(": ")?;
    (!v.trim().is_empty() && k.chars().count() <= 30 && k.matches("**").count() % 2 == 0).then_some((k.trim(), v.trim()))
}

/// Runs of text in `text` tags, pictures after them.
fn lines_html(lines: &[Line], tag: &str, style: &str, url: &dyn Fn(i64) -> Option<String>) -> String {
    let mut d = String::new();
    for run in lines.chunk_by(|a, b| matches!(a, Line::Text(_)) == matches!(b, Line::Text(_))) {
        let mut text = Vec::new();
        let mut imgs = String::new();
        for l in run {
            match l {
                Line::Text(t) => text.push(inline(t)),
                Line::Picture { id, small } => {
                    let Some(u) = url(*id) else { continue };
                    let size = if *small { "width:48%;margin:0 1% 8px 0;vertical-align:top" } else { "display:block;max-width:100%;margin:0 0 10px" };
                    imgs += &format!("<img src=\"{}\" alt=\"Bild\" style=\"{size};height:auto;border-radius:8px\">", html(&u));
                }
            }
        }
        if !text.is_empty() {
            d += &format!("<{tag} style=\"{style}\">{}</{tag}>", text.join("<br>"));
        }
        if !imgs.is_empty() {
            d += &format!("<div style=\"margin:10px 0 14px;max-width:640px\">{imgs}</div>");
        }
    }
    d
}

/// The description itself, `url` says where a picture is (None leaves it out).
fn body(text: &str, c: &str, url: &dyn Fn(i64) -> Option<String>) -> String {
    let mut d = String::new();
    for b in parse(text) {
        d += &match b {
            Block::Heading(h) => format!("<h3 style=\"margin:28px 0 10px;padding-left:12px;border-left:4px solid {c};font-size:20px;line-height:1.3\">{}</h3>", html(&h)),
            Block::Text(l) => lines_html(&l, "p", "margin:0 0 14px", url),
            Block::List(items) if items.len() > 1 && items.iter().all(|i| fact(i).is_some()) => {
                let rows: String = items
                    .iter()
                    .filter_map(|i| fact(i))
                    .map(|(k, v)| {
                        let td = "padding:8px 12px 8px 0;border-bottom:1px solid #e4e4e8;text-align:left;vertical-align:top";
                        format!("<tr><td style=\"{td};width:35%;color:#66666e\">{}</td><td style=\"{td}\">{}</td></tr>", inline(k), inline(v))
                    })
                    .collect();
                format!("<table style=\"width:100%;max-width:640px;border-collapse:collapse;margin:0 0 16px;font-size:16px\">{rows}</table>")
            }
            Block::List(items) => {
                let li: String = items.iter().map(|i| format!("<li style=\"margin:0 0 6px\">{}</li>", lines_html(i, "span", "", url).replace(" style=\"\"", ""))).collect();
                format!("<ul style=\"margin:0 0 16px;padding-left:22px\">{li}</ul>")
            }
            // the number takes the look of the item, the text inside does not
            Block::Steps(items) => {
                let li: String = items
                    .iter()
                    .map(|i| format!("<li style=\"margin:0 0 16px;padding-left:6px;font-size:20px;font-weight:bold;color:{c}\">{}</li>", lines_html(i, "div", "font-size:16px;font-weight:normal;color:#2b2b30", url)))
                    .collect();
                format!("<ol style=\"margin:0 0 16px;padding-left:30px\">{li}</ol>")
            }
            Block::Note(l) => {
                let t = l.iter().map(|x| inline(x)).collect::<Vec<_>>().join("<br>");
                format!("<blockquote style=\"margin:0 0 16px;padding:12px 16px;border-left:4px solid {c};background:#f6f5f3;border-radius:0 8px 8px 0\">{t}</blockquote>")
            }
        };
    }
    d
}

/// Frame around the whole description.
pub fn framed(look: &Look, inner: &str) -> String {
    let c = color(&look.color);
    let head = if look.logo.is_empty() {
        String::new()
    } else {
        // the name as in the head of the shop: the last word has the color
        let name = look.name.trim();
        let name = match name.rsplit_once(' ') {
            Some((a, b)) => format!("{} <span style=\"color:{c}\">{}</span>", html(a), html(b)),
            None => html(name),
        };
        let name = if name.is_empty() { name } else { format!("<p style=\"display:inline-block;margin:0;vertical-align:middle;font-size:28px;line-height:1.2;font-weight:bold\">{name}</p>") };
        format!("<div style=\"text-align:center;margin:0 0 22px;padding:4px 0 16px;border-bottom:3px solid {c}\"><img src=\"{}\" alt=\"{LOGO_ALT}\" style=\"max-width:160px;max-height:84px;width:auto;height:auto;vertical-align:middle;margin:4px 14px\">{name}</div>", html(&look.logo))
    };
    format!(
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <div style=\"max-width:800px;margin:0 auto;font-family:Arial,Helvetica,sans-serif;font-size:16px;line-height:1.6;color:#2b2b30\">{head}{inner}</div>"
    )
}

fn about(text: &str, c: &crate::orders::Company) -> String {
    // "12345 Ort (Ortsteil)"
    let place = c.zip_city.split('(').next().unwrap_or_default();
    let place = place.trim_start_matches(|x: char| x.is_ascii_digit() || x.is_whitespace()).trim();
    let text = if place.is_empty() { text.replace(" aus {ort}", "") } else { text.to_string() };
    text.replace("{firma}", c.name.trim()).replace("{ort}", place).trim().to_string()
}

/// The text about the seller as it is in `sent`, what eBay got, with everything after it.
pub fn sent_about(sent: &str) -> Option<String> {
    sent.split_once(ABOUT_START).map(|(_, x)| from_html(x, &|_| None))
}

/// Whole description of an article with the lines Layra adds at the end. `title` stands in for an
/// empty text.
pub fn page(db: &Db, text: &str, title: &str, look: &Look, url: &dyn Fn(i64) -> Option<String>) -> String {
    let mut d = body(text, color(&look.color), url);
    if d.is_empty() {
        d = format!("<p>{}</p>", html(title));
    }
    let c = db.company();
    let about = about(&look.about, &c);
    if !about.is_empty() {
        d += &format!("{ABOUT_START}{}</div>", body(&format!("## {ABOUT_TITLE}\n{about}"), color(&look.color), &|_| None));
    }
    let small = "margin:0 0 6px;font-size:13px;color:#66666e";
    let mut foot = String::new();
    if c.small_business {
        foot += &format!("<p style=\"{small}\">Gemäß § 19 UStG wird keine Umsatzsteuer berechnet.</p>");
    }
    if !c.name.is_empty() {
        foot += &format!("<p style=\"{small}\">{}</p>", html(&c.name));
    }
    if !foot.is_empty() {
        d += &format!("<div style=\"margin-top:28px;padding-top:14px;border-top:1px solid #e4e4e8\">{foot}</div>");
    }
    framed(look, &d)
}

// ---------- back from eBay ----------

enum Piece<'a> {
    Text(&'a str),
    /// (name in lower case, closing, all of it)
    Tag(String, bool, &'a str),
}

fn pieces(h: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut rest = h;
    while !rest.is_empty() {
        let at = rest.find('<').unwrap_or(rest.len());
        if at > 0 {
            out.push(Piece::Text(&rest[..at]));
            rest = &rest[at..];
            continue;
        }
        let end = rest.find('>').map_or(rest.len(), |e| e + 1);
        let tag = &rest[..end];
        let name = tag.trim_start_matches(['<', '/']);
        let name: String = name.chars().take_while(char::is_ascii_alphanumeric).collect();
        out.push(Piece::Tag(name.to_ascii_lowercase(), tag.starts_with("</"), tag));
        rest = &rest[end..];
    }
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> &'a str {
    tag.split_once(&format!(" {name}=\"")).and_then(|(_, x)| x.split_once('"')).map_or("", |x| x.0)
}

/// Resolves entities. eBay may use some that Layra does not write.
fn decode(t: &str) -> String {
    const NAMES: [(&str, char); 20] = [
        ("amp", '&'), ("lt", '<'), ("gt", '>'), ("quot", '"'), ("apos", '\''), ("nbsp", ' '), ("auml", 'ä'), ("ouml", 'ö'), ("uuml", 'ü'), ("Auml", 'Ä'), ("Ouml", 'Ö'),
        ("Uuml", 'Ü'), ("szlig", 'ß'), ("sect", '§'), ("euro", '€'), ("times", '×'), ("deg", '°'), ("bdquo", '„'), ("ldquo", '“'), ("rdquo", '”'),
    ];
    let mut out = String::with_capacity(t.len());
    let mut rest = t;
    while let Some(at) = rest.find('&') {
        out += &rest[..at];
        rest = &rest[at..];
        let known = rest[1..].split_once(';').and_then(|(name, after)| {
            let c = match name.strip_prefix('#') {
                Some(n) => n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32),
                None => NAMES.iter().find(|x| x.0 == name).map(|x| x.1),
            };
            c.map(|c| (c, after))
        });
        match known {
            Some((c, after)) => {
                out.push(c);
                rest = after;
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    (out + rest).replace('\u{a0}', " ")
}

/// Whether two descriptions say something different. eBay may write the HTML in another way than
/// it got it, that is no change.
pub fn differs(a: &str, b: &str) -> bool {
    let words = |h: &str| {
        let t: String = pieces(h).iter().filter_map(|p| if let Piece::Text(t) = p { Some(*t) } else { None }).collect();
        decode(&t).chars().filter(|c| !c.is_whitespace()).collect::<String>()
    };
    a != b && words(a) != words(b)
}

/// HTML of a description → text with marks. `find` knows the pictures by their address.
pub fn from_html(h: &str, find: &dyn Fn(&str) -> Option<i64>) -> String {
    // stands for the indent within a list, which must outlive the trimming
    const INDENT: char = '\u{1}';
    let mut out = String::new();
    // open lists: the number of the last step, None in a list without numbers
    let mut lists: Vec<Option<u32>> = Vec::new();
    let (mut item, mut note, mut cell) = (false, false, 0);
    let fresh = |out: &mut String| {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
    };
    for p in pieces(h) {
        let (name, close, tag) = match &p {
            Piece::Text(t) => {
                let t = decode(t).replace(['\n', '\r'], " ");
                let start = out.is_empty() || out.ends_with('\n') || out.ends_with(INDENT);
                out += if start { t.trim_start() } else { &t };
                continue;
            }
            Piece::Tag(n, c, t) => (n.as_str(), *c, *t),
        };
        match (name, close) {
            ("br", _) => {
                out.push('\n');
                if item {
                    out.push(INDENT);
                } else if note {
                    out += "> ";
                }
            }
            ("p", true) => out += "\n\n",
            ("div", true) if !item => out.push('\n'),
            ("h1" | "h2" | "h3" | "h4", false) => out += "\n\n## ",
            ("h1" | "h2" | "h3" | "h4", true) => out.push('\n'),
            ("b" | "strong", _) => out += "**",
            ("blockquote", false) => {
                out += "\n\n> ";
                note = true;
            }
            ("blockquote", true) => {
                out += "\n\n";
                note = false;
            }
            ("ul", false) => lists.push(None),
            ("ol", false) => lists.push(Some(0)),
            ("ul" | "ol" | "table", true) => {
                if name != "table" {
                    lists.pop();
                }
                item = false;
                out += "\n\n";
            }
            ("li", false) => {
                fresh(&mut out);
                match lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        out += &format!("{n}. ");
                    }
                    _ => out += "- ",
                }
                item = true;
            }
            ("li", true) => item = false,
            ("tr", false) => {
                fresh(&mut out);
                out += "- ";
                cell = 0;
            }
            ("td" | "th", false) => {
                if cell > 0 {
                    out += if cell == 1 { ": " } else { ", " };
                }
                cell += 1;
            }
            ("img", false) => {
                let Some(id) = find(&decode(attr(tag, "src"))) else { continue };
                fresh(&mut out);
                if item {
                    out.push(INDENT);
                }
                out += &format!("![](bild:{id}{})\n", if attr(tag, "style").contains("48%") { " klein" } else { "" });
            }
            _ => {}
        }
    }
    let lines: Vec<String> = out.lines().map(|l| l.trim()).map(|l| if l.trim_start_matches(INDENT).is_empty() { String::new() } else { l.replace(INDENT, "  ") }).collect();
    let mut t = lines.join("\n").replace("****", "");
    while t.contains("\n\n\n") {
        t = t.replace("\n\n\n", "\n\n");
    }
    t.trim().to_string()
}

// ---------- the pictures ----------

/// The logo as eBay has it. Its address is for one of the two sites only.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Logo {
    url: String,
    until: String,
    sandbox: bool,
    sum: u32,
}

const LOGO_SETTING: &str = "ebay_logo_picture";

fn there(url: &str, until: &str) -> bool {
    !url.is_empty() && crate::shop_articles::parse(until).is_some_and(|t| t > chrono::Utc::now() + chrono::Duration::days(SPARE_DAYS))
}

impl Db {
    /// Its number is the time: browsers and the shop keep a picture under it, none may come back.
    pub fn add_text_image(&self, data: &[u8]) -> DbResult<i64> {
        static LAST: AtomicI64 = AtomicI64::new(0);
        if !matches!(crate::ebay::picture_type(data), Some("image/jpeg" | "image/png" | "image/webp")) {
            return Err("Das ist kein Bild (JPG, PNG, WebP)".into());
        }
        let c = self.c();
        let last: i64 = c.query_row("SELECT COALESCE(MAX(id), 0) FROM text_images", [], |r| r.get(0)).map_err(err)?;
        let id = chrono::Utc::now().timestamp_millis().max(last + 1).max(LAST.load(Ordering::Relaxed) + 1);
        LAST.store(id, Ordering::Relaxed);
        c.execute("INSERT INTO text_images (id, data) VALUES (?1, ?2)", params![id, data]).map_err(err)?;
        Ok(id)
    }

    pub fn text_image(&self, id: i64) -> DbResult<Option<Vec<u8>>> {
        self.c().query_row("SELECT data FROM text_images WHERE id = ?1", params![id], |r| r.get(0)).optional().map_err(err)
    }

    /// (id, address at eBay, until when it is there) of all pictures.
    fn text_image_urls(&self) -> DbResult<Vec<(i64, String, String)>> {
        let rows = self.c().query_all("SELECT id, eps_url, eps_until FROM text_images", params![]).map_err(err)?;
        rows.iter().map(|r| Ok((r.get(0usize)?, r.get(1usize)?, r.get(2usize)?))).collect::<crate::sql::Result<_>>().map_err(err)
    }

    fn logo_picture(&self) -> Logo {
        self.setting(LOGO_SETTING).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }
}

/// Description of an article for eBay, with the pictures and the logo that eBay has.
pub fn ebay_html(db: &Db, s: &EbaySettings, text: &str, title: &str) -> String {
    let l = db.logo_picture();
    let logo = if s.look_logo && l.sandbox == s.sandbox && db.logo().is_some() { l.url } else { String::new() };
    let urls = if pictures(text).is_empty() { Vec::new() } else { db.text_image_urls().unwrap_or_default() };
    let url = |id: i64| urls.iter().find(|x| x.0 == id && !x.1.is_empty()).map(|x| x.1.clone());
    page(db, text, title, &Look { color: s.look_color.clone(), logo, name: db.company().name, about: s.about.clone() }, &url)
}

/// The logo as eBay takes it: at least 500 pixels, and white where it is transparent, because eBay
/// makes JPEGs.
fn logo_for_ebay(data: &[u8]) -> DbResult<Vec<u8>> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(data));
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut r = dec.read_info().map_err(err)?;
    let mut px = vec![0; r.output_buffer_size().ok_or("zu groß")?];
    let i = r.next_frame(&mut px).map_err(err)?;
    let (w, h, n) = (i.width as usize, i.height as usize, i.color_type.samples());
    let k = 500usize.div_ceil(w.max(h)).max(1);
    let mut rgb = Vec::with_capacity(w * h * k * k * 3);
    for y in 0..h * k {
        for x in 0..w * k {
            let p = &px[(y / k * w + x / k) * n..][..n];
            let a = u32::from(p[n - 1]);
            for c in 0..3 {
                let v = u32::from(if n < 3 { p[0] } else { p[c] });
                rgb.push(((v * a + 255 * (255 - a)) / 255) as u8);
            }
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, (w * k) as u32, (h * k) as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut f| f.write_image_data(&rgb)).map_err(err)?;
    Ok(out)
}

/// Uploads what the description of an article needs and eBay does not have (any more).
pub(crate) async fn upload(db: &Db, api: &Api, text: &str) -> DbResult<()> {
    let wanted: HashSet<i64> = pictures(text).into_iter().collect();
    if !wanted.is_empty() {
        for (id, url, until) in db.text_image_urls()?.into_iter().filter(|x| wanted.contains(&x.0)) {
            if there(&url, &until) {
                continue;
            }
            let Some(data) = db.text_image(id)? else { continue };
            let kind = crate::ebay::picture_type(&data).unwrap_or("image/jpeg");
            let u = api.upload(&format!("bild.{}", kind.trim_start_matches("image/")), kind, data).await.map_err(|e| format!("Bild in der Beschreibung: {e}"))?;
            db.c().execute("UPDATE text_images SET eps_url = ?2, eps_until = ?3 WHERE id = ?1", params![id, u.url, u.until]).map_err(err)?;
        }
    }
    let Some(logo) = db.logo().filter(|_| api.s.look_logo) else { return Ok(()) };
    let (have, sum) = (db.logo_picture(), crate::zip::crc32(&logo));
    if (have.sandbox, have.sum) == (api.s.sandbox, sum) && there(&have.url, &have.until) {
        return Ok(());
    }
    // the article goes online without the logo rather than not at all
    let sent = match logo_for_ebay(&logo) {
        Ok(png) => api.upload("logo.png", "image/png", png).await,
        Err(e) => Err(e),
    };
    let l = match sent {
        Ok(u) => Logo { url: u.url, until: u.until, sandbox: api.s.sandbox, sum },
        Err(e) => {
            tracing::warn!("eBay: Logo für die Beschreibungen: {e}");
            Logo::default()
        }
    };
    db.set_setting(LOGO_SETTING, &serde_json::to_string(&l).map_err(err)?)
}

/// Whether eBay soon deletes a picture of a description that is online.
pub fn due(db: &Db, sent: &str) -> DbResult<bool> {
    let used: Vec<String> = pieces(sent).iter().filter_map(|p| if let Piece::Tag(n, false, t) = p { (n == "img").then(|| decode(attr(t, "src"))) } else { None }).collect();
    if used.is_empty() {
        return Ok(false);
    }
    let mut fine: HashSet<String> = db.text_image_urls()?.into_iter().filter(|x| there(&x.1, &x.2)).map(|x| x.1).collect();
    let l = db.logo_picture();
    if there(&l.url, &l.until) {
        fine.insert(l.url);
    }
    Ok(used.iter().any(|u| !fine.contains(u)))
}

/// The picture that has this address at eBay.
pub fn find(db: &Db) -> impl Fn(&str) -> Option<i64> {
    let urls = db.text_image_urls().unwrap_or_default();
    move |u| urls.iter().find(|x| !x.1.is_empty() && x.1 == u).map(|x| x.0)
}

/// Deletes pictures that no description uses any more.
pub fn clean_up(db: &Db, now: chrono::DateTime<chrono::Utc>) -> DbResult<usize> {
    let before = (now - chrono::Duration::days(UNUSED_DAYS)).timestamp_millis();
    let old: Vec<i64> = db.text_image_urls()?.into_iter().map(|x| x.0).filter(|id| *id < before).collect();
    if old.is_empty() {
        return Ok(0);
    }
    let mut used = HashSet::new();
    for table in ["ebay_products", "etsy_products", "products"] {
        let rows = db.c().query_all(&format!("SELECT description FROM {table} WHERE description LIKE '%](bild:%'"), params![]).map_err(err)?;
        for r in &rows {
            used.extend(pictures(&r.get::<_, String>(0usize).map_err(err)?));
        }
    }
    let mut n = 0;
    for id in old.iter().filter(|id| !used.contains(id)) {
        n += db.c().execute("DELETE FROM text_images WHERE id = ?1", params![id]).map_err(err)?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUIDE: &str = "Ein Halter für <Kabel>.\nZweite **dicke** Zeile\n\n## Eckdaten\n- Material: PLA\n- Farbe: Schwarz\n\n## Montage\n1. Loch bohren\n  Tiefe 30 mm\n  ![](bild:7 klein)\n  ![](bild:8 klein)\n2. Festschrauben\n\n> Nicht zu fest anziehen.\n\n![](bild:9)\n\n## Lieferumfang\n- 1x Halter\n- 2x Schraube";

    fn url(id: i64) -> Option<String> {
        Some(format!("https://i/{id}?a=1&b=2"))
    }

    fn back(h: &str) -> String {
        from_html(h, &|u| u.strip_prefix("https://i/")?.strip_suffix("?a=1&b=2")?.parse().ok())
    }

    #[test]
    fn a_description_survives_the_way_to_ebay_and_back() {
        let h = body(GUIDE, DEFAULT_COLOR, &url);
        assert_eq!(back(&h), GUIDE);
        assert!(h.contains("&lt;Kabel&gt;.<br>Zweite <b>dicke</b> Zeile"));
        assert_eq!((h.matches("<table").count(), h.matches("<tr>").count(), h.matches("<ol").count(), h.matches("<img").count()), (1, 2, 1, 3));
        assert!(h.contains("<li style=\"margin:0 0 6px\"><span>1x Halter</span></li>"), "{h}");
        assert!(h.contains("https://i/7?a=1&amp;b=2"));
        // eBay does not have the pictures: the text stays
        assert!(!body(GUIDE, DEFAULT_COLOR, &|_| None).contains("<img"));
        // what eBay got from older versions
        assert_eq!(back("<p>A<br>B</p><h3>Eckdaten</h3><ul><li>PLA</li><li>Rot</li></ul><p>Ende &amp; aus</p>"), "A\nB\n\n## Eckdaten\n- PLA\n- Rot\n\nEnde & aus");
    }

    #[test]
    fn the_name_stands_next_to_the_logo() {
        let look = |logo: &str| Look { logo: logo.into(), name: "Mirra's <Print> Lab".into(), ..Default::default() };
        let h = framed(&look("https://i/l"), "<p>Text</p>");
        assert!(h.contains(&format!("{} <span style=\"color:{DEFAULT_COLOR}\">Lab</span></p>", html("Mirra's <Print>"))), "{h}");
        // a paragraph of its own, which is dropped like the one at the end
        assert_eq!(back(&h), "Mirra's <Print> Lab\n\nText");
        assert!(!framed(&look(""), "").contains("Lab"));
    }

    #[test]
    fn marks() {
        let steps = |t| match &parse(t)[..] {
            [Block::Steps(l)] => l.len(),
            _ => 0,
        };
        assert_eq!(steps("1. a\n\n2. b\n3. c"), 3);
        assert_eq!(steps("1. a\n![](bild:1)\n\n2. b"), 2);
        assert_eq!(steps("24. Dezember"), 0);
        assert_eq!(parse("- a\n\n- b").len(), 2);
        assert_eq!(parse("![](bild:x)"), vec![Block::Text(vec![Line::Text("![](bild:x)".into())])]);
        assert_eq!(pictures(GUIDE), vec![7, 8, 9]);
        assert_eq!(inline("2 ** 3"), "2 ** 3");
        assert_eq!(without_pictures("**A**\n![](bild:1)\nB"), "A\nB");
        assert_eq!((color("#12abEF"), color("red;}"), color("#ä12345")), ("#12abEF", DEFAULT_COLOR, DEFAULT_COLOR));
    }

    #[test]
    fn another_way_to_write_it_is_no_change() {
        let h = body(GUIDE, DEFAULT_COLOR, &url);
        assert!(!differs(&h, &h.replace(" style=", "\n STYLE=").replace("<br>", "<br />\n").replace('ö', "&ouml;").replace('ß', "&#223;")));
        assert!(differs(&h, &h.replace("Schwarz", "Rot")));
    }

    #[test]
    fn a_small_logo_grows_and_gets_a_white_ground() {
        let mut small = Vec::new();
        let mut enc = png::Encoder::new(&mut small, 200, 100);
        enc.set_color(png::ColorType::Rgba);
        enc.write_header().unwrap().write_image_data(&[[0, 0, 0, 0], [255, 0, 0, 255]].concat().repeat(10_000)).unwrap();
        let png = logo_for_ebay(&small).unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(&png)).read_info().unwrap();
        let mut px = vec![0; 600 * 300 * 3];
        let i = r.next_frame(&mut px).unwrap();
        assert_eq!((i.width, i.height, &px[6..12]), (600, 300, &[255, 255, 255, 255, 0, 0][..]));
    }

    #[test]
    fn unused_pictures_go() {
        let db = Db::open_memory();
        let png = b"\x89PNG\r\n\x1a\nx";
        let (a, b) = (db.add_text_image(png).unwrap(), db.add_text_image(png).unwrap());
        assert!(b > a && db.add_text_image(b"GIF89a").is_err());
        let p = db.create_product(&crate::orders::ProductInput { name: "Vase".into(), ..Default::default() }).unwrap();
        db.set_ebay_product(p, &crate::ebay_products::EbayProductInput { description: format!("![](bild:{a})"), ..Default::default() }).unwrap();
        let now = chrono::Utc::now();
        assert_eq!(clean_up(&db, now).unwrap(), 0);
        assert_eq!(clean_up(&db, now + chrono::Duration::days(3)).unwrap(), 1);
        assert!(db.text_image(a).unwrap().is_some() && db.text_image(b).unwrap().is_none());
    }
}
