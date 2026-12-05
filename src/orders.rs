//! Orders (Aufträge) with their positions, invoices and the company data printed on them.
//!
//! An order collects tracked prints and free positions (work, shipping, …). An invoice is
//! a frozen copy of an order at the time it was written: later changes to the order do not
//! change an issued invoice. Invoices are never deleted, only cancelled, so the numbers
//! stay without gaps.

use crate::db::{Db, DbResult};
use rusqlite::{params, OptionalExtension};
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
"#;

pub const ORDER_STATUS: &[&str] = &["offen", "in_arbeit", "fertig", "abgerechnet", "storniert"];
pub const INVOICE_STATUS: &[&str] = &["offen", "bezahlt", "storniert"];

/// Company data printed on invoices (Einstellungen → Firma & Rechnung).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Company {
    pub name: String,
    /// Line below the name in the letterhead, e.g. "3D-Druck · Shop · eigene STL drucken".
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
    /// Invoice number prefix, `{YYYY}` becomes the year: `PL-{YYYY}-` → `PL-2026-0001`.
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
            bic: String::new(),
            invoice_prefix: "RE-{YYYY}-".into(),
            payment_days: 14,
            small_business: true,
            greeting: "Vielen Dank für deine Bestellung!".into(),
            intro: "Für deinen Einkauf bei {name} stellen wir dir folgende Leistungen in Rechnung:".into(),
            closing_text: String::new(),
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
}

impl Item {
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

#[derive(Clone, Debug, Serialize, PartialEq)]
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
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct InvoiceInput {
    /// YYYY-MM-DD, default today.
    pub date: Option<String>,
    /// Delivery / service date, default the invoice date.
    pub service_date: Option<String>,
    pub note: String,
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

fn row_order(r: &rusqlite::Row) -> rusqlite::Result<Order> {
    Ok(Order {
        id: r.get(0)?,
        title: r.get(1)?,
        customer_name: r.get(2)?,
        customer_address: r.get(3)?,
        customer_email: r.get(4)?,
        status: r.get(5)?,
        note: r.get(6)?,
        created: r.get(7)?,
    })
}
const ORDER_COLS: &str = "id, title, customer_name, customer_address, customer_email, status, note, created";

fn row_item(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        order_id: r.get(1)?,
        job_id: r.get(2)?,
        description: r.get(3)?,
        quantity: r.get(4)?,
        unit_price: r.get(5)?,
        cost: r.get(6)?,
        position: r.get(7)?,
    })
}
const ITEM_COLS: &str = "id, order_id, job_id, description, quantity, unit_price, cost, position";

fn row_invoice(r: &rusqlite::Row) -> rusqlite::Result<Invoice> {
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
    })
}
const INVOICE_COLS: &str = "id, number, order_id, date, service_date, due_date, customer_name, customer_address, \
     customer_email, items_json, total, note, status, paid_date, created";

/// Next free invoice number for the prefix template, e.g. `PL-2026-0007`.
pub fn next_number(existing: &[String], prefix_template: &str, year: i32) -> String {
    let prefix = prefix_template.replace("{YYYY}", &year.to_string()).replace("{YY}", &format!("{:02}", year % 100));
    let max = existing
        .iter()
        .filter_map(|n| n.strip_prefix(&prefix))
        .filter_map(|rest| rest.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("{prefix}{:04}", max + 1)
}

impl Db {
    // ---------- company & logo ----------

    pub fn company(&self) -> Company {
        self.setting_json("company").unwrap_or_default()
    }

    pub fn save_company(&self, c: &Company) -> DbResult<()> {
        if c.invoice_prefix.contains(['/', '\\']) {
            return Err("Das Präfix darf keinen Schrägstrich enthalten".into());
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
            None => {
                self.c().execute("DELETE FROM settings WHERE key = 'logo'", []).map_err(err)?;
                Ok(())
            }
        }
    }

    fn setting(&self, key: &str) -> Option<String> {
        self.c()
            .query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    fn setting_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.setting(key).and_then(|v| serde_json::from_str(&v).ok())
    }

    fn set_setting(&self, key: &str, value: &str) -> DbResult<()> {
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
                "SELECT {ORDER_COLS} FROM orders ORDER BY CASE status WHEN 'storniert' THEN 2 WHEN 'abgerechnet' THEN 1 ELSE 0 END, id DESC"
            ))
            .map_err(err)?;
        let rows = st.query_map([], row_order).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn order(&self, id: i64) -> DbResult<Option<Order>> {
        self.c()
            .query_row(&format!("SELECT {ORDER_COLS} FROM orders WHERE id = ?1"), params![id], row_order)
            .optional()
            .map_err(err)
    }

    pub fn create_order(&self, o: &OrderInput) -> DbResult<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO orders (title, customer_name, customer_address, customer_email, note, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![o.title.trim(), o.customer_name.trim(), o.customer_address.trim(), o.customer_email.trim(), o.note, crate::db::now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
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

    /// Deletes an order and its positions (the prints stay). Invoices are kept.
    pub fn delete_order(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM orders WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }

    pub fn items(&self, order_id: i64) -> DbResult<Vec<Item>> {
        let c = self.c();
        let mut st = c
            .prepare(&format!("SELECT {ITEM_COLS} FROM order_items WHERE order_id = ?1 ORDER BY position, id"))
            .map_err(err)?;
        let rows = st.query_map(params![order_id], row_item).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// Order id of every print that is in an order.
    pub fn job_orders(&self) -> DbResult<Vec<(i64, i64)>> {
        let c = self.c();
        let mut st = c.prepare("SELECT job_id, order_id FROM order_items WHERE job_id IS NOT NULL").map_err(err)?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn add_item(&self, order_id: i64, i: &ItemInput) -> DbResult<i64> {
        if self.order(order_id)?.is_none() {
            return Err("Auftrag nicht gefunden".into());
        }
        let qty = i.quantity.unwrap_or(1.0);
        if !qty.is_finite() || qty <= 0.0 || !i.unit_price.is_finite() {
            return Err("Ungültige Menge oder ungültiger Preis".into());
        }
        let c = self.c();
        if let Some(job) = i.job_id {
            let other: Option<i64> = c
                .query_row("SELECT order_id FROM order_items WHERE job_id = ?1", params![job], |r| r.get(0))
                .optional()
                .map_err(err)?;
            if let Some(o) = other {
                return Err(format!("Der Druck ist schon in Auftrag A-{o}"));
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
        Ok(c.last_insert_rowid())
    }

    pub fn update_item(&self, id: i64, i: &ItemInput) -> DbResult<()> {
        let qty = i.quantity.unwrap_or(1.0);
        if !qty.is_finite() || qty <= 0.0 || !i.unit_price.is_finite() {
            return Err("Ungültige Menge oder ungültiger Preis".into());
        }
        self.c()
            .execute(
                "UPDATE order_items SET description = ?1, quantity = ?2, unit_price = ?3 WHERE id = ?4",
                params![i.description.trim(), qty, round2(i.unit_price), id],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn delete_item(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM order_items WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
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

    /// Write an invoice for an order: numbers it, freezes customer and positions and
    /// marks the order as billed.
    pub fn create_invoice(&self, order_id: i64, input: &InvoiceInput) -> DbResult<i64> {
        let order = self.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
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
        use chrono::Datelike;

        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let existing: Vec<String> = {
            let mut st = tx.prepare("SELECT number FROM invoices").map_err(err)?;
            let rows = st.query_map([], |r| r.get(0)).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let number = next_number(&existing, &company.invoice_prefix, date.year());
        tx.execute(
            "INSERT INTO invoices (number, order_id, date, service_date, due_date, customer_name, customer_address,
                 customer_email, items_json, total, note, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
                crate::db::now()
            ],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        tx.execute("UPDATE orders SET status = 'abgerechnet' WHERE id = ?1", params![order_id]).map_err(err)?;
        tx.commit().map_err(err)?;
        Ok(id)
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
        let ex = vec!["PL-2026-0001".to_string(), "PL-2026-0009".into(), "PL-2025-0042".into(), "X".into()];
        assert_eq!(next_number(&ex, "PL-{YYYY}-", 2026), "PL-2026-0010");
        assert_eq!(next_number(&ex, "PL-{YYYY}-", 2027), "PL-2027-0001");
        assert_eq!(next_number(&[], "RE", 2026), "RE0001");
    }

    #[test]
    fn order_to_invoice() {
        let db = Db::open_memory();
        db.save_company(&Company { invoice_prefix: "PL-{YYYY}-".into(), ..Company::default() }).unwrap();
        let o = db.create_order(&OrderInput { title: "Hasen".into(), ..OrderInput::default() }).unwrap();
        assert!(db.create_invoice(o, &InvoiceInput::default()).unwrap_err().contains("Kundenname"));
        db.update_order(o, &OrderInput { customer_name: "Max Muster".into(), customer_address: "Weg 1\n12345 Ort".into(), ..OrderInput::default() }).unwrap();
        assert!(db.create_invoice(o, &InvoiceInput::default()).unwrap_err().contains("Positionen"));

        let job = db.create_job("u1", "bunny.gcode", Some(0)).unwrap();
        db.add_item(o, &ItemInput { job_id: Some(job), description: "Bunny schwarz".into(), quantity: Some(2.0), unit_price: 12.99, cost: 3.1 }).unwrap();
        let o2 = db.create_order(&OrderInput::default()).unwrap();
        assert!(db.add_item(o2, &ItemInput { job_id: Some(job), ..ItemInput::default() }).unwrap_err().contains("A-"));
        db.add_item(o, &ItemInput { description: "Versand".into(), unit_price: 4.5, ..ItemInput::default() }).unwrap();

        let id = db.create_invoice(o, &InvoiceInput { date: Some("2026-12-06".into()), ..InvoiceInput::default() }).unwrap();
        let inv = db.invoice(id).unwrap().unwrap();
        assert_eq!(inv.number, "PL-2026-0001");
        assert_eq!(inv.items.len(), 2);
        assert!((inv.total - 30.48).abs() < 1e-9);
        assert_eq!(inv.due_date, "2026-12-20");
        assert_eq!(db.order(o).unwrap().unwrap().status, "abgerechnet");

        // the invoice is frozen
        let items = db.items(o).unwrap();
        db.update_item(items[0].id, &ItemInput { description: "geändert".into(), quantity: Some(1.0), unit_price: 1.0, ..ItemInput::default() }).unwrap();
        assert_eq!(db.invoice(id).unwrap().unwrap().items[0].description, "Bunny schwarz");
        let id2 = db.create_invoice(o, &InvoiceInput { date: Some("2026-12-07".into()), ..InvoiceInput::default() }).unwrap();
        assert_eq!(db.invoice(id2).unwrap().unwrap().number, "PL-2026-0002");

        db.set_invoice_status(id, "bezahlt", Some("2026-12-10")).unwrap();
        assert_eq!(db.invoice(id).unwrap().unwrap().paid_date.as_deref(), Some("2026-12-10"));
        assert!(db.set_invoice_status(id, "weg", None).is_err());
    }
}
