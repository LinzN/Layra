//! Discount codes (Rabattcodes) like DENNIS10: a percentage or a fixed amount off an order.
//!
//! A code is entered in the shop (print service request) or in an order. The order keeps the
//! code in `orders.discount_code`, and Layra keeps one position marked `discount` up to date:
//! a percentage follows later changes of the other positions. Shipping is not discounted.
//! A use is an order with the code that is not cancelled.

use crate::db::{Db, DbResult};
use crate::orders::round2;
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS discount_codes (
    id          INTEGER PRIMARY KEY,
    code        TEXT NOT NULL UNIQUE COLLATE NOCASE,
    kind        TEXT NOT NULL DEFAULT 'prozent',
    value       REAL NOT NULL DEFAULT 0,
    min_total   REAL NOT NULL DEFAULT 0,
    valid_from  TEXT NOT NULL DEFAULT '',
    valid_until TEXT NOT NULL DEFAULT '',
    max_uses    INTEGER NOT NULL DEFAULT 0,
    active      INTEGER NOT NULL DEFAULT 1,
    note        TEXT NOT NULL DEFAULT '',
    created     TEXT NOT NULL,
    ebay              INTEGER NOT NULL DEFAULT 0,
    ebay_promotion_id TEXT NOT NULL DEFAULT '',
    ebay_status       TEXT NOT NULL DEFAULT '',
    ebay_error        TEXT NOT NULL DEFAULT '',
    ebay_pushed       TEXT NOT NULL DEFAULT ''
);
"#;

/// Columns added in 2.18 (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("discount_codes", "ebay", "INTEGER NOT NULL DEFAULT 0"),
    ("discount_codes", "ebay_promotion_id", "TEXT NOT NULL DEFAULT ''"),
    ("discount_codes", "ebay_status", "TEXT NOT NULL DEFAULT ''"),
    ("discount_codes", "ebay_error", "TEXT NOT NULL DEFAULT ''"),
    ("discount_codes", "ebay_pushed", "TEXT NOT NULL DEFAULT ''"),
];

pub const KINDS: &[&str] = &["prozent", "betrag"];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct DiscountCode {
    pub id: i64,
    pub code: String,
    /// "prozent" or "betrag".
    pub kind: String,
    pub value: f64,
    /// Lowest order value (without shipping) for the code, 0 = any.
    pub min_total: f64,
    /// YYYY-MM-DD or empty.
    pub valid_from: String,
    /// YYYY-MM-DD (inclusive) or empty.
    pub valid_until: String,
    /// 0 = unlimited.
    pub max_uses: i64,
    pub active: bool,
    pub note: String,
    pub created: String,
    /// Orders with this code that are not cancelled.
    pub uses: i64,
    /// Sum of the discount given in these orders.
    pub given: f64,
    /// Sum of these orders after the discount.
    pub revenue: f64,
    /// Also offered as an eBay coupon (coded coupon).
    pub ebay: bool,
    pub ebay_promotion_id: String,
    /// eBay's state of the coupon: DRAFT, SCHEDULED, RUNNING, PAUSED, ENDED, or empty.
    pub ebay_status: String,
    pub ebay_error: String,
    /// What was sent to eBay (code, kind, value, minimum, start) – these can't change once it runs.
    #[serde(skip)]
    pub ebay_pushed: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct DiscountInput {
    pub code: String,
    pub kind: String,
    pub value: f64,
    pub min_total: f64,
    pub valid_from: String,
    pub valid_until: String,
    pub max_uses: i64,
    pub active: Option<bool>,
    pub note: String,
    pub ebay: Option<bool>,
}

/// Why a code cannot be used; `reason` is a fixed key for the shop, `message` German text.
#[derive(Clone, Debug, PartialEq)]
pub struct Rejected {
    pub reason: &'static str,
    pub message: String,
}

impl From<Rejected> for String {
    fn from(r: Rejected) -> Self {
        r.message
    }
}

fn money(v: f64) -> String {
    format!("{v:.2} €").replace('.', ",")
}

fn pct(v: f64) -> String {
    if v.fract().abs() < 1e-9 { format!("{v:.0}") } else { format!("{v:.1}").replace('.', ",") }
}

impl DiscountCode {
    /// The discount for an order value (without shipping), never more than the value.
    pub fn amount(&self, subtotal: f64) -> f64 {
        let sub = subtotal.max(0.0);
        let a = if self.kind == "betrag" { self.value } else { sub * self.value / 100.0 };
        round2(a.clamp(0.0, sub))
    }

    /// "10 %" or "5,00 €".
    pub fn short(&self) -> String {
        if self.kind == "betrag" { money(self.value) } else { format!("{} %", pct(self.value)) }
    }

    /// Text of the order position, e.g. "Rabattcode DENNIS10 (10 %)".
    pub fn label(&self) -> String {
        if self.kind == "betrag" { format!("Rabattcode {}", self.code) } else { format!("Rabattcode {} ({})", self.code, self.short()) }
    }
}

fn row_code(r: &crate::sql::Row) -> crate::sql::Result<DiscountCode> {
    Ok(DiscountCode {
        id: r.get(0)?,
        code: r.get(1)?,
        kind: r.get(2)?,
        value: r.get(3)?,
        min_total: r.get(4)?,
        valid_from: r.get(5)?,
        valid_until: r.get(6)?,
        max_uses: r.get(7)?,
        active: r.get::<_, i64>(8)? != 0,
        note: r.get(9)?,
        created: r.get(10)?,
        uses: 0,
        given: 0.0,
        revenue: 0.0,
        ebay: r.get::<_, i64>(11)? != 0,
        ebay_promotion_id: r.get(12)?,
        ebay_status: r.get(13)?,
        ebay_error: r.get(14)?,
        ebay_pushed: r.get(15)?,
    })
}
const COLS: &str =
    "id, code, kind, value, min_total, valid_from, valid_until, max_uses, active, note, created, ebay, ebay_promotion_id, ebay_status, ebay_error, ebay_pushed";

/// What eBay can't change once a coupon runs.
pub fn ebay_snapshot(code: &str, kind: &str, value: f64, min_total: f64, valid_from: &str) -> String {
    format!("{code}|{kind}|{value}|{min_total}|{valid_from}")
}

/// eBay's rules for coded coupons: 8 to 15 letters and digits with at most two dashes,
/// percentages as whole numbers from 5 to 80.
pub fn ebay_problem(code: &str, kind: &str, value: f64) -> Option<String> {
    if !(8..=15).contains(&code.len()) || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || code.matches('-').count() > 2 {
        return Some("Für eBay muss der Code 8 bis 15 Zeichen lang sein (Buchstaben, Ziffern, höchstens zwei -)".into());
    }
    if kind == "prozent" && (value.fract() != 0.0 || !(5.0..=80.0).contains(&value)) {
        return Some("Für eBay muss der Prozentsatz eine ganze Zahl von 5 bis 80 sein".into());
    }
    None
}

/// Codes are letters, digits, "-" and "_", stored in capitals.
pub fn normalize(code: &str) -> String {
    code.trim().to_uppercase()
}

fn valid_date(s: &str) -> bool {
    s.is_empty() || chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

fn today() -> String {
    chrono::Local::now().date_naive().format("%Y-%m-%d").to_string()
}

/// How a position for the shipping begins (the same list is in the web page). "Versandkarton" is
/// an article.
const SHIPPING: &[&str] = &["versand", "versandkosten", "versandkostenanteil", "versandkostenpauschale", "versandpauschale", "versandanteil", "versandgebühr", "versandgebühren", "versandart"];

/// Shipping positions are not discounted.
pub fn is_shipping(description: &str) -> bool {
    let word: String = description.trim_start().chars().take_while(|c| c.is_alphabetic()).flat_map(char::to_lowercase).collect();
    SHIPPING.contains(&word.as_str())
}

impl Db {
    pub fn discount_codes(&self) -> DbResult<Vec<DiscountCode>> {
        let mut list: Vec<DiscountCode> = {
            let c = self.c();
            let mut st = c.prepare(&format!("SELECT {COLS} FROM discount_codes ORDER BY active DESC, code")).map_err(err)?;
            let rows = st.query_map([], row_code).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        for d in &mut list {
            self.fill_stats(d)?;
        }
        Ok(list)
    }

    fn fill_stats(&self, d: &mut DiscountCode) -> DbResult<()> {
        let c = self.c();
        let (uses, given, revenue): (i64, f64, f64) = c
            .query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM((SELECT -SUM(quantity * unit_price) FROM order_items i WHERE i.order_id = o.id AND i.discount = 1)), 0),
                        COALESCE(SUM((SELECT SUM(quantity * unit_price) FROM order_items i WHERE i.order_id = o.id)), 0)
                 FROM orders o WHERE o.discount_code = ?1 COLLATE NOCASE AND o.status <> 'storniert'",
                params![d.code],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(err)?;
        d.uses = uses;
        d.given = round2(given);
        d.revenue = round2(revenue);
        Ok(())
    }

    pub fn discount_code(&self, code: &str) -> DbResult<Option<DiscountCode>> {
        let found = self
            .c()
            .query_row(&format!("SELECT {COLS} FROM discount_codes WHERE code = ?1 COLLATE NOCASE"), params![normalize(code)], row_code)
            .optional()
            .map_err(err)?;
        match found {
            Some(mut d) => {
                self.fill_stats(&mut d)?;
                Ok(Some(d))
            }
            None => Ok(None),
        }
    }

    fn check_input(&self, d: &DiscountInput) -> DbResult<String> {
        let code = normalize(&d.code);
        if code.is_empty() || code.len() > 40 || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err("Der Code darf nur Buchstaben, Ziffern, - und _ enthalten (höchstens 40 Zeichen)".into());
        }
        if !KINDS.contains(&d.kind.as_str()) {
            return Err("Ungültige Rabattart".into());
        }
        if !d.value.is_finite() || d.value <= 0.0 || (d.kind == "prozent" && d.value > 100.0) {
            return Err("Ungültiger Rabatt (Prozent 0 bis 100, Betrag über 0)".into());
        }
        if !d.min_total.is_finite() || d.min_total < 0.0 || d.max_uses < 0 {
            return Err("Ungültiger Mindestbestellwert oder ungültige Anzahl".into());
        }
        if !valid_date(d.valid_from.trim()) || !valid_date(d.valid_until.trim()) {
            return Err("Ungültiges Datum".into());
        }
        if !d.valid_from.trim().is_empty() && !d.valid_until.trim().is_empty() && d.valid_from.trim() > d.valid_until.trim() {
            return Err("„Gültig bis“ liegt vor „Gültig ab“".into());
        }
        if d.ebay == Some(true) {
            if let Some(p) = ebay_problem(&code, &d.kind, d.value) {
                return Err(p);
            }
        }
        Ok(code)
    }

    pub fn create_discount_code(&self, d: &DiscountInput) -> DbResult<i64> {
        let code = self.check_input(d)?;
        if self.discount_code(&code)?.is_some() {
            return Err(format!("Den Code {code} gibt es schon"));
        }
        let c = self.c();
        c.execute(
            "INSERT INTO discount_codes (code, kind, value, min_total, valid_from, valid_until, max_uses, active, note, created, ebay)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                code,
                d.kind,
                d.value,
                d.min_total,
                d.valid_from.trim(),
                d.valid_until.trim(),
                d.max_uses,
                d.active.unwrap_or(true) as i64,
                d.note.trim(),
                crate::db::now(),
                d.ebay.unwrap_or(false) as i64
            ],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    /// Changing the code itself renames it in the orders that use it.
    pub fn update_discount_code(&self, id: i64, d: &DiscountInput) -> DbResult<()> {
        let code = self.check_input(d)?;
        let current = self
            .c()
            .query_row(&format!("SELECT {COLS} FROM discount_codes WHERE id = ?1"), params![id], row_code)
            .optional()
            .map_err(err)?
            .ok_or("Rabattcode nicht gefunden")?;
        let old = current.code.clone();
        // a running eBay coupon keeps code, discount, minimum and start
        if current.ebay
            && !current.ebay_promotion_id.is_empty()
            && matches!(current.ebay_status.as_str(), "RUNNING" | "PAUSED")
            && d.ebay != Some(false)
            && !current.ebay_pushed.is_empty()
            && current.ebay_pushed != ebay_snapshot(&code, &d.kind, d.value, d.min_total, d.valid_from.trim())
        {
            return Err("Der Gutschein läuft schon bei eBay. Dort lassen sich Code, Rabatt, Mindestbestellwert und Beginn nicht mehr ändern, nur das Ende. Lege dafür einen neuen Code an.".into());
        }
        if let Some(other) = self.discount_code(&code)? {
            if other.id != id {
                return Err(format!("Den Code {code} gibt es schon"));
            }
        }
        {
            let c = self.c();
            c.execute(
                "UPDATE discount_codes SET code = ?1, kind = ?2, value = ?3, min_total = ?4, valid_from = ?5, valid_until = ?6,
                   max_uses = ?7, active = ?8, note = ?9, ebay = ?11 WHERE id = ?10",
                params![
                    code,
                    d.kind,
                    d.value,
                    d.min_total,
                    d.valid_from.trim(),
                    d.valid_until.trim(),
                    d.max_uses,
                    d.active.unwrap_or(true) as i64,
                    d.note.trim(),
                    id,
                    d.ebay.unwrap_or(false) as i64
                ],
            )
            .map_err(err)?;
            if old != code {
                c.execute("UPDATE orders SET discount_code = ?1 WHERE discount_code = ?2 COLLATE NOCASE AND source <> 'ebay'", params![code, old])
                    .map_err(err)?;
            }
        }
        // labels of open orders follow the new name; invoices stay as they were
        if old != code {
            for oid in self.open_orders_with_code(&code)? {
                self.refresh_discount(oid)?;
            }
        }
        Ok(())
    }

    fn open_orders_with_code(&self, code: &str) -> DbResult<Vec<i64>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT id FROM orders WHERE discount_code = ?1 COLLATE NOCASE AND source <> 'ebay' AND status NOT IN ('abgerechnet', 'storniert')")
            .map_err(err)?;
        let rows = st.query_map(params![code], |r| r.get(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn discount_code_by_id(&self, id: i64) -> DbResult<Option<DiscountCode>> {
        let found = self
            .c()
            .query_row(&format!("SELECT {COLS} FROM discount_codes WHERE id = ?1"), params![id], row_code)
            .optional()
            .map_err(err)?;
        match found {
            Some(mut d) => {
                self.fill_stats(&mut d)?;
                Ok(Some(d))
            }
            None => Ok(None),
        }
    }

    /// The Layra code behind an eBay promotion. eBay adds the marketplace to the id ("123@EBAY_DE"),
    /// but not everywhere.
    pub fn discount_code_by_promotion(&self, promotion_id: &str) -> DbResult<Option<String>> {
        let plain = promotion_id.split('@').next().unwrap_or_default().trim();
        if plain.is_empty() {
            return Ok(None);
        }
        self.c()
            .query_row("SELECT code FROM discount_codes WHERE ebay_promotion_id = ?1 OR ebay_promotion_id LIKE ?1 || '@%'", params![plain], |r| r.get(0))
            .optional()
            .map_err(err)
    }

    /// Store eBay's state of a coupon (`pushed` None = keep).
    pub fn set_discount_ebay(&self, id: i64, promotion_id: &str, status: &str, error: &str, pushed: Option<&str>) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE discount_codes SET ebay_promotion_id = ?2, ebay_status = ?3, ebay_error = ?4, ebay_pushed = COALESCE(?5, ebay_pushed) WHERE id = ?1",
                params![id, promotion_id, status, error, pushed],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Add a fixed discount position (eBay coupons), marked as the order's discount.
    pub fn add_discount_item(&self, order_id: i64, description: &str, amount: f64) -> DbResult<()> {
        let c = self.c();
        let pos: i64 = c
            .query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM order_items WHERE order_id = ?1", params![order_id], |r| r.get(0))
            .map_err(err)?;
        c.execute(
            "INSERT INTO order_items (order_id, description, quantity, unit_price, cost, position, discount) VALUES (?1, ?2, 1, ?3, 0, ?4, 1)",
            params![order_id, description, -round2(amount.abs()), pos],
        )
        .map_err(err)?;
        Ok(())
    }

    /// Orders keep the code and their discount position.
    pub fn delete_discount_code(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM discount_codes WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }

    /// Can the code be used now for an order of this value? `order_id`: the order it is
    /// (already) used in, which does not count as an earlier use.
    pub fn check_discount(&self, code: &str, subtotal: Option<f64>, order_id: Option<i64>) -> Result<DiscountCode, Rejected> {
        let rej = |reason, message: String| Rejected { reason, message };
        let d = match self.discount_code(code) {
            Ok(Some(d)) => d,
            Ok(None) => return Err(rej("unknown", "Diesen Rabattcode gibt es nicht.".into())),
            Err(e) => return Err(rej("error", e)),
        };
        if !d.active {
            return Err(rej("inactive", "Dieser Rabattcode ist nicht aktiv.".into()));
        }
        let today = today();
        if !d.valid_from.is_empty() && today < d.valid_from {
            return Err(rej("not_yet", format!("Dieser Rabattcode gilt erst ab {}.", date_de(&d.valid_from))));
        }
        if !d.valid_until.is_empty() && today > d.valid_until {
            return Err(rej("expired", "Dieser Rabattcode ist abgelaufen.".into()));
        }
        if d.max_uses > 0 {
            let here: i64 = order_id
                .and_then(|oid| self.order(oid).ok().flatten())
                .filter(|o| o.discount_code.eq_ignore_ascii_case(&d.code) && o.status != "storniert")
                .map_or(0, |_| 1);
            if d.uses - here >= d.max_uses {
                return Err(rej("used_up", "Dieser Rabattcode ist schon vollständig eingelöst.".into()));
            }
        }
        if let Some(sub) = subtotal {
            if d.min_total > 0.0 && sub + 0.005 < d.min_total {
                return Err(rej("min_total", format!("Dieser Rabattcode gilt ab einem Bestellwert von {}.", money(d.min_total))));
            }
        }
        Ok(d)
    }

    /// Order value the discount applies to: all positions except shipping and the discount itself.
    pub fn discountable_total(&self, order_id: i64) -> DbResult<f64> {
        Ok(round2(self.items(order_id)?.iter().filter(|i| !i.discount && !is_shipping(&i.description)).map(|i| i.total()).sum()))
    }

    /// Use a code in an order (empty = remove it) and write its position.
    pub fn apply_discount(&self, order_id: i64, code: &str) -> DbResult<Option<DiscountCode>> {
        self.atomic(|| {
            let order = self.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
            if code.trim().is_empty() {
                self.c().execute("UPDATE orders SET discount_code = '' WHERE id = ?1", params![order_id]).map_err(err)?;
                self.c().execute("DELETE FROM order_items WHERE order_id = ?1 AND discount = 1", params![order_id]).map_err(err)?;
                return Ok(None);
            }
            if order.source == "ebay" {
                return Err("Bei eBay-Bestellungen kommt der Rabatt von eBay".into());
            }
            let d = self.check_discount(code, Some(self.discountable_total(order_id)?), Some(order_id))?;
            self.c().execute("UPDATE orders SET discount_code = ?1 WHERE id = ?2", params![d.code, order_id]).map_err(err)?;
            self.refresh_discount(order_id)?;
            Ok(Some(d))
        })
    }

    /// Rewrite the discount position after the positions changed. Codes Layra does not know
    /// (deleted, or eBay coupons) leave the order as it is.
    pub fn refresh_discount(&self, order_id: i64) -> DbResult<()> {
        self.atomic(|| {
            let Some(order) = self.order(order_id)? else { return Ok(()) };
            if order.discount_code.is_empty() || order.source == "ebay" {
                return Ok(());
            }
            let Some(d) = self.discount_code(&order.discount_code)? else { return Ok(()) };
            let amount = d.amount(self.discountable_total(order_id)?);
            let mut c = self.c();
            let tx = c.transaction().map_err(err)?;
            let existing: Option<(i64, f64, String)> = tx
                .query_row("SELECT id, unit_price, description FROM order_items WHERE order_id = ?1 AND discount = 1", params![order_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()
                .map_err(err)?;
            match existing {
                Some((id, price, desc)) if amount > 0.0 => {
                    if (price + amount).abs() > 0.004 || desc != d.label() {
                        tx.execute(
                            "UPDATE order_items SET unit_price = ?1, quantity = 1, description = ?2 WHERE id = ?3",
                            params![-amount, d.label(), id],
                        )
                        .map_err(err)?;
                    }
                }
                Some((id, ..)) => {
                    tx.execute("DELETE FROM order_items WHERE id = ?1", params![id]).map_err(err)?;
                }
                None if amount > 0.0 => {
                    let pos: i64 = tx
                        .query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM order_items WHERE order_id = ?1", params![order_id], |r| r.get(0))
                        .map_err(err)?;
                    tx.execute(
                        "INSERT INTO order_items (order_id, description, quantity, unit_price, cost, position, discount)
                         VALUES (?1, ?2, 1, ?3, 0, ?4, 1)",
                        params![order_id, d.label(), -amount, pos],
                    )
                    .map_err(err)?;
                }
                None => {}
            }
            tx.commit().map_err(err)
        })
    }

    /// Code and discount of an eBay order (coupon), shown like a Layra code.
    pub fn set_order_discount_code(&self, order_id: i64, code: &str) -> DbResult<()> {
        self.c().execute("UPDATE orders SET discount_code = ?1 WHERE id = ?2", params![code.trim(), order_id]).map_err(err)?;
        Ok(())
    }
}

fn date_de(s: &str) -> String {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").map(|d| d.format("%d.%m.%Y").to_string()).unwrap_or_else(|_| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput};

    fn code(db: &Db, c: &str, kind: &str, value: f64) -> i64 {
        db.create_discount_code(&DiscountInput { code: c.into(), kind: kind.into(), value, ..DiscountInput::default() }).unwrap()
    }

    #[test]
    fn shipping_is_told_by_the_first_word() {
        for t in ["Versand", "Versand\nDHL Paket", " versand: DHL", "Versandkosten", "VERSANDKOSTENPAUSCHALE (DE)", "Versand (versichert)", "Versandgebühr"] {
            assert!(is_shipping(t), "{t}");
        }
        for t in ["Versandkarton-Halter", "Versandetiketten-Spender\nPLA", "Halter für Versand", "", "3D-Druck: Versand"] {
            assert!(!is_shipping(t), "{t}");
        }
    }

    #[test]
    fn percentage_follows_positions_and_skips_shipping() {
        let db = Db::open_memory();
        code(&db, "dennis10", "prozent", 10.0);
        let o = db.create_order(&OrderInput::default()).unwrap();
        db.add_item(o, &ItemInput { description: "Vase".into(), unit_price: 20.0, quantity: Some(2.0), ..ItemInput::default() }).unwrap();
        db.add_item(o, &ItemInput { description: "Versand\nDHL".into(), unit_price: 5.0, ..ItemInput::default() }).unwrap();
        let d = db.apply_discount(o, " Dennis10 ").unwrap().unwrap();
        assert_eq!(d.code, "DENNIS10");
        assert_eq!(db.order(o).unwrap().unwrap().discount_code, "DENNIS10");
        let items = db.items(o).unwrap();
        let disc = items.iter().find(|i| i.discount).unwrap();
        assert_eq!((disc.description.as_str(), disc.unit_price), ("Rabattcode DENNIS10 (10 %)", -4.0));

        // another position: the discount grows with it
        let extra = db.add_item(o, &ItemInput { description: "Halter".into(), unit_price: 10.0, ..ItemInput::default() }).unwrap();
        assert_eq!(db.items(o).unwrap().iter().find(|i| i.discount).unwrap().unit_price, -5.0);
        db.delete_item(extra).unwrap();
        assert_eq!(db.items(o).unwrap().iter().find(|i| i.discount).unwrap().unit_price, -4.0);

        let list = db.discount_codes().unwrap();
        assert_eq!((list[0].uses, list[0].given, list[0].revenue), (1, 4.0, 41.0));

        // removing the position removes the code
        let disc = db.items(o).unwrap().into_iter().find(|i| i.discount).unwrap();
        db.delete_item(disc.id).unwrap();
        assert_eq!(db.order(o).unwrap().unwrap().discount_code, "");
        assert_eq!(db.discount_codes().unwrap()[0].uses, 0);
    }

    #[test]
    fn checks() {
        let db = Db::open_memory();
        code(&db, "FEST5", "betrag", 5.0);
        assert_eq!(db.check_discount("nix", None, None).unwrap_err().reason, "unknown");
        let d = db.check_discount("fest5", Some(3.0), None).unwrap();
        assert_eq!(d.amount(3.0), 3.0, "never more than the order value");
        db.create_discount_code(&DiscountInput { code: "ALT".into(), kind: "prozent".into(), value: 5.0, valid_until: "2020-01-01".into(), ..DiscountInput::default() })
            .unwrap();
        assert_eq!(db.check_discount("alt", None, None).unwrap_err().reason, "expired");
        let id = db
            .create_discount_code(&DiscountInput { code: "EINMAL".into(), kind: "prozent".into(), value: 5.0, max_uses: 1, min_total: 10.0, ..DiscountInput::default() })
            .unwrap();
        assert_eq!(db.check_discount("einmal", Some(9.0), None).unwrap_err().reason, "min_total");
        let o = db.create_order(&OrderInput::default()).unwrap();
        db.add_item(o, &ItemInput { description: "Teil".into(), unit_price: 12.0, ..ItemInput::default() }).unwrap();
        db.apply_discount(o, "einmal").unwrap();
        assert!(db.check_discount("einmal", Some(20.0), Some(o)).is_ok(), "its own order does not count");
        assert_eq!(db.check_discount("einmal", Some(20.0), None).unwrap_err().reason, "used_up");
        db.set_order_status(o, "storniert").unwrap();
        assert!(db.check_discount("einmal", Some(20.0), None).is_ok(), "cancelled orders free the use");
        assert!(db.create_discount_code(&DiscountInput { code: "Einmal".into(), kind: "prozent".into(), value: 5.0, ..DiscountInput::default() }).is_err());
        assert!(db.create_discount_code(&DiscountInput { code: "mit leer".into(), kind: "prozent".into(), value: 5.0, ..DiscountInput::default() }).is_err());

        // renaming carries over to the order
        db.update_discount_code(id, &DiscountInput { code: "zweimal".into(), kind: "prozent".into(), value: 5.0, max_uses: 2, ..DiscountInput::default() })
            .unwrap();
        assert_eq!(db.order(o).unwrap().unwrap().discount_code, "ZWEIMAL");
    }
}
