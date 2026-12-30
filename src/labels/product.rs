//! Small labels for the products themselves: what it is, a number it can be recognized by and who
//! made it (the EU regulation on product safety wants both on the product). One PDF can hold
//! different products, and places of a started sheet are left out.

use super::*;

/// Largest and smallest scale of the text.
const SCALES: std::ops::RangeInclusive<usize> = 10..=44;

/// What is on a product label besides its name. Company data come from Firma & Rechnung.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProductDesign {
    pub logo: bool,
    pub number: bool,
    pub address: bool,
    pub email: bool,
    pub website: bool,
    /// QR code to `link`, or to the website when that is empty.
    pub qr: bool,
    pub link: String,
    /// Distance to the edge of the label in mm.
    pub padding: f64,
}

impl Default for ProductDesign {
    fn default() -> Self {
        Self { logo: true, number: true, address: true, email: true, website: false, qr: false, link: String::new(), padding: 1.5 }
    }
}

impl ProductDesign {
    pub(super) fn check(&self) -> DbResult<()> {
        if self.link.chars().count() > 300 {
            return Err("Der Link für den QR-Code darf höchstens 300 Zeichen haben".into());
        }
        if !(0.0..=20.0).contains(&self.padding) {
            return Err("Der Abstand zum Rand muss zwischen 0 und 20 mm liegen".into());
        }
        Ok(())
    }

    fn qr_code(&self, c: &Company) -> DbResult<Option<QrCode>> {
        let link = if self.link.trim().is_empty() { c.website.trim() } else { self.link.trim() };
        if self.qr && !link.is_empty() { link_code(link).map(Some) } else { Ok(None) }
    }
}

/// One product and how many labels it gets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub name: String,
    pub number: String,
    pub count: usize,
}

/// What to print, a GET parameter of the PDF link like [`Job`].
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ProductJob {
    pub sheet: Sheet,
    pub design: ProductDesign,
    pub rows: Vec<Row>,
    /// First place to print on the first sheet, from 1.
    pub start: usize,
    /// Places of the first sheet that are printed already, from 1.
    pub used: Vec<usize>,
    pub outline: bool,
}

/// The largest text up to its normal size and a bit more that fits.
fn small_fit(paras: &[Para], w: f64, h: f64) -> Vec<Line> {
    SCALES.rev().find_map(|i| lines(paras, i as f64 * 0.03, w).filter(|l| height(l) <= h)).unwrap_or_default()
}

fn para(s: &str, font: Font, size: f64, above: f64) -> Option<Para> {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    (!s.is_empty()).then(|| Para { runs: vec![(s, font)], size, spacing: 0.0, above })
}

/// Name and number, and the manufacturer.
fn texts(d: &ProductDesign, c: &Company, row: &Row) -> (Vec<Para>, Vec<Para>) {
    let number = if d.number { row.number.as_str() } else { "" };
    let head = [para(&row.name, Font::Bold, 7.0, 0.0), para(number, Font::Regular, 5.0, 0.3)];
    let mut maker = vec![para(&c.name, Font::Bold, 5.5, 0.0)];
    if d.address {
        maker.extend([&c.owner, &c.street, &c.zip_city].map(|l| para(l, Font::Regular, 5.0, 0.15)));
    }
    if d.email {
        maker.push(para(&c.email, Font::Regular, 5.0, 0.15));
    }
    if d.website {
        let site = c.website.trim().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/');
        maker.push(para(site, Font::Regular, 5.0, 0.15));
    }
    (head.into_iter().flatten().collect(), maker.into_iter().flatten().collect())
}

/// Name and number across the label, below them the logo and the manufacturer, a QR code on the
/// right at full height.
fn product_layout(sheet: &Sheet, d: &ProductDesign, c: &Company, row: &Row, logo: Option<(f64, f64)>, qr: bool) -> Vec<Item> {
    let pad = d.padding.min(sheet.label_width.min(sheet.label_height) * 0.3);
    let mut a = Area { x: pad, y: pad, w: sheet.label_width - 2.0 * pad, h: sheet.label_height - 2.0 * pad };
    let mut out = Vec::new();
    if qr {
        let size = a.h.min(a.w * 0.42);
        out.push(Item::Qr { x: a.x + a.w - size, y: a.y + (a.h - size) / 2.0, size });
        a.w -= size + 1.0;
    }
    let (head, maker) = texts(d, c, row);
    let gap = a.h * 0.05;
    let head = small_fit(&head, a.w, a.h * 0.42);
    let top = if head.is_empty() { 0.0 } else { height(&head) + gap };
    let mut b = Area { y: a.y + top, h: a.h - top, ..a };
    let mut picture = None;
    if let Some((w, h)) = logo.filter(|(w, h)| d.logo && *w > 0.0 && *h > 0.0) {
        let s = (b.w * 0.32 / w).min(b.h / h);
        picture = Some((w * s, h * s));
        b.x += w * s + 1.2;
        b.w -= w * s + 1.2;
    }
    let maker = small_fit(&maker, b.w, b.h);
    // everything together in the middle of the label
    let body = height(&maker).max(picture.map_or(0.0, |p| p.1));
    let y = a.y + (a.h - top - body) / 2.0;
    put_text(&mut out, head, a, y, false);
    if let Some((w, h)) = picture {
        out.push(Item::Logo { x: a.x, y: y + top + (body - h) / 2.0, w, h });
    }
    let text = y + top + (body - height(&maker)) / 2.0;
    put_text(&mut out, maker, b, text, false);
    out
}

fn check(sheet: &Sheet, d: &ProductDesign, rows: &[Row]) -> DbResult<()> {
    sheet.check()?;
    d.check()?;
    for r in rows {
        if r.name.trim().is_empty() {
            return Err("Auf jedes Produktetikett gehört ein Name".into());
        }
        if r.name.chars().count() > 120 || r.number.chars().count() > 60 {
            return Err("Der Name darf höchstens 120 Zeichen haben, die Nummer 60".into());
        }
    }
    Ok(())
}

/// Places to print, counted over all sheets from 0. Only the first sheet can be a started one.
fn places(per_page: usize, start: usize, used: &[usize], count: usize) -> Vec<usize> {
    (start.max(1) - 1..).filter(|i| *i >= per_page || !used.contains(&(i + 1))).take(count).collect()
}

/// The sheets as PDF. `logo` is PNG data.
pub fn render_products(job: &ProductJob, company: &Company, logo: Option<&[u8]>) -> DbResult<Vec<u8>> {
    let (sheet, d) = (&job.sheet, &job.design);
    check(sheet, d, &job.rows)?;
    let per_page = sheet.per_page();
    if job.start > per_page {
        return Err(format!("Der Bogen hat nur {per_page} Etiketten"));
    }
    let count = job.rows.iter().fold(0usize, |n, r| n.saturating_add(r.count));
    if count == 0 {
        return Err("Es ist kein Etikett ausgewählt".into());
    }
    if count > (MAX_PAGES - 1) * per_page {
        return Err(format!("Höchstens {} Bögen auf einmal", MAX_PAGES - 1));
    }
    let mut pdf = Pdf::new("Produktetiketten");
    pdf.size = (sheet.page_width, sheet.page_height);
    let mut size = None;
    if let Some(png) = logo.filter(|_| d.logo) {
        let img = Image::from_png(png)?;
        size = Some((img.width as f64, img.height as f64));
        pdf.add_image(img);
    }
    let qr = d.qr_code(company)?;
    let modules = qr.as_ref().map(qr_runs).unwrap_or_default();
    let labels: Vec<Vec<Item>> = job.rows.iter().map(|r| product_layout(sheet, d, company, r, size, qr.is_some())).collect();
    let mut todo = job.rows.iter().zip(&labels).flat_map(|(r, l)| std::iter::repeat_n(l, r.count));
    let places = places(per_page, job.start, &job.used, count);
    // a start behind the last free place leaves the first sheet out
    let first = places[0] / per_page;
    for p in first..=places[places.len() - 1] / per_page {
        let mut page = Page::default();
        if job.outline {
            outlines(&mut page, sheet);
        }
        for i in places.iter().filter(|i| **i / per_page == p) {
            let (x, y) = sheet.origin(i % per_page);
            if let Some(items) = todo.next() {
                draw(&mut page, items, &modules, x + sheet.offset_x, y + sheet.offset_y);
            }
        }
        pdf.pages.push(page);
    }
    Ok(pdf.finish())
}

/// One label per row as SVG elements in mm, and a warning when something hardly fits.
pub fn preview_products(sheet: &Sheet, d: &ProductDesign, rows: &[Row], c: &Company, logo: Option<&[u8]>) -> DbResult<(Vec<String>, Option<String>)> {
    check(sheet, d, rows)?;
    let size = match logo.filter(|_| d.logo) {
        Some(png) => crate::pdf::decode_rgb(png).map(|(w, h, _)| Some((w as f64, h as f64)))?,
        None => None,
    };
    let qr = d.qr_code(c)?;
    let modules = qr.as_ref().map(qr_runs).unwrap_or_default();
    let (mut out, mut hint) = (Vec::new(), None);
    for row in rows {
        let items = product_layout(sheet, d, c, row, size, qr.is_some());
        let sizes: Vec<f64> = items.iter().filter_map(|i| if let Item::Text { size, .. } = i { Some(*size) } else { None }).collect();
        let (head, maker) = texts(d, c, row);
        let name: String = row.name.trim().chars().take(40).collect();
        if sizes.len() < head.len() + maker.len() {
            hint = hint.or(Some(format!("„{name}“: Der Text passt nicht auf das Etikett. Kürze den Namen oder nimm etwas weg.")));
        } else if sizes.iter().any(|s| *s < 4.0) {
            hint = hint.or(Some(format!("„{name}“: Die Schrift wird sehr klein. Ein kürzerer Name oder weniger Angaben machen sie größer.")));
        }
        out.push(svg(&items, &modules));
    }
    if qr.is_some_and(|q| product_qr_size(sheet, d) / (q.size() as f64) < 0.4) {
        hint = hint.or(Some("Der QR-Code wird sehr klein. Probier vor dem Drucken aus, ob dein Handy ihn liest.".into()));
    }
    Ok((out, hint))
}

fn product_qr_size(sheet: &Sheet, d: &ProductDesign) -> f64 {
    let items = product_layout(sheet, d, &Company::default(), &Row::default(), None, true);
    items.iter().find_map(|i| if let Item::Qr { size, .. } = i { Some(*size) } else { None }).unwrap_or(0.0)
}

/// Which goods labels are wanted for.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    pub jobs: Vec<i64>,
    pub products: Vec<i64>,
    pub order: Option<i64>,
}

fn first_line(s: &str) -> String {
    s.trim().lines().next().unwrap_or("").trim().trim_start_matches("3D-Druck:").trim().chars().take(120).collect()
}

impl Db {
    /// Suggests a label for each piece. The numbers are those of the delivery note.
    pub fn product_label_rows(&self, w: &Wanted) -> DbResult<Vec<Row>> {
        let mut rows: Vec<Row> = Vec::new();
        for id in &w.products {
            let Some(p) = self.product(*id)? else { continue };
            let variants = self.variants(*id)?;
            if variants.is_empty() {
                rows.push(Row { name: first_line(&p.name), number: format!("Modellnummer LAYRA-P{id}"), count: 1 });
            }
            for v in variants {
                rows.push(Row { name: first_line(&format!("{} {}", p.name, v.name())), number: format!("Modellnummer {}", v.sku()), count: 1 });
            }
        }
        if let Some(id) = w.order {
            rows.extend(self.order_label_rows(id)?);
        }
        // several prints can be for the same booking or the same order
        let (mut moves, mut orders) = (Vec::new(), Vec::new());
        for id in &w.jobs {
            let Some(job) = self.job(*id)? else { continue };
            let stocked = self.job_label_moves(*id)?;
            if !stocked.is_empty() {
                for (m, row) in stocked {
                    if !moves.contains(&m) {
                        moves.push(m);
                        rows.push(row);
                    }
                }
                continue;
            }
            let Some(order) = self.job_order(*id)? else {
                let file = job.filename.rsplit(['/', '\\']).next().unwrap_or("");
                // the stem is lower case, the name keeps its letters
                let name: String = file.chars().take(crate::library::stem(file).chars().count()).collect();
                rows.push(Row { name: first_line(&name.replace('_', " ")), number: format!("Druck {id}"), count: 1 });
                continue;
            };
            if !orders.contains(&order) {
                orders.push(order);
                rows.extend(self.order_label_rows(order)?);
            }
        }
        Ok(rows)
    }

    fn order_label_rows(&self, id: i64) -> DbResult<Vec<Row>> {
        // the number is the last line of each position there
        let goods = self.delivery_note(id)?.items;
        Ok(goods
            .iter()
            .map(|i| Row {
                name: first_line(&i.description),
                number: i.description.lines().last().unwrap_or("").to_string(),
                count: i.quantity.ceil().clamp(1.0, 1000.0) as usize,
            })
            .collect())
    }

    /// What came on stock from a print, with the id of the booking.
    fn job_label_moves(&self, job: i64) -> DbResult<Vec<(i64, Row)>> {
        let found: Vec<(i64, i64, Option<i64>, i64)> = {
            let c = self.c();
            let mut st = c
                .prepare(
                    "SELECT id, product_id, variant_id, delta FROM stock_moves
                     WHERE reason = 'druck' AND delta > 0
                       AND (job_id = ?1 OR id IN (SELECT move_id FROM stock_move_jobs WHERE job_id = ?1)) ORDER BY id",
                )
                .map_err(|e| e.to_string())?;
            let rows = st.query_map(crate::sql::params![job], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(|e| e.to_string())?;
            rows.collect::<Result<_, _>>().map_err(|e| e.to_string())?
        };
        let mut out = Vec::new();
        for (id, product, variant, delta) in found {
            let Some(p) = self.product(product)? else { continue };
            let variant = variant.map(|v| self.variant(v)).transpose()?.flatten();
            let (name, number) = match variant {
                Some(v) => (format!("{} {}", p.name, v.name()), v.sku()),
                None => (p.name, format!("LAYRA-P{product}")),
            };
            out.push((id, Row { name: first_line(&name), number: format!("Modellnummer {number}"), count: delta as usize }));
        }
        Ok(out)
    }

    /// Saves design, sheet and printed places of the product labels.
    pub fn save_product_labels(&self, p: &ProductLabels) -> DbResult<()> {
        let mut s = self.label_settings();
        let sheet = s.sheets.iter().find(|x| x.id == p.sheet).ok_or("Den Etikettenbogen gibt es nicht mehr")?;
        let used = (1..=sheet.per_page()).filter(|n| p.used.contains(n)).collect();
        s.product = ProductLabels { used, ..p.clone() };
        self.write_label_settings(&s)
    }
}

/// Settings of the product labels, part of [`LabelSettings`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProductLabels {
    /// Id of the sheet, 0 = not set up yet (before 2.99).
    pub sheet: u32,
    /// Places of that sheet that are printed already, from 1.
    pub used: Vec<usize>,
    pub design: ProductDesign,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::Move;
    use crate::orders::ProductInput;

    fn company() -> Company {
        Company {
            name: "Mirra's PrintLab".into(),
            owner: "Erika Mustermann".into(),
            street: "Musterweg 1".into(),
            zip_city: "12345 Musterstadt".into(),
            email: "info@www.example.de".into(),
            website: "https://www.example.de/".into(),
            ..Company::default()
        }
    }

    fn row(name: &str, count: usize) -> Row {
        Row { name: name.into(), number: "Modellnummer LAYRA-P12-V3".into(), count }
    }

    #[test]
    fn sheet_is_in_the_middle_of_a4() {
        let s = Sheet::small(3);
        s.check().unwrap();
        assert_eq!(s.per_page(), 80);
        let (x, y) = s.origin(79);
        assert!((210.0 - x - s.label_width - s.margin_left).abs() < 1e-6);
        assert!((297.0 - y - s.label_height - s.margin_top).abs() < 1e-6);
    }

    #[test]
    fn content_stays_on_the_small_label() {
        let sheet = Sheet::small(3);
        for name in ["Halter", "Wandhalterung für Kopfhörer mit Kabelführung und Ablage, Schwarz / Groß"] {
            for qr in [false, true] {
                for logo in [None, Some((400.0, 396.0)), Some((900.0, 200.0))] {
                    let d = ProductDesign { qr, ..Default::default() };
                    let items = product_layout(&sheet, &d, &company(), &row(name, 1), logo, qr);
                    assert!(items.iter().filter(|i| matches!(i, Item::Text { .. })).count() >= 7, "{name}");
                    for i in &items {
                        let (l, t, r, b) = match i {
                            Item::Logo { x, y, w, h } => (*x, *y, x + w, y + h),
                            Item::Qr { x, y, size } => (*x, *y, x + size, y + size),
                            Item::Text { x, y, size, font, spacing, s } => (*x, y - size * MM_PER_PT * 0.73, x + run_width(s, *size, *font, *spacing), *y),
                        };
                        assert!(l >= 1.49 && t >= 1.49 && r <= 34.11 && b <= 15.41, "{name}: {i:?}");
                    }
                }
            }
        }
        let (svg, hint) = preview_products(&sheet, &ProductDesign::default(), &[row("Halter <b>", 1)], &company(), None).unwrap();
        assert!(svg[0].contains("Halter &lt;b&gt;"));
        assert_eq!(hint, None);
    }

    #[test]
    fn started_sheet_is_used_up_first() {
        assert_eq!(places(4, 0, &[], 2), [0, 1]);
        assert_eq!(places(4, 2, &[1, 3], 3), [1, 3, 4], "the next sheet is a new one");
        let n = |start, used: &[usize], count| {
            let job = ProductJob { sheet: Sheet::small(3), rows: vec![row("A", count), row("B", 1)], start, used: used.to_vec(), ..Default::default() };
            let s = render_products(&job, &company(), None).map(|p| String::from_utf8_lossy(&p).into_owned())?;
            Ok::<usize, String>(s.split("/Count ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().parse().unwrap())
        };
        assert_eq!(n(1, &[], 79), Ok(1));
        assert_eq!(n(1, &[5], 79), Ok(2));
        assert_eq!(n(80, &[80], 1), Ok(1), "nothing is left on the first sheet");
        assert!(n(81, &[], 1).is_err());
        assert!(n(1, &[], usize::MAX).is_err());
        let none = ProductJob { sheet: Sheet::small(3), rows: vec![row("A", 0)], ..Default::default() };
        assert!(render_products(&none, &company(), None).is_err());
    }

    #[test]
    fn rows_come_from_article_print_and_stock() {
        let db = Db::open_memory();
        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 9.0, ..Default::default() }).unwrap();
        let rows = db.product_label_rows(&Wanted { products: vec![p], ..Default::default() }).unwrap();
        assert_eq!(rows, [Row { name: "Vase".into(), number: format!("Modellnummer LAYRA-P{p}"), count: 1 }]);
        let job = db.create_job("u1", "Wand_Halter.gcode.3mf", None).unwrap();
        let rows = db.product_label_rows(&Wanted { jobs: vec![job], ..Default::default() }).unwrap();
        assert_eq!(rows, [Row { name: "Wand Halter".into(), number: format!("Druck {job}"), count: 1 }]);
        let second = db.create_job("u1", "Fuss.gcode", None).unwrap();
        db.adjust_product_stock(p, 3, &Move { job_id: Some(job), more_jobs: &[second], ..Move::new("druck") }).unwrap();
        // two prints, one booking
        let rows = db.product_label_rows(&Wanted { jobs: vec![job, second], ..Default::default() }).unwrap();
        assert_eq!(rows, [Row { name: "Vase".into(), number: format!("Modellnummer LAYRA-P{p}"), count: 3 }]);
    }

    #[test]
    fn design_and_places_are_kept() {
        let db = Db::open_memory();
        let mut p = db.label_settings().product;
        assert_eq!(p.sheet, 3);
        p.used = vec![3, 1, 99];
        p.design.logo = false;
        db.save_product_labels(&p).unwrap();
        // the page for the other labels saves without knowing of it
        db.save_label_settings(&LabelSettings::default()).unwrap();
        let s = db.label_settings().product;
        assert_eq!((s.used, s.design.logo), (vec![1, 3], false));
        assert!(db.save_product_labels(&ProductLabels { sheet: 77, ..p }).is_err());
    }
}
