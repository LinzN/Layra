//! Invoice PDF: A4 after DIN 5008 (form B, window envelope), black and white only so it
//! prints cleanly on a monochrome laser printer.

use crate::letter::Letter;
use crate::orders::{Company, Invoice};
use crate::pdf::{text_width, wrap, Font, Image, Page, Pdf};

const LEFT: f64 = 20.0;
const RIGHT: f64 = 193.0;
const BODY: f64 = 9.5;
const LINE: f64 = 4.6;
/// Content must end above this (footer below).
const BOTTOM: f64 = 262.0;

// table columns (right edges for the numbers)
const COL_DESC: f64 = 33.0;
const COL_QTY: f64 = 137.0;
const COL_UNIT: f64 = 167.0;

/// "1.234,56 €"
pub fn money(v: f64) -> String {
    let cents = (v * 100.0).round() as i64;
    let (sign, cents) = if cents < 0 { ("-", -cents) } else { ("", cents) };
    let euros = (cents / 100).to_string();
    let mut grouped = String::new();
    for (i, c) in euros.chars().enumerate() {
        if i > 0 && (euros.len() - i) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(c);
    }
    format!("{sign}{grouped},{:02} €", cents % 100)
}

fn quantity(q: f64) -> String {
    if (q - q.round()).abs() < 1e-9 {
        format!("{}", q.round() as i64)
    } else {
        format!("{q:.2}").trim_end_matches('0').replace('.', ",")
    }
}

/// "2026-12-06" → "06.12.2026"
pub fn date_de(iso: &str) -> String {
    match chrono::NaiveDate::parse_from_str(iso, "%Y-%m-%d") {
        Ok(d) => d.format("%d.%m.%Y").to_string(),
        Err(_) => iso.to_string(),
    }
}

fn non_empty(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(String::from).collect()
}

/// What the document is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Invoice,
    /// Angebot: `number` is the order number, `due_date` the date it is valid until.
    Quote,
    /// Lieferschein for the parcel, without prices: `number` is the order number, `note` tells
    /// where it was bought. It names the manufacturer and the number of each article, which the
    /// EU asks for if they are not on the product or its packaging.
    DeliveryNote,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Invoice => "Rechnung",
            Kind::Quote => "Angebot",
            Kind::DeliveryNote => "Lieferschein",
        }
    }
}

struct Writer<'a> {
    pdf: &'a mut Pdf,
    page: Page,
    y: f64,
    /// What the document is and its number.
    title: &'a str,
    number: &'a str,
    company: &'a Company,
    priced: bool,
}

impl Writer<'_> {
    fn new_page(&mut self) {
        let done = std::mem::take(&mut self.page);
        self.pdf.pages.push(done);
        // short header on follow-up pages
        let name = if self.company.name.is_empty() { self.title } else { &self.company.name };
        self.page.text(LEFT, 18.0, 10.0, Font::Bold, name);
        self.page.text_right(RIGHT, 18.0, 9.0, Font::Mono, &format!("{} {}", self.title, self.number));
        self.page.line(LEFT, 22.0, RIGHT, 22.0, 0.5);
        self.y = 32.0;
    }

    /// Logo, name and tagline left, title and number right.
    fn letterhead(&mut self, logo: Logo) {
        let mut x = LEFT;
        if let Some((idx, (iw, ih))) = logo {
            // a wide logo (with lettering) gets more room than a square icon
            let scale = (if self.company.name.is_empty() { 80.0 } else { 45.0 } / iw).min(17.0 / ih);
            let (lw, lh) = (iw * scale, ih * scale);
            self.page.image(idx, LEFT, 12.0 + (17.0 - lh) / 2.0, lw, lh);
            x = LEFT + lw + 4.0;
        }
        if !self.company.name.is_empty() {
            let has_tag = !self.company.tagline.trim().is_empty();
            let ny = if has_tag { 21.0 } else { 23.0 };
            // "Mirra's PrintLab": first word bold, the rest regular
            let (first, rest) = self.company.name.split_once(' ').map_or((self.company.name.as_str(), ""), |(a, b)| (a, b));
            self.page.text(x, ny, 17.0, Font::Bold, first);
            if !rest.is_empty() {
                let fx = x + text_width(first, 17.0, Font::Bold) + text_width(" ", 17.0, Font::Regular);
                self.page.text(fx, ny, 17.0, Font::Regular, rest);
            }
            if has_tag {
                self.page.text_spaced(x + 0.3, ny + 5.5, 6.5, Font::Mono, &self.company.tagline.trim().to_uppercase(), 0.55);
            }
        }
        self.page.text_right(RIGHT, 21.0, 21.0, Font::Bold, self.title);
        self.page.text_right(RIGHT, 27.0, 9.0, Font::Mono, &format!("Nr. {}", self.number));
        self.page.line(LEFT, 33.0, RIGHT, 33.0, 0.7);
    }

    fn ensure(&mut self, height: f64) {
        if self.y + height > BOTTOM {
            self.new_page();
        }
    }

    /// Ends the last page and puts the footer on every page since `first_page`.
    fn finish(mut self, first_page: usize) {
        let last = std::mem::take(&mut self.page);
        self.pdf.pages.push(last);
        let mut cols: [(String, Vec<String>); 3] = [
            (
                self.company.name.clone(),
                non_empty(&[&prefixed("Inhaber: ", &self.company.owner), &self.company.street, &self.company.zip_city]),
            ),
            (
                "Kontakt".into(),
                non_empty(&[&self.company.email, &self.company.website, &prefixed("Tel. ", &self.company.phone)]),
            ),
            (
                "Steuer & Bank".into(),
                non_empty(&[
                    &prefixed("Steuernummer: ", &self.company.tax_number),
                    &prefixed("Bank: ", &self.company.bank),
                    &prefixed("IBAN: ", &self.company.iban),
                    &prefixed("BIC: ", &self.company.bic),
                ]),
            ),
        ];
        if !self.priced {
            cols[2].1.clear(); // nobody pays with it
        }
        let pages = self.pdf.pages.len() - first_page;
        for (n, page) in self.pdf.pages.iter_mut().skip(first_page).enumerate() {
            page.line(LEFT, 266.0, RIGHT, 266.0, 0.3);
            for (c, (head, lines)) in cols.iter().enumerate() {
                if lines.is_empty() && c > 0 {
                    continue;
                }
                let x = LEFT + c as f64 * 60.0;
                page.text(x, 271.5, 7.5, Font::Bold, head);
                for (i, l) in lines.iter().enumerate() {
                    page.text(x, 275.5 + i as f64 * 3.6, 7.5, Font::Regular, l);
                }
            }
            if pages > 1 {
                page.text_right(RIGHT, 292.0, 7.0, Font::Regular, &format!("Seite {} von {pages}", n + 1));
            }
        }
    }

    fn table_header(&mut self) {
        let y = self.y;
        let p = &mut self.page;
        p.text(LEFT, y, 9.5, Font::Bold, "Pos.");
        p.text(COL_DESC, y, 9.5, Font::Bold, "Artikel");
        if !self.priced {
            p.text_right(RIGHT, y, 9.5, Font::Bold, "Menge");
        } else {
            p.text_right(COL_QTY, y, 9.5, Font::Bold, "Menge");
            p.text_right(COL_UNIT, y, 9.5, Font::Bold, "Einzelpreis");
            p.text_right(RIGHT, y, 9.5, Font::Bold, "Gesamt");
        }
        p.line(LEFT, y + 3.0, RIGHT, y + 3.0, 0.5);
        self.y += 10.0;
    }

    /// Paragraph of wrapped text, optionally with a bold lead-in ("Zahlung: ").
    fn paragraph(&mut self, lead: &str, text: &str, size: f64) {
        let lead_w = if lead.is_empty() { 0.0 } else { text_width(lead, size, Font::Bold) };
        let mut first = true;
        // the first line is shorter by the lead-in
        let mut rest = text.split_whitespace().collect::<Vec<_>>().join(" ");
        while !rest.is_empty() || first {
            let width = RIGHT - LEFT - if first { lead_w } else { 0.0 };
            let lines = wrap(&rest, size, Font::Regular, width);
            let line = lines.first().cloned().unwrap_or_default();
            self.ensure(LINE);
            if first && !lead.is_empty() {
                self.page.text(LEFT, self.y, size, Font::Bold, lead);
            }
            self.page.text(LEFT + if first { lead_w } else { 0.0 }, self.y, size, Font::Regular, &line);
            self.y += size * 0.5;
            rest = rest.get(line.len()..).unwrap_or("").trim_start().to_string();
            first = false;
        }
    }
}

/// Invoice list for the tax office / spreadsheet (oldest first, `;`-separated, UTF-8 with BOM).
pub fn csv(invoices: &[Invoice]) -> String {
    // Excel runs a text that starts like a formula, and the name may come from a shop request
    let csv_field = |s: &str| {
        let text = s.replace('"', "\"\"").replace(['\r', '\n', '\t'], " ");
        let text = text.trim();
        format!("\"{}{text}\"", if text.starts_with(['=', '+', '-', '@']) { "'" } else { "" })
    };
    let amount = |v: f64| format!("{v:.2}").replace('.', ",");
    let mut out = String::from("\u{feff}Rechnungsnummer;Rechnungsdatum;Leistungsdatum;Kunde;Auftrag;Betrag;Status;Fällig;Bezahlt am\r\n");
    for i in invoices.iter().rev() {
        out += &[
            csv_field(&i.number),
            date_de(&i.date),
            date_de(&i.service_date),
            csv_field(&i.customer_name),
            i.order_id.map(crate::orders::order_number).unwrap_or_default(),
            amount(i.total),
            i.status.clone(),
            date_de(&i.due_date),
            i.paid_date.as_deref().map(date_de).unwrap_or_default(),
        ]
        .join(";");
        out += "\r\n";
    }
    out
}

/// Render the invoice. `logo` is PNG data.
pub fn render(inv: &Invoice, company: &Company, logo: Option<&[u8]>) -> Result<Vec<u8>, String> {
    render_doc(inv, company, logo, Kind::Invoice)
}

/// Render an invoice, a quote or a delivery note.
pub fn render_doc(inv: &Invoice, company: &Company, logo: Option<&[u8]>, kind: Kind) -> Result<Vec<u8>, String> {
    render_docs(&[(inv, kind)], None, company, logo)
}

/// Several documents in one PDF, each with its own pages, the letter at the end.
pub fn render_docs(docs: &[(&Invoice, Kind)], letter: Option<&Letter>, company: &Company, logo: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let titles: Vec<String> =
        docs.iter().map(|(inv, kind)| format!("{} {}", kind.title(), inv.number)).chain(letter.map(|l| format!("{} {}", l.title, l.number))).collect();
    let mut pdf = Pdf::new(&titles.join(", "));
    let logo = match logo {
        Some(png) => {
            let img = Image::from_png(png)?;
            let size = (img.width as f64, img.height as f64);
            Some((pdf.add_image(img), size))
        }
        None => None,
    };
    for (inv, kind) in docs {
        draw(&mut pdf, inv, company, logo, *kind);
    }
    if let Some(l) = letter {
        draw_letter(&mut pdf, l, company, logo);
    }
    Ok(pdf.finish())
}

/// The image in the PDF and its size in pixels.
type Logo = Option<(usize, (f64, f64))>;

/// Adds the pages of one document.
fn draw(pdf: &mut Pdf, inv: &Invoice, company: &Company, logo: Logo, kind: Kind) {
    let quote = kind == Kind::Quote;
    let priced = kind != Kind::DeliveryNote;
    let first_page = pdf.pages.len();
    let mut w = Writer {
        pdf,
        page: Page::default(),
        y: 0.0,
        title: kind.title(),
        number: &inv.number,
        company,
        priced,
    };
    w.letterhead(logo);

    // fold and punch marks
    w.page.line(4.0, 105.0, 8.0, 105.0, 0.2);
    w.page.line(4.0, 148.5, 10.0, 148.5, 0.2);

    // ---- address window (DIN 5008 form B)
    let return_line = non_empty(&[&company.name, &company.owner, &company.street, &company.zip_city]).join(" · ");
    if !return_line.is_empty() {
        let size = if text_width(&return_line, 6.5, Font::Regular) > 82.0 { 5.5 } else { 6.5 };
        w.page.text(LEFT, 47.0, size, Font::Regular, &return_line);
        w.page.line(LEFT, 48.0, LEFT + text_width(&return_line, size, Font::Regular), 48.0, 0.15);
    }
    let mut ay = 54.5;
    w.page.text(LEFT, ay, 10.5, Font::Bold, &inv.customer_name);
    for l in inv.customer_address.lines().map(str::trim).filter(|l| !l.is_empty()).take(5) {
        ay += 5.2;
        w.page.text(LEFT, ay, 10.5, Font::Regular, l);
    }

    // ---- info block
    let mut info: Vec<(&str, String)> = match kind {
        Kind::Quote => vec![("Angebotsdatum", date_de(&inv.date)), ("Gültig bis", date_de(&inv.due_date))],
        Kind::Invoice => vec![("Rechnungsdatum", date_de(&inv.date)), ("Liefer-/Leistungsdatum", date_de(&inv.service_date))],
        Kind::DeliveryNote => vec![("Datum", date_de(&inv.date))],
    };
    if kind == Kind::Invoice {
        if let Some(o) = inv.order_id {
            info.push(("Auftragsnummer", crate::orders::order_number(o)));
        }
        if inv.status != "bezahlt" && inv.payment != "bar" {
            info.push(("Zahlbar bis", date_de(&inv.due_date)));
        }
    }
    let mut iy = 47.0;
    for (k, v) in &info {
        w.page.text(130.0, iy, 8.5, Font::Regular, k);
        w.page.text_right(RIGHT, iy, 8.5, Font::Bold, v);
        iy += 5.2;
    }
    if !priced {
        w.page.text(130.0, iy, 8.5, Font::Regular, &inv.note);
    }

    // ---- greeting and positions
    w.y = 94.0;
    if inv.status == "storniert" {
        w.page.text(LEFT, w.y, 13.0, Font::Bold, "Diese Rechnung wurde storniert.");
        w.y += 7.0;
    } else {
        let greeting = if quote { &company.quote_greeting } else { &company.greeting };
        if !greeting.trim().is_empty() {
            w.page.text(LEFT, w.y, 13.0, Font::Bold, greeting.trim());
            w.y += 7.0;
        }
    }
    let intro = match kind {
        Kind::Quote => company.quote_intro.as_str(),
        Kind::Invoice => company.intro.as_str(),
        Kind::DeliveryNote => "In diesem Paket findest du:",
    };
    if !intro.trim().is_empty() {
        let name = if company.name.is_empty() { "uns" } else { &company.name };
        w.paragraph("", &intro.replace("{name}", name), BODY);
    }
    w.y += 8.0;
    w.table_header();

    for (n, item) in inv.items.iter().enumerate() {
        // first line of the description is the article, further lines are details
        let mut desc = item.description.lines().map(str::trim).filter(|l| !l.is_empty());
        let title = desc.next().unwrap_or("");
        let details: Vec<&str> = desc.collect();
        let title_lines = wrap(title, BODY, Font::Bold, COL_QTY - 18.0 - COL_DESC);
        let detail_lines: Vec<String> = details
            .iter()
            .flat_map(|d| wrap(d, 8.0, Font::Regular, COL_QTY - 18.0 - COL_DESC))
            .collect();
        let h = title_lines.len() as f64 * LINE + detail_lines.len() as f64 * 3.8 + 4.0;
        if w.y + h > BOTTOM {
            w.new_page();
            w.table_header();
        }
        let y = w.y;
        let p = &mut w.page;
        p.text(LEFT, y, BODY, Font::Regular, &format!("{}", n + 1));
        let mut ly = y;
        for l in &title_lines {
            p.text(COL_DESC, ly, BODY, Font::Bold, l);
            ly += LINE;
        }
        p.gray(0.25);
        for l in &detail_lines {
            ly -= 0.6;
            p.text(COL_DESC, ly, 8.0, Font::Regular, l);
            ly += 4.4;
        }
        p.gray(0.0);
        p.text_right(if priced { COL_QTY } else { RIGHT }, y, BODY, Font::Regular, &quantity(item.quantity));
        if priced {
            p.text_right(COL_UNIT, y, BODY, Font::Regular, &money(item.unit_price));
            p.text_right(RIGHT, y, BODY, Font::Regular, &money(item.total));
        }
        w.y = ly + 4.0;
    }
    w.page.gray(0.45);
    w.page.line(LEFT, w.y - 5.0, RIGHT, w.y - 5.0, 0.2);
    w.page.gray(0.0);

    // ---- total
    if priced {
        w.ensure(32.0);
        let tx = 125.0;
        w.y += 3.0;
        w.page.line(tx, w.y - 4.0, RIGHT, w.y - 4.0, 0.5);
        w.y += 3.0;
        w.page.text(tx, w.y, 10.5, Font::Bold, "Gesamtbetrag");
        w.page.text_right(RIGHT, w.y + 0.3, 15.0, Font::Bold, &money(inv.total));
        w.y += 14.0;
    }

    if priced && company.small_business {
        w.ensure(16.0);
        w.page.rounded_rect(LEFT, w.y - 6.5, RIGHT - LEFT, 11.0, 2.0, 0.35);
        w.page.text(LEFT + 5.0, w.y, 9.0, Font::Regular, "Gemäß § 19 UStG wird keine Umsatzsteuer berechnet (Kleinunternehmerregelung).");
        w.y += 13.0;
    }

    let by = crate::orders::paid_by(&inv.payment);
    let payment = if inv.status == "bezahlt" {
        let on = inv.paid_date.as_deref().map(date_de).unwrap_or_default();
        format!("Der Betrag wurde am {on} {by}{}beglichen.", if by.is_empty() { "" } else { " " })
    } else if inv.payment == "bar" {
        "Den Betrag bezahlst du bar bei der Übergabe.".to_string()
    } else if inv.payment == "paypal" {
        let to = prefixed(" an ", company.paypal.trim());
        format!("Bitte bezahle den Betrag bis zum {} per PayPal{to} und gib dabei die Rechnungsnummer {} an.", date_de(&inv.due_date), inv.number)
    } else if !company.iban.trim().is_empty() {
        format!(
            "Bitte überweise den Betrag bis zum {} unter Angabe der Rechnungsnummer {} auf das unten genannte Konto.",
            date_de(&inv.due_date),
            inv.number
        )
    } else {
        format!("Bitte begleiche den Betrag bis zum {}.", date_de(&inv.due_date))
    };
    if quote {
        w.paragraph(
            "Gültigkeit: ",
            &format!("Dieses Angebot gilt bis zum {}. Kaufen und bezahlen kannst du es bei eBay, den Link bekommst du per E-Mail.", date_de(&inv.due_date)),
            BODY,
        );
    } else if !priced {
        w.y += 4.0;
        w.paragraph("", "Stimmt etwas nicht? Schreib uns, wir kümmern uns darum.", BODY);
        w.y += 3.0;
        let maker = non_empty(&[&company.maker(), &company.street, &company.zip_city, &company.email]).join(", ");
        w.paragraph("Hersteller: ", &maker, BODY);
    } else if inv.status != "storniert" {
        w.paragraph("Zahlung: ", &payment, BODY);
    }
    if priced && !inv.note.trim().is_empty() {
        w.y += 3.0;
        w.paragraph("", inv.note.trim(), BODY);
    }
    if kind == Kind::Invoice && !company.closing_text.trim().is_empty() {
        w.y += 3.0;
        w.paragraph("", company.closing_text.trim(), BODY);
    }

    w.finish(first_page);
}

/// Adds the letter for the parcel. It gets smaller type rather than a second page.
fn draw_letter(pdf: &mut Pdf, l: &Letter, company: &Company, logo: Logo) {
    /// Everything as single lines with the room above them.
    fn lines(l: &Letter, size: f64) -> Vec<(f64, f64, Font, f64, String)> {
        let step = size * 0.5;
        let mut out = vec![(0.0, size + 2.5, Font::Bold, 0.0, l.greeting.clone())];
        let mut gap = step * 1.7;
        let mut heading = false;
        for line in l.text.lines().map(str::trim) {
            if line.is_empty() {
                // a heading stays close to its text
                if !heading {
                    gap = gap.max(step * 1.7);
                }
                continue;
            }
            heading = line.starts_with('#');
            if let Some(h) = line.strip_prefix('#') {
                gap = gap.max(step * 2.2);
                for t in wrap(h.trim_start_matches('#').trim(), size + 1.0, Font::Bold, RIGHT - LEFT) {
                    out.push((std::mem::replace(&mut gap, step).max(step), size + 1.0, Font::Bold, 0.0, t));
                }
                gap = step * 1.3;
            } else if let Some(t) = line.strip_prefix("- ").or_else(|| line.strip_prefix("• ")) {
                for (n, t) in wrap(t, size, Font::Regular, RIGHT - LEFT - 5.0).into_iter().enumerate() {
                    if n == 0 {
                        out.push((gap, size, Font::Regular, 1.0, "•".into()));
                        gap = 0.0;
                    }
                    out.push((std::mem::replace(&mut gap, step), size, Font::Regular, 5.0, t));
                }
                gap = step * 1.2;
            } else {
                for t in wrap(line, size, Font::Regular, RIGHT - LEFT) {
                    out.push((std::mem::replace(&mut gap, step), size, Font::Regular, 0.0, t));
                }
                gap = step;
            }
        }
        gap = step * 2.2;
        for t in l.closing.lines() {
            out.push((std::mem::replace(&mut gap, step), size, Font::Regular, 0.0, t.to_string()));
        }
        out
    }
    const TOP: f64 = 48.0;
    /// Side of the QR codes next to the signature, and its height from the first line of the
    /// signature down to the caption.
    const QR: f64 = 24.0;
    const QR_DOWN: f64 = QR + 0.5;
    let signature = l.closing.lines().count();
    let fits = |size: &f64| {
        let all = lines(l, *size);
        let height = |v: &[(f64, f64, Font, f64, String)]| v.iter().map(|l| l.0).sum::<f64>();
        let code = if !l.codes.is_empty() { height(&all[..=all.len() - signature.max(1)]) + QR_DOWN } else { 0.0 };
        TOP + height(&all).max(code) <= BOTTOM
    };
    let size = [11.0, 10.5, 10.0, 9.5, 9.0].into_iter().find(fits).unwrap_or(10.0);
    let first_page = pdf.pages.len();
    let mut w = Writer { pdf, page: Page::default(), y: TOP, title: l.title, number: &l.number, company, priced: false };
    w.letterhead(logo);
    let all = lines(l, size);
    let signed = all.len() - signature.max(1);
    for (n, (gap, size, font, x, text)) in all.into_iter().enumerate() {
        w.y += gap;
        w.ensure(0.0);
        if n == signed && !l.codes.is_empty() {
            w.ensure(QR_DOWN);
        }
        for (i, (code, caption)) in l.codes.iter().rev().enumerate().filter(|_| n == signed) {
            let (left, top) = (RIGHT - 2.0 - QR - i as f64 * (QR + 14.0), w.y - 4.0);
            w.page.fill_rects(crate::labels::qr_runs(code).into_iter().map(|[x, y, bw, bh]| [left + x * QR, top + y * QR, bw * QR, bh * QR]));
            w.page.text_right(left + (QR + text_width(caption, 8.0, Font::Regular)) / 2.0, top + QR + 4.0, 8.0, Font::Regular, caption);
        }
        w.page.text(LEFT + x, w.y, size, font, &text);
    }
    w.finish(first_page);
}

fn prefixed(prefix: &str, v: &str) -> String {
    if v.trim().is_empty() {
        String::new()
    } else {
        format!("{prefix}{}", v.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::InvoiceItem;

    /// The drawing commands of each page.
    fn pages(pdf: &[u8]) -> Vec<String> {
        let start: Vec<usize> = pdf.windows(7).enumerate().filter(|(_, w)| w == b"stream\n").map(|(i, _)| i + 7).collect();
        let data = start.iter().filter_map(|i| miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[*i..]).ok());
        data.map(|d| String::from_utf8_lossy(&d).into_owned()).collect()
    }

    #[test]
    fn names_are_no_formulas_in_the_list() {
        let db = crate::db::Db::open_memory();
        for name in ["=HYPERLINK(\"http://x\")", " \t@SUM(1)", "Max \"M\" Muster"] {
            let o = db.create_order(&crate::orders::OrderInput { customer_name: name.into(), ..Default::default() }).unwrap();
            db.add_item(o, &crate::orders::ItemInput { description: "Vase".into(), unit_price: 1.0, ..Default::default() }).unwrap();
            db.create_invoice(o, &Default::default()).unwrap();
        }
        let list = csv(&db.invoices().unwrap());
        for field in [";\"'=HYPERLINK(\"\"http://x\"\")\";", ";\"'@SUM(1)\";", ";\"Max \"\"M\"\" Muster\";"] {
            assert!(list.contains(field), "{field} in {list}");
        }
    }

    #[test]
    fn formats() {
        assert_eq!(money(1234.5), "1.234,50 €");
        assert_eq!(money(12.99), "12,99 €");
        assert_eq!(money(0.0), "0,00 €");
        assert_eq!(money(1234567.0), "1.234.567,00 €");
        assert_eq!(quantity(2.0), "2");
        assert_eq!(quantity(1.5), "1,5");
        assert_eq!(date_de("2026-12-06"), "06.12.2026");
    }

    /// Writes a sample to $LAYRA_SAMPLE_PDF (logo from $LAYRA_SAMPLE_LOGO): cargo test sample -- --ignored
    #[test]
    #[ignore]
    fn sample() {
        let logo = std::env::var("LAYRA_SAMPLE_LOGO").ok().map(|p| std::fs::read(p).unwrap());
        let inv = Invoice {
            id: 1, number: "PL-2026-0001".into(), order_id: Some(3), date: "2026-12-06".into(),
            service_date: "2026-12-05".into(), due_date: "2026-12-20".into(),
            customer_name: "Erika Mustermann".into(), customer_address: "Musterweg 12\n12345 Musterstadt".into(),
            customer_email: String::new(),
            items: vec![
                InvoiceItem { description: "3D-gedruckter Hase (Bunny)\nFarbe: Schwarz · Material: PLA".into(), quantity: 2.0, unit_price: 12.99, total: 25.98 },
                InvoiceItem { description: "Gehäuse V3 für Sensorplatine, zweifarbig (weiß/rot), inkl. Einlegemuttern M3".into(), quantity: 1.0, unit_price: 34.5, total: 34.5 },
                InvoiceItem { description: "Versand DHL Paket".into(), quantity: 1.0, unit_price: 5.49, total: 5.49 },
            ],
            total: 65.97, note: String::new(), status: "offen".into(), paid_date: None, created: String::new(), payment: String::new(),
        };
        let company = Company {
            name: "Mirra's PrintLab".into(), tagline: "3D-Druck · Shop · eigene STL drucken".into(), owner: "Niklas Linz".into(), street: "Bezirksstraße 109".into(),
            zip_city: "66440 Niederwürzbach".into(), email: "info@mirras-printlab.de".into(), website: "www.mirras-printlab.de".into(),
            tax_number: "12/345/67890".into(), bank: "Musterbank".into(), iban: "DE00 1234 5678 9012 3456 78".into(), bic: "MUSTDEXXX".into(),
            invoice_prefix: "PL-{YYYY}-".into(), ..Company::default()
        };
        let pdf = render(&inv, &company, logo.as_deref()).unwrap();
        std::fs::write(std::env::var("LAYRA_SAMPLE_PDF").unwrap(), pdf).unwrap();
    }

    #[test]
    fn renders_many_positions_on_several_pages() {
        let inv = Invoice {
            id: 1,
            number: "PL-2026-0001".into(),
            order_id: Some(3),
            date: "2026-12-06".into(),
            service_date: "2026-12-05".into(),
            due_date: "2026-12-20".into(),
            customer_name: "Erika Mustermann".into(),
            customer_address: "Musterweg 1\n12345 Musterstadt".into(),
            customer_email: String::new(),
            items: (0..40)
                .map(|i| InvoiceItem {
                    description: format!("3D-gedruckter Hase (Bunny) schwarz, PLA, Variante {i} mit etwas längerer Beschreibung"),
                    quantity: 1.0,
                    unit_price: 12.99,
                    total: 12.99,
                })
                .collect(),
            total: 519.6,
            note: String::new(),
            status: "offen".into(),
            paid_date: None,
            created: String::new(),
            payment: String::new(),
        };
        let company = Company { name: "Mirra's PrintLab".into(), iban: "DE00 0000".into(), ..Company::default() };
        let pdf = render(&inv, &company, None).unwrap();
        let s = String::from_utf8_lossy(&pdf);
        let count: usize = s.split("/Count ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().parse().unwrap();
        assert!(count > 1, "multi-page expected, got {count}");

        // with the delivery note in one file: each counts its own pages
        let short = Invoice { items: inv.items[..1].to_vec(), ..inv.clone() };
        let pdf = render_docs(&[(&short, Kind::DeliveryNote), (&inv, Kind::Invoice)], None, &company, None).unwrap();
        let s = String::from_utf8_lossy(&pdf);
        assert!(s.contains(&format!("/Count {} ", count + 1)) && s.contains("Lieferschein PL-2026-0001, Rechnung PL-2026-0001"));
        let pages = pages(&pdf);
        let numbers: Vec<&str> = pages.iter().map(|p| p.split("(Seite ").nth(1).and_then(|r| r.split(')').next()).unwrap_or("")).collect();
        let expected: Vec<String> = std::iter::once(String::new()).chain((1..=count).map(|n| format!("{n} von {count}"))).collect();
        assert_eq!(numbers, expected);
        assert!(pages[0].contains("(Lieferschein)") && !pages[0].contains("12,99") && pages[1].contains("(Rechnung)"));
    }

    #[test]
    fn letter_goes_last_and_fits_one_page() {
        let inv = Invoice { number: "A-1".into(), items: vec![InvoiceItem { description: "Vase".into(), quantity: 1.0, unit_price: 0.0, total: 0.0 }], ..Default::default() };
        let mut l = Letter { title: "Gut zu wissen", number: "A-1".into(), greeting: "Hallo Max,".into(), text: "danke!\n\n## Material\n- PLA\n- hart".into(), closing: "Viele Grüße\nNiklas".into(), codes: Vec::new() };
        let of = |l: &Letter| pages(&render_docs(&[(&inv, Kind::DeliveryNote)], Some(l), &Company::default(), None).unwrap());
        let p = of(&l);
        assert!(p.len() == 2 && p[1].contains("(Hallo Max,)") && p[1].contains("(Material)") && !p[1].contains("##") && p[1].contains("(hart)"));
        l.text = "Ein Satz, der etwas länger ist und darum eine ganze Zeile auf dem Papier braucht, mindestens.\n".repeat(40);
        assert_eq!(of(&l).len(), 2, "smaller type");
        // the code needs more room than the signature
        l.codes = vec![(crate::labels::link_code("https://g.page/r/abc/review").unwrap(), "Bewertung bei Google")];
        l.text = "Zeile\n".repeat(39);
        let p = of(&l);
        assert!(p.len() == 2 && p[1].contains("(Bewertung bei Google)") && p[1].contains(" re"));
        l.text = "Ein Satz, der etwas länger ist und darum eine ganze Zeile auf dem Papier braucht, mindestens.\n".repeat(120);
        assert!(of(&l).len() > 3);
    }
}
