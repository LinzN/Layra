//! Orders (Aufträge) with their positions, invoices and the company data printed on them.
//!
//! An order collects tracked prints and free positions (work, shipping, …). An invoice is
//! a frozen copy of an order at the time it was written: later changes to the order do not
//! change an issued invoice. Invoices are never deleted, only cancelled, so no
//! number is ever used twice.

use crate::db::{Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS orders (
    id               INTEGER PRIMARY KEY,
    title            TEXT NOT NULL DEFAULT '',
    customer_name    TEXT NOT NULL DEFAULT '',
    customer_address TEXT NOT NULL DEFAULT '',
    customer_email   TEXT NOT NULL DEFAULT '',
    status           TEXT NOT NULL DEFAULT 'offen',
    note             TEXT NOT NULL DEFAULT '',
    created          TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS order_items (
    id          INTEGER PRIMARY KEY,
    order_id    INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    job_id      INTEGER UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    quantity    REAL NOT NULL DEFAULT 1,
    unit_price  REAL NOT NULL DEFAULT 0,
    cost        REAL NOT NULL DEFAULT 0,
    position    INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS order_items_order ON order_items(order_id);
CREATE TABLE IF NOT EXISTS invoices (
    id               INTEGER PRIMARY KEY,
    number           TEXT NOT NULL UNIQUE,
    order_id         INTEGER,
    date             TEXT NOT NULL,
    service_date     TEXT NOT NULL DEFAULT '',
    due_date         TEXT NOT NULL DEFAULT '',
    customer_name    TEXT NOT NULL DEFAULT '',
    customer_address TEXT NOT NULL DEFAULT '',
    customer_email   TEXT NOT NULL DEFAULT '',
    items_json       TEXT NOT NULL,
    total            REAL NOT NULL DEFAULT 0,
    note             TEXT NOT NULL DEFAULT '',
    status           TEXT NOT NULL DEFAULT 'offen',
    paid_date        TEXT,
    created          TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS order_files (
    id           INTEGER PRIMARY KEY,
    order_id     INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    content_type TEXT NOT NULL DEFAULT 'application/octet-stream',
    size         INTEGER NOT NULL DEFAULT 0,
    data         BLOB NOT NULL,
    created      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS order_files_order ON order_files(order_id);
CREATE TABLE IF NOT EXISTS products (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    price       REAL NOT NULL DEFAULT 0,
    cost        REAL NOT NULL DEFAULT 0,
    archived    INTEGER NOT NULL DEFAULT 0
);
"#;

/// The random part of order and invoice numbers has five digits: 10000 to 99999.
const RANDOM_FIRST: i64 = 10_000;
const RANDOM_COUNT: i64 = 90_000;

fn random_number() -> DbResult<i64> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(err)?;
    Ok(RANDOM_FIRST + (u64::from_le_bytes(b) % RANDOM_COUNT as u64) as i64)
}

/// The number customers see. The id of an order is its date plus a random number, so
/// 2026122548213 is "A-20261225-48213". Older orders keep the number their customers know:
/// "A-12" (before 2.38.0) or just "48213" (2.38.0).
pub fn order_number(id: i64) -> String {
    let (date, random) = (id / 100_000, id % 100_000);
    match id {
        _ if date > 0 => format!("A-{date}-{random:05}"),
        _ if id >= RANDOM_FIRST => id.to_string(),
        _ => format!("A-{id}"),
    }
}

/// Reads a number as typed by a customer ("A-20261225-48213", "a 20261225 48213", "A-12").
pub fn parse_order_number(s: &str) -> Option<i64> {
    let digits: String = s.trim().trim_start_matches(['A', 'a']).chars().filter(|c| *c != '-' && !c.is_whitespace()).collect();
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Id for a new order (see [`order_number`]). Numbers of deleted orders that an invoice, a mail
/// or a sale still refers to are not given out again.
fn free_order_id(c: &crate::sql::Conn, date: chrono::NaiveDate) -> DbResult<i64> {
    use chrono::Datelike;
    let day = date.year() as i64 * 10_000 + date.month() as i64 * 100 + date.day() as i64;
    for _ in 0..1000 {
        let id = day * 100_000 + random_number()?;
        if !order_id_used(c, id)? {
            return Ok(id);
        }
    }
    Err("Keine freie Auftragsnummer gefunden".into())
}

fn order_id_used(c: &crate::sql::Conn, id: i64) -> DbResult<bool> {
    let rows = c
        .query_all(
            "SELECT 1 FROM orders WHERE id = ?1
             UNION ALL SELECT 1 FROM invoices WHERE order_id = ?1
             UNION ALL SELECT 1 FROM mail_log WHERE order_id = ?1
             UNION ALL SELECT 1 FROM stock_moves WHERE order_id = ?1
             UNION ALL SELECT 1 FROM ebay_listings WHERE order_id = ?1
             UNION ALL SELECT 1 FROM ebay_orders WHERE order_id = ?1
             UNION ALL SELECT 1 FROM etsy_orders WHERE order_id = ?1",
            params![id],
        )
        .map_err(err)?;
    Ok(!rows.is_empty())
}

pub const ORDER_STATUS: &[&str] = &["anfrage", "angebot", "offen", "in_arbeit", "fertig", "abgerechnet", "storniert"];

/// Columns added after 2.4 (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("orders", "source", "TEXT NOT NULL DEFAULT ''"),
    ("orders", "reference", "TEXT NOT NULL DEFAULT ''"),
    ("orders", "message", "TEXT NOT NULL DEFAULT ''"),
    ("orders", "language", "TEXT NOT NULL DEFAULT 'de'"),
    ("orders", "discount_code", "TEXT NOT NULL DEFAULT ''"),
    ("order_items", "discount", "INTEGER NOT NULL DEFAULT 0"),
    ("order_items", "product_id", "INTEGER"),
    ("order_items", "variant_id", "INTEGER"),
    ("order_items", "pieces", "INTEGER NOT NULL DEFAULT 1"),
    ("order_items", "to_print", "INTEGER NOT NULL DEFAULT 0"),
    ("order_files", "sliced", "TEXT NOT NULL DEFAULT ''"),
    ("orders", "carrier", "TEXT NOT NULL DEFAULT ''"),
    ("orders", "tracking", "TEXT NOT NULL DEFAULT ''"),
    ("invoices", "payment", "TEXT NOT NULL DEFAULT ''"),
];
pub const INVOICE_STATUS: &[&str] = &["offen", "bezahlt", "storniert"];

/// Ways to pay an order that is not bought on eBay or Etsy, with the words for the invoice.
pub const PAYMENTS: &[(&str, &str)] = &[("ueberweisung", "per Überweisung"), ("paypal", "per PayPal"), ("bar", "bar")];

/// "per PayPal", empty if the way to pay is not known.
pub fn paid_by(payment: &str) -> &'static str {
    PAYMENTS.iter().find(|(k, _)| *k == payment).map_or("", |(_, t)| t)
}

/// Company data printed on invoices (Einstellungen → Firma & Rechnung).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Company {
    pub name: String,
    /// Line below the name in the letterhead, e.g. "3D-Druck aus Blieskastel".
    pub tagline: String,
    pub owner: String,
    pub street: String,
    pub zip_city: String,
    pub email: String,
    pub phone: String,
    pub website: String,
    pub tax_number: String,
    pub bank: String,
    pub iban: String,
    pub bic: String,
    /// Address or paypal.me link for customers who pay with PayPal.
    pub paypal: String,
    /// Link to review the business on Google, as a QR code on the letter in the parcel.
    pub google_review: String,
    /// Start of the invoice number, `{YYYY}`/`{YY}`, `{MM}` and `{DD}` become the invoice date:
    /// `PL-{YYYY}{MM}{DD}-` → `PL-20261225-48213`.
    pub invoice_prefix: String,
    pub payment_days: u32,
    /// Small business (§ 19 UStG): no VAT, with the legal note on the invoice.
    pub small_business: bool,
    /// Headline above the positions.
    pub greeting: String,
    /// Text below the headline; `{name}` is the company name.
    pub intro: String,
    /// Text at the end, e.g. a thank-you note.
    pub closing_text: String,
    /// Days a quote (Angebot) is valid.
    pub quote_days: u32,
    /// Headline and intro of a quote.
    pub quote_greeting: String,
    pub quote_intro: String,
}

impl Company {
    /// Who makes the articles: a trade name that is not registered needs the owner's name next to it.
    pub fn maker(&self) -> String {
        let (name, owner) = (self.name.trim(), self.owner.trim());
        if name.contains(owner) || owner.is_empty() {
            name.to_string()
        } else if name.is_empty() {
            owner.to_string()
        } else {
            format!("{name}, {owner}")
        }
    }
}

impl Default for Company {
    fn default() -> Self {
        Self {
            name: String::new(),
            tagline: String::new(),
            owner: String::new(),
            street: String::new(),
            zip_city: String::new(),
            email: String::new(),
            phone: String::new(),
            website: String::new(),
            tax_number: String::new(),
            bank: String::new(),
            iban: String::new(),
            paypal: String::new(),
            google_review: String::new(),
            bic: String::new(),
            invoice_prefix: "RE-{YYYY}{MM}{DD}-".into(),
            payment_days: 14,
            small_business: true,
            greeting: "Vielen Dank für deine Bestellung!".into(),
            intro: "Für deinen Einkauf bei {name} stellen wir dir folgende Leistungen in Rechnung:".into(),
            closing_text: String::new(),
            quote_days: crate::shop_articles::DAYS as u32,
            quote_greeting: "Vielen Dank für deine Anfrage!".into(),
            quote_intro: "Gerne biete ich dir folgende Leistungen an:".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Order {
    pub id: i64,
    pub title: String,
    pub customer_name: String,
    pub customer_address: String,
    pub customer_email: String,
    pub status: String,
    pub note: String,
    pub created: String,
    /// "shop" for requests from the shop, else empty.
    pub source: String,
    /// Reference of the source, e.g. the shop's request id.
    pub reference: String,
    /// Message of the customer.
    pub message: String,
    /// "de" or "en", for mails to the customer.
    pub language: String,
    /// Discount code used in this order (Layra code or eBay coupon), else empty.
    #[serde(default)]
    pub discount_code: String,
}

/// A file attached to an order (e.g. the customer's STL).
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct OrderFile {
    pub id: i64,
    pub order_id: i64,
    pub name: String,
    pub content_type: String,
    pub size: i64,
    pub created: String,
    /// Print time and filament, if it is a sliced file of the owner.
    pub sliced: Option<crate::slicer::Sliced>,
}

const FILE_COLS: &str = "id, order_id, name, content_type, size, created, sliced";

fn row_file(r: &crate::sql::Row) -> crate::sql::Result<OrderFile> {
    Ok(OrderFile {
        id: r.get(0)?,
        order_id: r.get(1)?,
        name: r.get(2)?,
        content_type: r.get(3)?,
        size: r.get(4)?,
        created: r.get(5)?,
        sliced: serde_json::from_str(&r.get::<_, String>(6)?).ok(),
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct OrderInput {
    pub title: String,
    pub customer_name: String,
    pub customer_address: String,
    pub customer_email: String,
    pub status: Option<String>,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: i64,
    pub order_id: i64,
    pub job_id: Option<i64>,
    pub description: String,
    pub quantity: f64,
    pub unit_price: f64,
    /// Production cost (for the margin overview, never printed).
    pub cost: f64,
    pub position: i64,
    /// Position written by the discount code of the order (kept up to date by Layra).
    #[serde(default)]
    pub discount: bool,
    /// Catalog article (and its variant) this position was made from.
    #[serde(default)]
    pub product_id: Option<i64>,
    #[serde(default)]
    pub variant_id: Option<i64>,
    /// How many pieces of it one is, more than 1 for a set.
    #[serde(default)]
    pub pieces: i64,
    /// The article was not on stock and has to be printed for this order.
    #[serde(default)]
    pub to_print: bool,
}

impl Item {
    /// Pieces to fetch, print and pack: the quantity, of a set all that is in it.
    pub fn count(&self) -> f64 {
        self.quantity * self.pieces.max(1) as f64
    }
    pub fn total(&self) -> f64 {
        round2(self.quantity * self.unit_price)
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ItemInput {
    pub job_id: Option<i64>,
    pub description: String,
    pub quantity: Option<f64>,
    pub unit_price: f64,
    pub cost: f64,
}

/// A position as frozen on an invoice.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct InvoiceItem {
    pub description: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub total: f64,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Invoice {
    pub id: i64,
    pub number: String,
    pub order_id: Option<i64>,
    pub date: String,
    pub service_date: String,
    pub due_date: String,
    pub customer_name: String,
    pub customer_address: String,
    pub customer_email: String,
    pub items: Vec<InvoiceItem>,
    pub total: f64,
    pub note: String,
    pub status: String,
    pub paid_date: Option<String>,
    pub created: String,
    /// One of [`PAYMENTS`], empty if not known (or bought on eBay or Etsy, see the note).
    pub payment: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct InvoiceInput {
    /// YYYY-MM-DD, default today.
    pub date: Option<String>,
    /// Delivery / service date, default the invoice date.
    pub service_date: Option<String>,
    pub note: String,
    /// One of [`PAYMENTS`] or empty.
    pub payment: String,
    /// The money is there already.
    pub paid: bool,
    /// Send it to the customer by mail.
    pub mail: bool,
    /// The order has an invoice, this one comes on top.
    pub again: bool,
}

/// A catalog article (shop product or service) with a fixed price.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Product {
    pub id: i64,
    pub name: String,
    /// Further lines printed below the name (details).
    pub description: String,
    pub price: f64,
    /// Production cost, for the profit overview.
    pub cost: f64,
    pub archived: bool,
    /// Finished pieces on stock; also the quantity offered on eBay.
    pub stock: i64,
    /// Storage place of the finished pieces.
    pub location: String,
    /// Shipping method (Versandart): its eBay policy and the shipping position in orders.
    pub shipping_id: Option<i64>,
    /// Pieces one print gives; finished prints go on stock by themselves (0 = they do not).
    pub print_pieces: i64,
    /// Below this stock the article is on the to-do list to be printed again (0 = never).
    pub min_stock: i64,
    /// Shown first on the start page of the shop.
    pub favorite: bool,
    /// Not on eBay all the time: the shop shows it with a button to ask for it.
    pub on_request: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProductInput {
    pub name: String,
    pub description: String,
    pub price: f64,
    pub cost: f64,
    pub archived: bool,
    /// None keeps the current stock.
    pub stock: Option<i64>,
    /// Where the finished pieces are stored; None keeps it.
    pub location: Option<String>,
    /// Shipping method; None keeps it, 0 removes it.
    pub shipping_id: Option<i64>,
    /// None keeps them.
    pub print_pieces: Option<i64>,
    pub min_stock: Option<i64>,
    /// Only on request in the shop; None keeps it.
    pub on_request: Option<bool>,
    /// What one print takes, e.g. from a sliced file; None keeps it.
    pub calc: Option<crate::item_calc::ItemCalc>,
}

/// A customer from earlier orders.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Customer {
    pub name: String,
    pub address: String,
    pub email: String,
    pub orders: i64,
}

pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn today() -> chrono::NaiveDate {
    chrono::Local::now().date_naive()
}

fn parse_date(s: &str) -> DbResult<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").map_err(|_| format!("Ungültiges Datum: {s}"))
}

fn row_order(r: &crate::sql::Row) -> crate::sql::Result<Order> {
    Ok(Order {
        id: r.get(0)?,
        title: r.get(1)?,
        customer_name: r.get(2)?,
        customer_address: r.get(3)?,
        customer_email: r.get(4)?,
        status: r.get(5)?,
        note: r.get(6)?,
        created: r.get(7)?,
        source: r.get(8)?,
        reference: r.get(9)?,
        message: r.get(10)?,
        language: r.get(11)?,
        discount_code: r.get(12)?,
    })
}
const ORDER_COLS: &str =
    "id, title, customer_name, customer_address, customer_email, status, note, created, source, reference, message, language, discount_code";

fn row_item(r: &crate::sql::Row) -> crate::sql::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        order_id: r.get(1)?,
        job_id: r.get(2)?,
        description: r.get(3)?,
        quantity: r.get(4)?,
        unit_price: r.get(5)?,
        cost: r.get(6)?,
        position: r.get(7)?,
        discount: r.get::<_, i64>(8)? != 0,
        product_id: r.get(9)?,
        variant_id: r.get(10)?,
        to_print: r.get::<_, i64>(11)? != 0,
        pieces: r.get(12)?,
    })
}
const ITEM_COLS: &str = "id, order_id, job_id, description, quantity, unit_price, cost, position, discount, product_id, variant_id, to_print, pieces";

fn row_product(r: &crate::sql::Row) -> crate::sql::Result<Product> {
    Ok(Product {
        id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        price: r.get(3)?,
        cost: r.get(4)?,
        archived: r.get::<_, i64>(5)? != 0,
        stock: r.get(6)?,
        location: r.get(7)?,
        shipping_id: r.get(8)?,
        print_pieces: r.get(9)?,
        min_stock: r.get(10)?,
        favorite: r.get::<_, i64>(11)? != 0,
        on_request: r.get::<_, i64>(12)? != 0,
    })
}
const PRODUCT_COLS: &str = "id, name, description, price, cost, archived, stock, location, shipping_id, print_pieces, min_stock, favorite, on_request";

fn row_invoice(r: &crate::sql::Row) -> crate::sql::Result<Invoice> {
    let items: String = r.get(9)?;
    Ok(Invoice {
        id: r.get(0)?,
        number: r.get(1)?,
        order_id: r.get(2)?,
        date: r.get(3)?,
        service_date: r.get(4)?,
        due_date: r.get(5)?,
        customer_name: r.get(6)?,
        customer_address: r.get(7)?,
        customer_email: r.get(8)?,
        items: serde_json::from_str(&items).unwrap_or_default(),
        total: r.get(10)?,
        note: r.get(11)?,
        status: r.get(12)?,
        paid_date: r.get(13)?,
        created: r.get(14)?,
        payment: r.get(15)?,
    })
}
const INVOICE_COLS: &str = "id, number, order_id, date, service_date, due_date, customer_name, customer_address, \
     customer_email, items_json, total, note, status, paid_date, created, payment";

/// Fills in the date: `RE-{YYYY}{MM}{DD}-` → `RE-20261225-`.
fn fill_prefix(template: &str, date: chrono::NaiveDate) -> String {
    [("{YYYY}", "%Y"), ("{YY}", "%y"), ("{MM}", "%m"), ("{DD}", "%d")]
        .iter()
        .fold(template.to_string(), |s, (key, f)| s.replace(key, &date.format(f).to_string()))
}

/// Number of a new invoice: prefix plus a random number, `RE-20261225-48213`. Invoices are never
/// deleted, so no number is given out twice.
pub fn new_invoice_number(existing: &[String], prefix_template: &str, date: chrono::NaiveDate) -> DbResult<String> {
    let prefix = fill_prefix(prefix_template, date);
    for _ in 0..1000 {
        let number = format!("{prefix}{}", random_number()?);
        if !existing.contains(&number) {
            return Ok(number);
        }
    }
    Err("Keine freie Rechnungsnummer gefunden, bitte das Präfix ändern".into())
}

/// Until 2.38 invoices were counted per year (`RE-{YYYY}-`). Puts month and day into the stored
/// prefix, once: whoever takes them out again later keeps it that way.
pub fn date_invoice_prefix(c: &crate::sql::Conn) -> DbResult<()> {
    let get = |key: &str| c.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get::<_, String>(0)).optional().map_err(err);
    if get("invoice_prefix_dated")?.is_some() {
        return Ok(());
    }
    if let Some(mut company) = get("company")?.and_then(|v| serde_json::from_str::<Company>(&v).ok()) {
        let p = &company.invoice_prefix;
        if !p.contains("{MM}") && !p.contains("{DD}") {
            let year = if p.contains("{YYYY}") { "{YYYY}" } else { "{YY}" };
            company.invoice_prefix = p.replacen(year, &format!("{year}{{MM}}{{DD}}"), 1);
            c.execute("UPDATE settings SET value = ?1 WHERE key = 'company'", params![serde_json::to_string(&company).map_err(err)?]).map_err(err)?;
        }
    }
    c.execute("INSERT INTO settings (key, value) VALUES ('invoice_prefix_dated', '1')", []).map_err(err)?;
    Ok(())
}

impl Db {
    // ---------- company & logo ----------

    pub fn company(&self) -> Company {
        let mut c: Company = self.setting_json("company").unwrap_or_default();
        // a quote is bought on eBay, and there it ends after 28 days
        c.quote_days = c.quote_days.min(crate::shop_articles::DAYS as u32);
        c
    }

    pub fn save_company(&self, c: &Company) -> DbResult<()> {
        if c.invoice_prefix.contains(['/', '\\']) {
            return Err("Das Präfix darf keinen Schrägstrich enthalten".into());
        }
        let review = c.google_review.trim();
        if !review.is_empty() && (review.contains(char::is_whitespace) || !review.contains('.') || crate::labels::link_code(review).is_err()) {
            return Err("Der Google-Bewertungslink ist kein gültiger Link".into());
        }
        self.set_setting("company", &serde_json::to_string(c).map_err(err)?)
    }

    /// The logo as PNG bytes.
    pub fn logo(&self) -> Option<Vec<u8>> {
        use base64::Engine;
        let v = self.setting("logo")?;
        base64::engine::general_purpose::STANDARD.decode(v).ok()
    }

    pub fn save_logo(&self, png: Option<&[u8]>) -> DbResult<()> {
        use base64::Engine;
        match png {
            Some(b) => {
                crate::pdf::Image::from_png(b)?;
                self.set_setting("logo", &base64::engine::general_purpose::STANDARD.encode(b))
            }
            None => self.drop_setting("logo"),
        }
    }

    /// A setting, None if there is none yet. Should the database not answer, it is the value read
    /// last: many settings are read, changed and written back, and that must not empty them.
    pub(crate) fn setting(&self, key: &str) -> Option<String> {
        let read = || self.c().query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get::<_, String>(0)).optional();
        self.once("setting", key, || Ok::<_, String>(self.last_setting(key, read().map_err(err)))).unwrap_or_default()
    }

    pub(crate) fn drop_setting(&self, key: &str) -> DbResult<()> {
        self.c().execute("DELETE FROM settings WHERE key = ?1", params![key]).map_err(err)?;
        Ok(())
    }

    pub(crate) fn setting_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.setting(key).and_then(|v| serde_json::from_str(&v).ok())
    }

    pub(crate) fn set_setting(&self, key: &str, value: &str) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(err)?;
        Ok(())
    }

    // ---------- orders ----------

    pub fn orders(&self) -> DbResult<Vec<Order>> {
        let c = self.c();
        let mut st = c
            .prepare(&format!(
                "SELECT {ORDER_COLS} FROM orders ORDER BY CASE status WHEN 'anfrage' THEN 0 WHEN 'storniert' THEN 3 WHEN 'abgerechnet' THEN 2 ELSE 1 END, created DESC, id DESC"
            ))
            .map_err(err)?;
        let rows = st.query_map([], row_order).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Orders there is still something to do for.
    pub fn open_orders(&self) -> DbResult<Vec<Order>> {
        let rows = self
            .c()
            .query_all(&format!("SELECT {ORDER_COLS} FROM orders WHERE status NOT IN ('abgerechnet', 'storniert') ORDER BY CASE status WHEN 'anfrage' THEN 0 ELSE 1 END, created DESC, id DESC"), [])
            .map_err(err)?;
        rows.iter().map(row_order).collect::<Result<_, _>>().map_err(err)
    }

    /// The order made from the request the shop sent under this number.
    pub fn shop_order(&self, reference: &str) -> DbResult<Option<Order>> {
        if reference.trim().is_empty() {
            return Ok(None);
        }
        self.c()
            .query_row(&format!("SELECT {ORDER_COLS} FROM orders WHERE source = 'shop' AND reference = ?1 ORDER BY created DESC LIMIT 1"), params![reference.trim()], row_order)
            .optional()
            .map_err(err)
    }

    pub fn order(&self, id: i64) -> DbResult<Option<Order>> {
        Ok(self.select_of(Of::Order, "order", id, &format!("SELECT {ORDER_COLS}, id FROM orders WHERE id {IN_LIST}"), row_order)?.pop())
    }

    pub fn create_order(&self, o: &OrderInput) -> DbResult<i64> {
        self.atomic(|| {
            let status = o.status.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "offen".into());
            if !ORDER_STATUS.contains(&status.as_str()) {
                return Err("Ungültiger Status".into());
            }
            let c = self.c();
            let id = free_order_id(&c, today())?;
            c.execute(
                "INSERT INTO orders (id, title, customer_name, customer_address, customer_email, note, status, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, o.title.trim(), o.customer_name.trim(), o.customer_address.trim(), o.customer_email.trim(), o.note, status, crate::db::now()],
            )
            .map_err(err)?;
            Ok(id)
        })
    }

    /// A request from the shop: an order with the status "anfrage".
    pub fn create_request(&self, o: &OrderInput, source: &str, reference: &str, message: &str, language: &str) -> DbResult<i64> {
        self.atomic(|| {
            let id = self.create_order(&OrderInput { status: Some("anfrage".into()), ..o.clone() })?;
            let lang = if language.eq_ignore_ascii_case("en") { "en" } else { "de" };
            self.c()
                .execute(
                    "UPDATE orders SET source = ?1, reference = ?2, message = ?3, language = ?4 WHERE id = ?5",
                    params![source, reference.trim(), message.trim(), lang, id],
                )
                .map_err(err)?;
            Ok(id)
        })
    }

    pub fn set_order_status(&self, id: i64, status: &str) -> DbResult<()> {
        if !ORDER_STATUS.contains(&status) {
            return Err("Ungültiger Status".into());
        }
        self.c().execute("UPDATE orders SET status = ?1 WHERE id = ?2", params![status, id]).map_err(err)?;
        Ok(())
    }

    /// Carrier (as eBay calls it) and tracking number of a parcel that Layra does not get from
    /// eBay or Etsy.
    pub fn order_parcel(&self, id: i64) -> DbResult<(String, String)> {
        let row = self.select_of(Of::Order, "parcel", id, &format!("SELECT carrier, tracking, id FROM orders WHERE id {IN_LIST}"), |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(row.into_iter().next().unwrap_or_default())
    }

    pub fn set_order_parcel(&self, id: i64, carrier: &str, tracking: &str) -> DbResult<()> {
        let number: String = tracking.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
        if number.len() > 40 {
            return Err("Die Sendungsnummer ist zu lang".into());
        }
        if !crate::ebay_orders::CARRIERS.iter().any(|(k, _)| *k == carrier) {
            return Err("Unbekannter Versanddienst".into());
        }
        self.c().execute("UPDATE orders SET carrier = ?2, tracking = ?3 WHERE id = ?1", params![id, carrier, number]).map_err(err)?;
        Ok(())
    }

    // ---------- files ----------

    pub fn add_file(&self, order_id: i64, name: &str, content_type: &str, data: &[u8]) -> DbResult<i64> {
        if self.order(order_id)?.is_none() {
            return Err("Auftrag nicht gefunden".into());
        }
        let name: String = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("datei")
            .chars()
            .filter(|c| !c.is_control() && *c != '"')
            .collect();
        let name = if name.trim().is_empty() { "datei".to_string() } else { name.trim().to_string() };
        let c = self.c();
        c.execute(
            "INSERT INTO order_files (order_id, name, content_type, size, data, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![order_id, name, content_type, data.len() as i64, data, crate::db::now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn files(&self, order_id: i64) -> DbResult<Vec<OrderFile>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {FILE_COLS} FROM order_files WHERE order_id = ?1 ORDER BY id")).map_err(err)?;
        let rows = st.query_map(params![order_id], row_file).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Keeps what the slicer wrote into the file.
    pub fn set_file_sliced(&self, id: i64, s: &crate::slicer::Sliced) -> DbResult<()> {
        let text = serde_json::to_string(s).map_err(err)?;
        self.c().execute("UPDATE order_files SET sliced = ?2 WHERE id = ?1", params![id, text]).map_err(err)?;
        Ok(())
    }

    /// File with its content.
    pub fn file(&self, id: i64) -> DbResult<Option<(OrderFile, Vec<u8>)>> {
        self.c()
            .query_row(&format!("SELECT {FILE_COLS}, data FROM order_files WHERE id = ?1"), params![id], |r| Ok((row_file(r)?, r.get(7)?)))
            .optional()
            .map_err(err)
    }

    pub fn delete_file(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM order_files WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }

    pub fn update_order(&self, id: i64, o: &OrderInput) -> DbResult<()> {
        let status = o.status.clone().unwrap_or_else(|| "offen".into());
        if !ORDER_STATUS.contains(&status.as_str()) {
            return Err("Ungültiger Status".into());
        }
        let n = self
            .c()
            .execute(
                "UPDATE orders SET title=?1, customer_name=?2, customer_address=?3, customer_email=?4, status=?5, note=?6 WHERE id=?7",
                params![o.title.trim(), o.customer_name.trim(), o.customer_address.trim(), o.customer_email.trim(), status, o.note, id],
            )
            .map_err(err)?;
        if n == 0 {
            return Err("Auftrag nicht gefunden".into());
        }
        Ok(())
    }

    /// Deletes an order with its positions, files, mails and all else that names the customer. The
    /// prints and invoices stay.
    pub fn delete_order(&self, id: i64) -> DbResult<()> {
        self.atomic(|| {
            let c = self.c();
            for sql in [
                "DELETE FROM mail_log WHERE order_id = ?1",
                "DELETE FROM inbox WHERE order_id = ?1",
                "DELETE FROM ebay_listings WHERE order_id = ?1",
                "UPDATE ebay_orders SET asked_name = NULL WHERE order_id = ?1",
                "DELETE FROM orders WHERE id = ?1",
            ] {
                c.execute(sql, params![id]).map_err(err)?;
            }
            Ok(())
        })
    }

    pub fn items(&self, order_id: i64) -> DbResult<Vec<Item>> {
        self.select_of(Of::Order, "items", order_id, &format!("SELECT {ITEM_COLS}, order_id FROM order_items WHERE order_id {IN_LIST} ORDER BY position, id"), row_item)
    }

    /// Order id of every print that is a position of an order or linked to one.
    pub fn job_orders(&self) -> DbResult<Vec<(i64, i64)>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT job_id, order_id FROM order_items WHERE job_id IS NOT NULL UNION SELECT job_id, order_id FROM order_jobs")
            .map_err(err)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn add_item(&self, order_id: i64, i: &ItemInput) -> DbResult<i64> {
        self.atomic(|| {
            let id = self.insert_item(order_id, i)?;
            self.refresh_discount(order_id)?;
            Ok(id)
        })
    }

    fn insert_item(&self, order_id: i64, i: &ItemInput) -> DbResult<i64> {
        if self.order(order_id)?.is_none() {
            return Err("Auftrag nicht gefunden".into());
        }
        let qty = i.quantity.unwrap_or(1.0);
        if !qty.is_finite() || qty <= 0.0 || !i.unit_price.is_finite() {
            return Err("Ungültige Menge oder ungültiger Preis".into());
        }
        if i.job_id.map(|j| self.job(j)).transpose()?.flatten().is_some_and(|j| j.private) {
            return Err(crate::workflow::PRIVATE.into());
        }
        let c = self.c();
        if let Some(job) = i.job_id {
            let other: Option<i64> = c
                .query_row("SELECT order_id FROM order_items WHERE job_id = ?1", params![job], |r| r.get(0))
                .optional()
                .map_err(err)?;
            if let Some(o) = other {
                return Err(format!("Der Druck ist schon in Auftrag {}", order_number(o)));
            }
        }
        let pos: i64 = c
            .query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM order_items WHERE order_id = ?1", params![order_id], |r| r.get(0))
            .map_err(err)?;
        c.execute(
            "INSERT INTO order_items (order_id, job_id, description, quantity, unit_price, cost, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![order_id, i.job_id, i.description.trim(), qty, round2(i.unit_price), i.cost.max(0.0), pos],
        )
        .map_err(err)?;
        let id = c.last_insert_rowid();
        // now a position, no longer only linked
        c.execute("DELETE FROM order_jobs WHERE job_id = ?1", params![i.job_id]).map_err(err)?;
        Ok(id)
    }

    pub fn update_item(&self, id: i64, i: &ItemInput) -> DbResult<()> {
        self.atomic(|| {
            let (order_id, discount) = self.item_order(id)?;
            if discount {
                return Err("Diese Position kommt vom Rabattcode. Ändere oder entferne den Code im Auftrag.".into());
            }
            let qty = i.quantity.unwrap_or(1.0);
            if !qty.is_finite() || qty <= 0.0 || !i.unit_price.is_finite() || !i.cost.is_finite() {
                return Err("Ungültige Menge oder ungültiger Preis".into());
            }
            self.c()
                .execute(
                    "UPDATE order_items SET description = ?1, quantity = ?2, unit_price = ?3, cost = ?4 WHERE id = ?5",
                    params![i.description.trim(), qty, round2(i.unit_price), i.cost.max(0.0), id],
                )
                .map_err(err)?;
            self.refresh_discount(order_id)
        })
    }

    /// Order of a position and whether it is the discount position.
    pub(crate) fn item_order(&self, id: i64) -> DbResult<(i64, bool)> {
        self.c()
            .query_row("SELECT order_id, discount FROM order_items WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
            .optional()
            .map_err(err)?
            .ok_or_else(|| "Position nicht gefunden".into())
    }

    /// Move a position one place up (`-1`) or down (`1`).
    pub fn move_item(&self, id: i64, dir: i64) -> DbResult<()> {
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let order_id: i64 = tx
            .query_row("SELECT order_id FROM order_items WHERE id = ?1", params![id], |r| r.get(0))
            .optional()
            .map_err(err)?
            .ok_or("Position nicht gefunden")?;
        // renumber first, older data may have gaps or duplicates
        let ids: Vec<i64> = {
            let mut st = tx.prepare("SELECT id FROM order_items WHERE order_id = ?1 ORDER BY position, id").map_err(err)?;
            let rows = st.query_map(params![order_id], |r| r.get(0)).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let mut ids = ids;
        if let Some(i) = ids.iter().position(|&x| x == id) {
            let j = i as i64 + dir.signum();
            if j >= 0 && (j as usize) < ids.len() {
                ids.swap(i, j as usize);
            }
        }
        for (n, iid) in ids.iter().enumerate() {
            tx.execute("UPDATE order_items SET position = ?1 WHERE id = ?2", params![n as i64 + 1, iid]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Copy an order with its positions (without the link to prints) as a new open order.
    pub fn copy_order(&self, id: i64) -> DbResult<i64> {
        self.atomic(|| {
            let o = self.order(id)?.ok_or("Auftrag nicht gefunden")?;
            let new = self.create_order(&OrderInput {
                title: if o.title.is_empty() { format!("Kopie von {}", order_number(id)) } else { format!("{} (Kopie)", o.title) },
                customer_name: o.customer_name,
                customer_address: o.customer_address,
                customer_email: o.customer_email,
                status: None,
                note: o.note,
            })?;
            // without the discount code: it may be limited, use it again in the copy if wanted
            for i in self.items(id)?.into_iter().filter(|i| !i.discount) {
                let item = self.add_item(
                    new,
                    &ItemInput { job_id: None, description: i.description, quantity: Some(i.quantity), unit_price: i.unit_price, cost: i.cost },
                )?;
                if let Some(p) = i.product_id {
                    self.set_item_ware(item, (p, i.variant_id), i.pieces, i.to_print)?;
                }
            }
            self.set_order_shipping(new, self.order_shipping(id))?;
            Ok(new)
        })
    }

    /// Customers of earlier orders, newest data first, one entry per name.
    pub fn customers(&self) -> DbResult<Vec<Customer>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT customer_name, customer_address, customer_email FROM orders
                 WHERE TRIM(customer_name) <> '' ORDER BY created DESC, id DESC",
            )
            .map_err(err)?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .map_err(err)?;
        let mut out: Vec<Customer> = Vec::new();
        for row in rows {
            let (name, address, email) = row.map_err(err)?;
            match out.iter_mut().find(|c| c.name.eq_ignore_ascii_case(name.trim())) {
                Some(c) => c.orders += 1,
                None => out.push(Customer { name: name.trim().to_string(), address, email, orders: 1 }),
            }
        }
        out.sort_by_key(|c| c.name.to_lowercase());
        Ok(out)
    }

    // ---------- products ----------

    pub fn products(&self) -> DbResult<Vec<Product>> {
        self.once("products", "", || {
            let rows = self.c().query_all(&format!("SELECT {PRODUCT_COLS} FROM products ORDER BY archived, name COLLATE NOCASE"), []).map_err(err)?;
            rows.iter().map(row_product).collect::<Result<_, _>>().map_err(err)
        })
    }

    pub fn product(&self, id: i64) -> DbResult<Option<Product>> {
        self.once("product", &id.to_string(), || {
            self.c().query_row(&format!("SELECT {PRODUCT_COLS} FROM products WHERE id = ?1"), params![id], row_product).optional().map_err(err)
        })
    }

    fn check_product(p: &ProductInput) -> DbResult<()> {
        if p.name.trim().is_empty() {
            return Err("Der Artikel braucht einen Namen".into());
        }
        if !p.price.is_finite() || !p.cost.is_finite() || p.cost < 0.0 {
            return Err("Ungültiger Preis".into());
        }
        if p.stock.is_some_and(|n| n < 0) {
            return Err("Der Bestand kann nicht negativ sein".into());
        }
        if [p.print_pieces, p.min_stock].into_iter().flatten().any(|n| !(0..=10_000).contains(&n)) {
            return Err("Ungültige Stückzahl".into());
        }
        Ok(())
    }

    /// What the article input says about its prints.
    fn set_product_print(&self, id: i64, p: &ProductInput) -> DbResult<()> {
        if let Some(n) = p.print_pieces {
            self.c().execute("UPDATE products SET print_pieces = ?2 WHERE id = ?1", params![id, n]).map_err(err)?;
        }
        if let Some(n) = p.min_stock {
            self.c().execute("UPDATE products SET min_stock = ?2 WHERE id = ?1", params![id, n]).map_err(err)?;
        }
        if let Some(c) = &p.calc {
            let c = crate::item_calc::ItemCalc { result: Some(crate::item_calc::compute(self, c)), ..c.clone() };
            self.set_product_calc(id, &c)?;
        }
        Ok(())
    }

    pub fn create_product(&self, p: &ProductInput) -> DbResult<i64> {
        self.atomic(|| {
            Self::check_product(p)?;
            let c = self.c();
            c.execute(
                "INSERT INTO products (name, description, price, cost, archived, location) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![p.name.trim(), p.description.trim(), round2(p.price), p.cost, p.archived as i64, p.location.as_deref().unwrap_or("").trim()],
            )
            .map_err(err)?;
            let id = c.last_insert_rowid();
            drop(c);
            if let Some(n) = p.stock.filter(|n| *n > 0) {
                self.set_product_stock(id, n, &crate::inventory::Move::new("korrektur"))?;
            }
            if let Some(sid) = p.shipping_id.filter(|s| *s > 0) {
                self.set_product_shipping(id, Some(sid))?;
            }
            self.set_product_print(id, p)?;
            if let Some(on) = p.on_request {
                crate::shop_articles::save_choice(self, id, on, self.product_shipping(id))?;
            }
            Ok(id)
        })
    }

    /// Marks an article for the start page of the shop.
    pub fn set_product_favorite(&self, id: i64, favorite: bool) -> DbResult<()> {
        let n = self.c().execute("UPDATE products SET favorite = ?2 WHERE id = ?1", params![id, favorite as i64]).map_err(err)?;
        if n == 0 {
            return Err("Artikel nicht gefunden".into());
        }
        Ok(())
    }

    pub fn update_product(&self, id: i64, p: &ProductInput) -> DbResult<()> {
        self.atomic(|| {
            Self::check_product(p)?;
            let n = self
                .c()
                .execute(
                    "UPDATE products SET name = ?1, description = ?2, price = ?3, cost = ?4, archived = ?5 WHERE id = ?6",
                    params![p.name.trim(), p.description.trim(), round2(p.price), p.cost, p.archived as i64, id],
                )
                .map_err(err)?;
            if n == 0 {
                return Err("Artikel nicht gefunden".into());
            }
            // with variants the stock is theirs
            if let Some(stock) = p.stock.filter(|_| !self.has_variants(id)) {
                self.set_product_stock(id, stock, &crate::inventory::Move::new("korrektur"))?;
            }
            if let Some(loc) = &p.location {
                self.c().execute("UPDATE products SET location = ?2 WHERE id = ?1", params![id, loc.trim()]).map_err(err)?;
            }
            if let Some(sid) = p.shipping_id {
                self.set_product_shipping(id, Some(sid).filter(|s| *s > 0))?;
            }
            self.set_product_print(id, p)?;
            match p.on_request {
                Some(on) => crate::shop_articles::save_choice(self, id, on, self.product_shipping(id)),
                None => Ok(()),
            }
        })
    }

    pub fn delete_product(&self, id: i64) -> DbResult<()> {
        self.atomic(|| {
            let c = self.c();
            c.execute("DELETE FROM products WHERE id = ?1", params![id]).map_err(err)?;
            c.execute("DELETE FROM product_models WHERE product_id = ?1", params![id]).map_err(err)?;
            c.execute("DELETE FROM product_variants WHERE product_id = ?1", params![id]).map_err(err)?;
            c.execute("DELETE FROM product_images WHERE product_id = ?1", params![id]).map_err(err)?;
            // SQLite may give the id to the next article, which must not take over the history
            c.execute("UPDATE stock_moves SET product_id = 0 WHERE product_id = ?1", params![id]).map_err(err)?;
            drop(c);
            self.forget_ware_packaging(id)?;
            self.forget_in_splits(id)
        })
    }

    /// Add a catalog article (one of its variants, if it has some) to an order.
    pub fn add_product_item(&self, order_id: i64, product_id: i64, quantity: f64, variant_id: Option<i64>) -> DbResult<i64> {
        self.atomic(|| {
            let p = self.product(product_id)?.ok_or("Artikel nicht gefunden")?;
            let variants = self.variants(product_id)?;
            let variant = match variant_id {
                Some(vid) => Some(variants.iter().find(|v| v.id == vid).ok_or("Variante nicht gefunden")?),
                None if !variants.is_empty() => return Err("Wähle eine Variante des Artikels".into()),
                None => None,
            };
            let mut description = p.name.clone();
            if let Some(v) = variant {
                description += &format!("\n{}", v.label(&self.variant_attrs(product_id)));
            }
            if !p.description.is_empty() {
                description += &format!("\n{}", p.description);
            }
            let price = variant.map(|v| v.price_or(p.price)).unwrap_or(p.price);
            let id = self.add_item(order_id, &ItemInput { job_id: None, description, quantity: Some(quantity), unit_price: price, cost: variant.map_or(p.cost, |v| v.cost_or(p.cost)) })?;
            let stock = variant.map(|v| v.stock).unwrap_or(p.stock);
            self.set_item_product(id, product_id, variant_id, (stock as f64) < quantity)?;
            self.add_product_shipping(order_id, product_id)?;
            Ok(id)
        })
    }

    /// Remembers which catalog article a position is and whether it has to be printed first. A set
    /// is that many pieces of its single.
    pub fn set_item_product(&self, item_id: i64, product_id: i64, variant_id: Option<i64>, to_print: bool) -> DbResult<()> {
        let (ware, pieces) = self.single((product_id, variant_id))?;
        self.set_item_ware(item_id, ware, pieces, to_print)
    }

    fn set_item_ware(&self, item_id: i64, a: crate::article_prints::Ware, pieces: i64, to_print: bool) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE order_items SET product_id = ?2, variant_id = ?3, pieces = ?4, to_print = ?5 WHERE id = ?1",
                params![item_id, a.0, a.1, pieces, to_print as i64],
            )
            .map_err(err)?;
        self.set_item_labor(item_id, a)
    }

    /// The position is not on the shelf and has to be printed, or it is there after all.
    pub fn set_to_print(&self, item_id: i64, on: bool) -> DbResult<()> {
        self.c().execute("UPDATE order_items SET to_print = ?2 WHERE id = ?1", params![item_id, on as i64]).map_err(err)?;
        Ok(())
    }

    /// A quote (Angebot) for an order as a document like an invoice; not stored.
    pub fn quote(&self, order_id: i64) -> DbResult<Invoice> {
        let order = self.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
        let items = self.items(order_id)?;
        if items.is_empty() {
            return Err("Der Auftrag hat keine Positionen".into());
        }
        let date = today();
        let valid = crate::quotes::valid_until(self, chrono::Utc::now(), self.ebay_listing(order_id).as_ref());
        let frozen: Vec<InvoiceItem> = items
            .iter()
            .map(|i| InvoiceItem { description: i.description.clone(), quantity: i.quantity, unit_price: i.unit_price, total: i.total() })
            .collect();
        Ok(Invoice {
            id: 0,
            number: order_number(order_id),
            order_id: Some(order_id),
            date: date.to_string(),
            service_date: String::new(),
            due_date: valid.to_string(),
            customer_name: order.customer_name,
            customer_address: order.customer_address,
            customer_email: order.customer_email,
            total: round2(frozen.iter().map(|i| i.total).sum()),
            items: frozen,
            note: String::new(),
            status: "angebot".into(),
            paid_date: None,
            created: crate::db::now(),
            payment: String::new(),
        })
    }

    /// What is in the parcel, for the delivery note: the goods without prices, each with a number
    /// it can be recognized by.
    pub fn delivery_note(&self, order_id: i64) -> DbResult<Invoice> {
        let mut note = self.quote(order_id)?;
        let mut goods = Vec::new();
        for i in self.items(order_id)?.iter().filter(|i| !i.discount && i.unit_price >= 0.0 && !crate::discounts::is_shipping(&i.description)) {
            let number = match (i.product_id, i.variant_id.map(|v| self.variant(v)).transpose()?.flatten()) {
                (Some(_), Some(v)) => format!("Modellnummer {}", v.sku()),
                (Some(p), None) => format!("Modellnummer LAYRA-P{p}"),
                _ => format!("Einzelanfertigung {}", note.number),
            };
            goods.push(InvoiceItem { description: format!("{}\n{number}", i.description.trim_end()), quantity: i.quantity, unit_price: 0.0, total: 0.0 });
        }
        if goods.is_empty() {
            return Err("Der Auftrag hat keine Ware".into());
        }
        note.items = goods;
        note.total = 0.0;
        note.due_date.clear();
        note.note = match (self.ebay_order_for(order_id), self.etsy_order_for(order_id)) {
            (Some(e), _) => format!("eBay-Bestellung {}", e.ebay_order_id),
            (_, Some(e)) => format!("Etsy-Bestellung {}", e.receipt_id),
            _ => String::new(),
        };
        Ok(note)
    }

    pub fn delete_item(&self, id: i64) -> DbResult<()> {
        self.atomic(|| {
            let Ok((order_id, discount)) = self.item_order(id) else { return Ok(()) };
            if discount {
                // removing the discount position removes the code from the order
                return self.apply_discount(order_id, "").map(|_| ());
            }
            self.c().execute("DELETE FROM order_items WHERE id = ?1", params![id]).map_err(err)?;
            self.refresh_discount(order_id)
        })
    }

    // ---------- invoices ----------

    pub fn invoices(&self) -> DbResult<Vec<Invoice>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {INVOICE_COLS} FROM invoices ORDER BY id DESC")).map_err(err)?;
        let rows = st.query_map([], row_invoice).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn invoice(&self, id: i64) -> DbResult<Option<Invoice>> {
        self.c()
            .query_row(&format!("SELECT {INVOICE_COLS} FROM invoices WHERE id = ?1"), params![id], row_invoice)
            .optional()
            .map_err(err)
    }

    /// All invoices of an order, the newest first.
    pub fn order_invoices(&self, order_id: i64) -> DbResult<Vec<Invoice>> {
        let sql = format!("SELECT {INVOICE_COLS}, order_id FROM invoices WHERE order_id {IN_LIST} ORDER BY id DESC");
        self.select_of(Of::Order, "invoices", order_id, &sql, row_invoice)
    }

    /// Newest invoice of an order that is not cancelled.
    pub fn order_invoice(&self, order_id: i64) -> DbResult<Option<Invoice>> {
        Ok(self.order_invoices(order_id)?.into_iter().find(|i| i.status != "storniert"))
    }

    /// Write an invoice for an order: numbers it and freezes customer and positions. The order is
    /// over with it only if the goods are with the customer already.
    pub fn create_invoice(&self, order_id: i64, input: &InvoiceInput) -> DbResult<i64> {
        self.atomic(|| {
            let order = self.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
            if !input.payment.is_empty() && paid_by(&input.payment).is_empty() {
                return Err("Unbekannte Zahlungsart".into());
            }
            if order.status == "storniert" {
                return Err("Der Auftrag ist storniert".into());
            }
            if order.customer_name.trim().is_empty() {
                return Err("Für die Rechnung fehlt der Kundenname".into());
            }
            let items = self.items(order_id)?;
            if items.is_empty() {
                return Err("Der Auftrag hat keine Positionen".into());
            }
            let company = self.company();
            let date = match input.date.as_deref().filter(|d| !d.trim().is_empty()) {
                Some(d) => parse_date(d)?,
                None => today(),
            };
            let service = match input.service_date.as_deref().filter(|d| !d.trim().is_empty()) {
                Some(d) => parse_date(d)?,
                None => date,
            };
            let due = date + chrono::Duration::days(company.payment_days as i64);
            let frozen: Vec<InvoiceItem> = items
                .iter()
                .map(|i| InvoiceItem {
                    description: i.description.clone(),
                    quantity: i.quantity,
                    unit_price: i.unit_price,
                    total: i.total(),
                })
                .collect();
            let total = round2(frozen.iter().map(|i| i.total).sum());

            let mut c = self.c();
            let tx = c.transaction().map_err(err)?;
            let existing: Vec<String> = {
                let mut st = tx.prepare("SELECT number FROM invoices").map_err(err)?;
                let rows = st.query_map([], |r| r.get(0)).map_err(err)?;
                rows.collect::<Result<_, _>>().map_err(err)?
            };
            let number = new_invoice_number(&existing, &company.invoice_prefix, date)?;
            tx.execute(
                "INSERT INTO invoices (number, order_id, date, service_date, due_date, customer_name, customer_address,
                     customer_email, items_json, total, note, created, payment)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    number,
                    order_id,
                    date.to_string(),
                    service.to_string(),
                    due.to_string(),
                    order.customer_name,
                    order.customer_address,
                    order.customer_email,
                    serde_json::to_string(&frozen).map_err(err)?,
                    total,
                    input.note,
                    crate::db::now(),
                    input.payment
                ],
            )
            .map_err(err)?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "UPDATE orders SET status = CASE WHEN EXISTS (SELECT 1 FROM order_steps WHERE order_id = ?1 AND step = 'versand') THEN 'abgerechnet'
                                                 WHEN status IN ('anfrage', 'angebot') THEN 'offen' ELSE status END WHERE id = ?1",
                params![order_id],
            )
            .map_err(err)?;
            tx.commit().map_err(err)?;
            Ok(id)
        })
    }

    pub fn set_invoice_status(&self, id: i64, status: &str, paid_date: Option<&str>) -> DbResult<()> {
        if !INVOICE_STATUS.contains(&status) {
            return Err("Ungültiger Status".into());
        }
        let paid = match (status, paid_date.filter(|d| !d.trim().is_empty())) {
            ("bezahlt", Some(d)) => Some(parse_date(d)?.to_string()),
            ("bezahlt", None) => Some(today().to_string()),
            _ => None,
        };
        let n = self
            .c()
            .execute("UPDATE invoices SET status = ?1, paid_date = ?2 WHERE id = ?3", params![status, paid, id])
            .map_err(err)?;
        if n == 0 {
            return Err("Rechnung nicht gefunden".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbering() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
        assert_eq!(fill_prefix("RE-{YYYY}{MM}{DD}-", d), "RE-20261205-");
        assert_eq!(fill_prefix("{YY}/{MM}", d), "26/12");
        // all but one number of the day are taken: only the free one or an error, never a duplicate
        let mut ex: Vec<String> = (10_000..100_000).map(|n| format!("RE-20261205-{n}")).collect();
        assert!(new_invoice_number(&ex[..1000], "RE-{YYYY}{MM}{DD}-", d).is_ok_and(|n| !ex[..1000].contains(&n)));
        let free = ex.pop().unwrap();
        assert!(new_invoice_number(&ex, "RE-{YYYY}{MM}{DD}-", d).map_or(true, |n| n == free));
    }

    #[test]
    fn old_invoice_prefix_gets_the_date_once() {
        let db = Db::open_memory();
        let prefix = |db: &Db| db.company().invoice_prefix;
        db.save_company(&Company { invoice_prefix: "RE-{YYYY}-".into(), name: "PrintLab".into(), ..Company::default() }).unwrap();
        db.c().execute("DELETE FROM settings WHERE key = 'invoice_prefix_dated'", []).unwrap();
        date_invoice_prefix(&db.c()).unwrap();
        assert_eq!((prefix(&db).as_str(), db.company().name.as_str()), ("RE-{YYYY}{MM}{DD}-", "PrintLab"));
        db.save_company(&Company { invoice_prefix: "RE-{YYYY}-".into(), ..Company::default() }).unwrap();
        date_invoice_prefix(&db.c()).unwrap();
        assert_eq!(prefix(&db), "RE-{YYYY}-", "changed back by the user");
    }

    #[test]
    fn order_to_invoice() {
        let db = Db::open_memory();
        db.save_company(&Company { invoice_prefix: "PL-{YYYY}{MM}{DD}-".into(), ..Company::default() }).unwrap();
        let o = db.create_order(&OrderInput { title: "Hasen".into(), ..OrderInput::default() }).unwrap();
        assert!(db.create_invoice(o, &InvoiceInput::default()).unwrap_err().contains("Kundenname"));
        db.update_order(o, &OrderInput { customer_name: "Max Muster".into(), customer_address: "Weg 1\n12345 Ort".into(), ..OrderInput::default() }).unwrap();
        assert!(db.create_invoice(o, &InvoiceInput::default()).unwrap_err().contains("Positionen"));

        let job = db.create_job("u1", "bunny.gcode", Some(0)).unwrap();
        db.add_item(o, &ItemInput { job_id: Some(job), description: "Bunny schwarz".into(), quantity: Some(2.0), unit_price: 12.99, cost: 3.1 }).unwrap();
        let o2 = db.create_order(&OrderInput::default()).unwrap();
        assert!(db.add_item(o2, &ItemInput { job_id: Some(job), ..ItemInput::default() }).unwrap_err().contains(&order_number(o)));
        db.add_item(o, &ItemInput { description: "Versand".into(), unit_price: 4.5, ..ItemInput::default() }).unwrap();

        let id = db.create_invoice(o, &InvoiceInput { date: Some("2026-12-06".into()), ..InvoiceInput::default() }).unwrap();
        let inv = db.invoice(id).unwrap().unwrap();
        assert!(inv.number.starts_with("PL-20261206-") && inv.number.len() == 17, "{}", inv.number);
        assert_eq!(inv.items.len(), 2);
        assert!((inv.total - 30.48).abs() < 1e-9);
        assert_eq!(inv.due_date, "2026-12-20");
        let status = || db.order(o).unwrap().unwrap().status;
        assert_eq!(status(), "offen", "still to be printed and packed");

        // the invoice is frozen
        let items = db.items(o).unwrap();
        db.update_item(items[0].id, &ItemInput { description: "geändert".into(), quantity: Some(1.0), unit_price: 1.0, ..ItemInput::default() }).unwrap();
        assert_eq!(db.invoice(id).unwrap().unwrap().items[0].description, "Bunny schwarz");
        let id2 = db.create_invoice(o, &InvoiceInput { date: Some("2026-12-07".into()), ..InvoiceInput::default() }).unwrap();
        assert!(db.invoice(id2).unwrap().unwrap().number.starts_with("PL-20261207-"));
        assert_eq!(db.order_invoice(o).unwrap().unwrap().id, id2);
        db.set_invoice_status(id2, "storniert", None).unwrap();
        assert_eq!(db.order_invoice(o).unwrap().unwrap().id, id);

        // written when the goods are gone already: the order is over
        db.set_tick(o, "versand", true).unwrap();
        assert!(db.create_invoice(o, &InvoiceInput { payment: "tausch".into(), ..InvoiceInput::default() }).is_err());
        let id3 = db.create_invoice(o, &InvoiceInput { payment: "bar".into(), ..InvoiceInput::default() }).unwrap();
        assert_eq!((status().as_str(), db.invoice(id3).unwrap().unwrap().payment.as_str()), ("abgerechnet", "bar"));
        db.set_order_status(o, "storniert").unwrap();
        assert!(db.create_invoice(o, &InvoiceInput::default()).is_err());

        db.set_invoice_status(id, "bezahlt", Some("2026-12-10")).unwrap();
        assert_eq!(db.invoice(id).unwrap().unwrap().paid_date.as_deref(), Some("2026-12-10"));
        assert!(db.set_invoice_status(id, "weg", None).is_err());
    }

    #[test]
    fn manual_print_products_copy_and_quote() {
        let db = Db::open_memory();
        let spool = db
            .create_spools(&crate::db::SpoolInput { material: "PLA".into(), initial_g: 1000.0, price: 20.0, ..crate::db::SpoolInput::default() })
            .unwrap()[0];
        let job = db
            .create_manual_job(&crate::db::ManualJob {
                printer: "Bambu".into(),
                name: "Vase".into(),
                date: Some("2026-12-01".into()),
                hours: 2.5,
                filaments: vec![
                    crate::db::ManualFilament { spool_id: Some(spool), grams: 100.0, price_per_kg: 0.0 },
                    crate::db::ManualFilament { spool_id: None, grams: 50.0, price_per_kg: 30.0 },
                ],
                note: String::new(),
                private: false,
                model_id: None,
            })
            .unwrap();
        let j = db.job(job).unwrap().unwrap();
        assert!(j.manual);
        assert_eq!(j.status, "finished");
        assert!((j.print_duration - 9000.0).abs() < 1e-6);
        let u = db.usages(job).unwrap();
        assert_eq!(u.len(), 2);
        assert!((u[0].grams - 100.0).abs() < 1e-6 && (u[0].cost - 2.0).abs() < 1e-6);
        assert!((u[1].cost - 1.5).abs() < 1e-6);
        assert!((db.spool(spool).unwrap().unwrap().used_g - 100.0).abs() < 1e-6);
        assert!(db.create_manual_job(&crate::db::ManualJob::default()).is_err());
        db.delete_job(job).unwrap();
        assert!(db.spool(spool).unwrap().unwrap().used_g.abs() < 1e-6);

        let p = db.create_product(&ProductInput { name: "Schlüsselanhänger".into(), description: "PLA, Wunschfarbe".into(), price: 3.5, cost: 0.4, archived: false, stock: None, location: None, shipping_id: None, ..Default::default() }).unwrap();
        assert!(db.create_product(&ProductInput::default()).is_err());
        let favorite = || db.products().unwrap().iter().find(|x| x.id == p).unwrap().favorite;
        assert!(!favorite());
        db.set_product_favorite(p, true).unwrap();
        db.update_product(p, &ProductInput { name: "Schlüsselanhänger".into(), description: "PLA, Wunschfarbe".into(), price: 3.5, cost: 0.4, ..Default::default() }).unwrap();
        assert!(favorite(), "saving the article keeps it");
        assert!(db.set_product_favorite(-1, true).is_err());
        let o = db.create_order(&OrderInput { title: "Shop".into(), customer_name: "Erika".into(), customer_address: "Weg 2".into(), ..OrderInput::default() }).unwrap();
        db.add_product_item(o, p, 4.0, None).unwrap();
        db.add_item(o, &ItemInput { description: "Rabatt".into(), unit_price: -2.0, ..ItemInput::default() }).unwrap();
        let items = db.items(o).unwrap();
        assert_eq!(items[0].description, "Schlüsselanhänger\nPLA, Wunschfarbe");
        assert!((items[0].total() - 14.0).abs() < 1e-9);

        db.move_item(items[1].id, -1).unwrap();
        assert_eq!(db.items(o).unwrap()[0].description, "Rabatt");
        db.move_item(items[1].id, -1).unwrap(); // already first
        assert_eq!(db.items(o).unwrap()[0].description, "Rabatt");

        let q = db.quote(o).unwrap();
        assert_eq!(q.number, order_number(o));
        assert!((q.total - 12.0).abs() < 1e-9);
        let pdf = crate::invoice::render_doc(&q, &db.company(), None, crate::invoice::Kind::Quote).unwrap();
        assert!(pdf.starts_with(b"%PDF"));

        // the note for the parcel: no discount, no shipping, no prices
        db.add_item(o, &ItemInput { description: "Halter nach Maß\nPETG".into(), unit_price: 9.0, ..ItemInput::default() }).unwrap();
        db.add_item(o, &ItemInput { description: "Versand\nDHL Päckchen M".into(), unit_price: 5.49, ..ItemInput::default() }).unwrap();
        let n = db.delivery_note(o).unwrap();
        let list: Vec<_> = n.items.iter().map(|i| (i.description.clone(), i.quantity, i.unit_price)).collect();
        assert_eq!(list, [(format!("Schlüsselanhänger\nPLA, Wunschfarbe\nModellnummer LAYRA-P{p}"), 4.0, 0.0), (format!("Halter nach Maß\nPETG\nEinzelanfertigung {}", order_number(o)), 1.0, 0.0)]);
        let company = Company { name: "Mirra's PrintLab".into(), owner: "Erika Muster".into(), ..Default::default() };
        assert_eq!(company.maker(), "Mirra's PrintLab, Erika Muster");
        assert_eq!(Company { owner: "Mirra".into(), ..company.clone() }.maker(), "Mirra's PrintLab");
        assert!(crate::invoice::render_doc(&n, &company, None, crate::invoice::Kind::DeliveryNote).unwrap().starts_with(b"%PDF"));
        let empty = db.create_order(&OrderInput { title: "Leer".into(), customer_name: "Max".into(), ..OrderInput::default() }).unwrap();
        assert!(db.delivery_note(empty).is_err());
        db.delete_order(empty).unwrap();

        let c = db.copy_order(o).unwrap();
        assert_eq!(db.items(c).unwrap().len(), 4);
        assert_eq!(db.order(c).unwrap().unwrap().status, "offen");
        let customers = db.customers().unwrap();
        assert_eq!(customers.len(), 1);
        assert_eq!(customers[0].orders, 2);
    }

    #[test]
    fn order_numbers() {
        assert_eq!(order_number(12), "A-12");
        assert_eq!(order_number(48213), "48213");
        assert_eq!(order_number(2026122548213), "A-20261225-48213");
        for (s, id) in [
            (" A-20261225-48213 ", 2026122548213),
            ("a 20261225 48213", 2026122548213),
            ("20261225-48213", 2026122548213),
            ("48213", 48213),
            ("A-12", 12),
            ("a12", 12),
        ] {
            assert_eq!(parse_order_number(s), Some(id));
        }
        assert_eq!(parse_order_number("A-"), None);
        assert_eq!(parse_order_number("A-+12"), None);

        let db = Db::open_memory();
        let ids: std::collections::HashSet<i64> = (0..200).map(|_| db.create_order(&OrderInput::default()).unwrap()).collect();
        assert_eq!(ids.len(), 200);
        for id in &ids {
            let n = order_number(*id);
            assert_eq!(n.len(), "A-20261225-48213".len(), "{n}");
            assert_eq!(parse_order_number(&n), Some(*id));
        }

        // the number of a deleted order stays reserved while an invoice shows it
        let o = db.create_order(&OrderInput { customer_name: "Max".into(), customer_address: "Weg 1".into(), ..OrderInput::default() }).unwrap();
        db.add_item(o, &ItemInput { description: "Druck".into(), unit_price: 5.0, ..ItemInput::default() }).unwrap();
        db.create_invoice(o, &InvoiceInput::default()).unwrap();
        db.delete_order(o).unwrap();
        assert!(order_id_used(&db.c(), o).unwrap());
    }

    #[test]
    fn newest_order_first() {
        let db = Db::open_memory();
        let ids: Vec<i64> = (0..5).map(|_| db.create_order(&OrderInput::default()).unwrap()).collect();
        for (n, id) in ids.iter().enumerate() {
            db.c().execute("UPDATE orders SET created = ?1 WHERE id = ?2", params![format!("2026-12-2{n}T10:00:00Z"), id]).unwrap();
        }
        let listed: Vec<i64> = db.orders().unwrap().iter().map(|o| o.id).collect();
        assert_eq!(listed, ids.iter().rev().copied().collect::<Vec<_>>());
    }

    #[test]
    fn requests_and_files() {
        let db = Db::open_memory();
        let o = db
            .create_request(&OrderInput { customer_name: "Erika".into(), customer_email: "e@x.de".into(), ..OrderInput::default() }, "shop", "PL-1", "Bitte rot", "EN")
            .unwrap();
        let ord = db.order(o).unwrap().unwrap();
        assert_eq!((ord.status.as_str(), ord.source.as_str(), ord.reference.as_str(), ord.language.as_str()), ("anfrage", "shop", "PL-1", "en"));
        assert_eq!(ord.message, "Bitte rot");
        // a later edit in the UI keeps the request fields
        db.update_order(o, &OrderInput { customer_name: "Erika M.".into(), status: Some("angebot".into()), ..OrderInput::default() }).unwrap();
        assert_eq!(db.order(o).unwrap().unwrap().message, "Bitte rot");
        assert!(db.create_order(&OrderInput { status: Some("weg".into()), ..OrderInput::default() }).is_err());
        assert_eq!(db.orders().unwrap()[0].id, o);

        let f = db.add_file(o, "../../etc/teil\".stl", "model/stl", b"solid x").unwrap();
        let (meta, data) = db.file(f).unwrap().unwrap();
        assert_eq!(meta.name, "teil.stl");
        assert_eq!(data, b"solid x");
        assert_eq!(db.files(o).unwrap().len(), 1);
        db.delete_order(o).unwrap();
        assert!(db.file(f).unwrap().is_none(), "files go with the order");
    }
}
