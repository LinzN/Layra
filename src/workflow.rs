//! The way of an order from the request to the parcel. Layra sees most steps itself (quote sent,
//! bought, printed, shipped), the owner ticks off the rest. A print is linked to the order it is
//! for by its file name. [`todo`] lists everything that waits for the owner.

use crate::article_prints::Ware;
use crate::customer_mails::When;
use crate::db::{now, Db, DbResult};
use crate::ebay::Listing;
use crate::ebay_orders::EbayOrder;
use crate::etsy_orders::EtsyOrder;
use crate::holidays::add_workdays;
use crate::inventory::Move;
use crate::item_calc::ItemCalc;
use crate::mail::MailLog;
use crate::many::{Of, IN_LIST};
use crate::orders::{Invoice, Item, Order, Product};
use crate::sql::{params, OptionalExtension};
use chrono::{Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS order_steps (
    order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    step     TEXT NOT NULL,
    done     TEXT NOT NULL,
    PRIMARY KEY (order_id, step)
);
-- prints for an order that are no position of it
CREATE TABLE IF NOT EXISTS order_jobs (
    job_id   INTEGER PRIMARY KEY,
    order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    created  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS order_jobs_order ON order_jobs(order_id);
"#;

/// The part a print is for, as the owner chose it: NULL = by its name, 0 = several parts together.
pub const MIGRATIONS: &[(&str, &str, &str)] = &[("order_jobs", "item_id", "INTEGER")];

/// Kept like a tick: the positions carry the real cost of the prints.
const IN_COST: &str = "druckkosten";

/// What Layra does by itself (Einstellungen → Automatik).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Automation {
    /// Link a print to the order whose file it prints and set the order to "in Arbeit".
    pub link_prints: bool,
    /// Working days a shop request may wait for its quote.
    pub quote_within: u32,
    /// Working days from the purchase to the parcel, if eBay gives no date.
    pub ship_within: u32,
    /// State whose public holidays are no working days, see `holidays`.
    pub holidays: String,
    /// Days after a quote until the customer is reminded once by mail (0 = never).
    pub remind_after: u32,
    /// End a quote that ran out: eBay listing and order.
    pub end_quotes: bool,
    /// Put the pieces of a finished print of an article on stock (eBay follows).
    pub stock_prints: bool,
    /// Days after which a shop request that was not bought is deleted (0 = never).
    pub delete_requests_after: u32,
}

impl Default for Automation {
    fn default() -> Self {
        Self { link_prints: true, quote_within: 2, ship_within: 3, holidays: "SL".into(), remind_after: 7, end_quotes: true, stock_prints: true, delete_requests_after: 180 }
    }
}

/// How far a step is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Done,
    /// The owner has to do it.
    #[default]
    Open,
    /// Waits for the customer.
    Waiting,
    /// A printer is at it.
    Running,
    /// Went wrong, the owner has to look at it.
    Problem,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Step {
    pub key: &'static str,
    pub title: &'static str,
    pub state: State,
    /// What there is to do, or how it went.
    pub hint: String,
    /// When it was done, empty if unknown.
    pub at: String,
    /// Ticked off by hand: the tick can be taken away again.
    pub ticked: bool,
    /// Can be ticked off by hand.
    pub manual: bool,
}

/// A print that belongs to an order.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct OrderPrint {
    pub job_id: i64,
    pub printer: String,
    pub filename: String,
    pub status: String,
    pub started: String,
    pub ended: Option<String>,
    pub seconds: f64,
    pub grams: f64,
    /// The print is a position of the order (else only linked).
    pub position: bool,
    /// Part the owner chose for it, see `MIGRATIONS`.
    #[serde(skip)]
    pub chosen: Option<i64>,
    /// With several parts: the one it is for, 0 = several of them together.
    pub item_id: Option<i64>,
    /// The owner can choose the part.
    pub choose: bool,
}

/// What a linked print is for.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Item(i64),
    /// Several parts on one plate, as the owner said.
    Together,
    /// An article of the order that is not on stock.
    Article,
    Unknown,
}

#[derive(Clone, Debug, Serialize)]
pub struct Flow {
    pub steps: Vec<Step>,
    /// Key of the step the order is at, empty when nothing is left.
    pub current: &'static str,
    /// Day (YYYY-MM-DD) until which it should be done.
    pub due: Option<String>,
    /// Filament that is missing for what is still to print.
    pub warn: Option<String>,
    pub prints: Vec<OrderPrint>,
    /// Mail to the customer that goes out soon or could not be sent.
    pub mail: Option<crate::customer_mails::Waiting>,
}

/// One entry of the to-do list: an order, an article, packaging material or a setting.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Todo {
    /// 0 for an article, packaging material or a setting.
    pub order_id: i64,
    pub product_id: Option<i64>,
    /// Packaging material that runs out.
    pub packaging_id: Option<i64>,
    /// Filament materials something in the settings is missing for.
    pub material: Option<String>,
    /// Request for an article from the shop.
    pub request_id: Option<i64>,
    /// Print the entry is about.
    pub job_id: Option<i64>,
    pub number: String,
    pub name: String,
    pub customer: String,
    pub source: String,
    pub key: &'static str,
    pub title: &'static str,
    pub hint: String,
    pub warn: Option<String>,
    pub state: State,
    pub due: Option<String>,
    /// Days left until `due`, negative when it is late.
    pub days: Option<i64>,
    /// Button that ticks the step off right in the list, empty if the step needs the order page.
    pub tick: &'static str,
}

// ---------- dates ----------

/// Local day of a time as Layra or eBay writes it.
fn day(ts: &str) -> Option<NaiveDate> {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|t| t.with_timezone(&chrono::Local).date_naive())
        .ok()
        .or_else(|| NaiveDate::parse_from_str(ts.get(..10)?, "%Y-%m-%d").ok())
}

fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// "25.12.", empty for an unknown time.
fn short(ts: &str) -> String {
    day(ts).map(|d| d.format("%d.%m.").to_string()).unwrap_or_default()
}

fn days_since(ts: &str) -> i64 {
    day(ts).map_or(0, |d| (today() - d).num_days())
}

// ---------- database ----------

/// Why a private print can't be sold.
pub const PRIVATE: &str = "Der Druck ist als privat markiert. Nimm die Markierung unter Drucke erst weg.";

impl Db {
    pub fn automation(&self) -> Automation {
        self.setting_json("automation").unwrap_or_default()
    }

    pub fn save_automation(&self, a: &Automation) -> DbResult<()> {
        self.set_setting("automation", &serde_json::to_string(a).map_err(err)?)
    }

    /// Steps ticked off by hand, with the time.
    fn ticks(&self, order_id: i64) -> DbResult<HashMap<String, String>> {
        let sql = format!("SELECT step, done, order_id FROM order_steps WHERE order_id {IN_LIST}");
        Ok(self.select_of(Of::Order, "ticks", order_id, &sql, |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect())
    }

    pub(crate) fn set_tick(&self, order_id: i64, step: &str, done: bool) -> DbResult<()> {
        let c = self.c();
        if done {
            c.execute(
                "INSERT INTO order_steps (order_id, step, done) VALUES (?1, ?2, ?3) ON CONFLICT(order_id, step) DO UPDATE SET done = excluded.done",
                params![order_id, step, now()],
            )
        } else {
            c.execute("DELETE FROM order_steps WHERE order_id = ?1 AND step = ?2", params![order_id, step])
        }
        .map(|_| ())
        .map_err(err)
    }

    /// Prints of an order, oldest first: linked ones and those that are positions of it.
    pub fn order_prints(&self, order_id: i64) -> DbResult<Vec<OrderPrint>> {
        let sql = format!(
            "SELECT j.id, j.printer, j.filename, j.status, j.started, j.ended, j.print_duration,
                    COALESCE((SELECT SUM(u.grams) FROM job_usage u WHERE u.job_id = j.id), 0.0),
                    CASE WHEN EXISTS (SELECT 1 FROM order_items i WHERE i.job_id = j.id) THEN 1 ELSE 0 END,
                    (SELECT o.item_id FROM order_jobs o WHERE o.job_id = j.id), x.order_id
             FROM (SELECT job_id, order_id FROM order_jobs WHERE order_id {IN_LIST}
                   UNION SELECT job_id, order_id FROM order_items WHERE order_id {IN_LIST} AND job_id IS NOT NULL) x
             JOIN jobs j ON j.id = x.job_id ORDER BY j.id"
        );
        self.select_of(Of::Order, "order_prints", order_id, &sql, |r| {
            Ok(OrderPrint {
                job_id: r.get(0)?,
                printer: r.get(1)?,
                filename: r.get(2)?,
                status: r.get(3)?,
                started: r.get(4)?,
                ended: r.get(5)?,
                seconds: r.get(6)?,
                grams: r.get(7)?,
                position: r.get::<_, i64>(8)? != 0,
                chosen: r.get(9)?,
                item_id: None,
                choose: false,
            })
        })
            .map_err(err)
    }

    /// Links a print to an order or takes the link away.
    pub fn set_job_order(&self, job_id: i64, order_id: Option<i64>) -> DbResult<()> {
        let job = self.job(job_id)?.ok_or("Druck nicht gefunden")?;
        if job.private && order_id.is_some() {
            return Err(PRIVATE.into());
        }
        let c = self.c();
        let position: Option<i64> =
            c.query_row("SELECT order_id FROM order_items WHERE job_id = ?1", params![job_id], |r| r.get(0)).optional().map_err(err)?;
        if let Some(o) = position {
            return Err(format!("Der Druck ist eine Position von Auftrag {}. Lösch die Position, dann lässt er sich zuordnen.", crate::orders::order_number(o)));
        }
        c.execute("DELETE FROM order_jobs WHERE job_id = ?1", params![job_id]).map_err(err)?;
        drop(c);
        if let Some(o) = order_id {
            self.order(o)?.ok_or("Auftrag nicht gefunden")?;
            self.c()
                .execute("INSERT INTO order_jobs (job_id, order_id, created) VALUES (?1, ?2, ?3)", params![job_id, o, now()])
                .map_err(err)?;
        }
        Ok(())
    }

    fn set_print_part(&self, job_id: i64, item_id: Option<i64>) -> DbResult<()> {
        self.c().execute("UPDATE order_jobs SET item_id = ?2 WHERE job_id = ?1", params![job_id, item_id]).map(|_| ()).map_err(err)
    }

    /// Only for the owner, the price is not touched.
    fn set_item_cost(&self, item_id: i64, cost: f64) -> DbResult<()> {
        self.c().execute("UPDATE order_items SET cost = ?2 WHERE id = ?1", params![item_id, cost]).map(|_| ()).map_err(err)
    }

    /// Order a print is linked to or a position of.
    pub fn job_order(&self, job_id: i64) -> DbResult<Option<i64>> {
        self.c()
            .query_row(
                "SELECT order_id FROM order_jobs WHERE job_id = ?1 UNION ALL SELECT order_id FROM order_items WHERE job_id = ?1 LIMIT 1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)
    }

    /// Calculations of the positions, by the id of the position. For an article that has to be
    /// printed it is the one of its print, also if only this variant is made from another model.
    pub fn order_calcs(&self, order_id: i64) -> DbResult<Vec<(i64, ItemCalc)>> {
        let sql = format!(
            "SELECT i.id, i.calc, COALESCE(v.calc, p.calc, ''), i.quantity * i.pieces, i.order_id FROM order_items i LEFT JOIN products p ON p.id = i.product_id AND i.to_print = 1
             LEFT JOIN product_variants v ON v.id = i.variant_id AND v.model_id IS NOT NULL AND i.to_print = 1
             WHERE i.order_id {IN_LIST} AND (i.calc <> '' OR COALESCE(v.calc, p.calc, '') <> '') ORDER BY i.id"
        );
        let read = |own: &str, article: &str, quantity: f64| {
            if own.is_empty() {
                Some(serde_json::from_str::<ItemCalc>(article).ok()?.for_pieces(quantity.ceil() as u32))
            } else {
                serde_json::from_str(own).ok()
            }
        };
        let rows: Vec<(i64, Option<ItemCalc>)> = self.select_of(Of::Order, "order_calcs", order_id, &sql, |r| {
            let (own, article): (String, String) = (r.get(1)?, r.get(2)?);
            Ok((r.get(0)?, read(&own, &article, r.get(3)?)))
        })?;
        Ok(rows.into_iter().filter_map(|(id, c)| Some((id, c?))).collect())
    }

    /// Pieces of an article that left the stock for an order.
    fn taken_for(&self, order_id: i64, product_id: i64, variant_id: Option<i64>) -> DbResult<i64> {
        let sql = format!(
            "SELECT product_id, COALESCE(variant_id, 0), -SUM(delta), order_id FROM stock_moves
             WHERE order_id {IN_LIST} AND reason <> 'druck' GROUP BY order_id, product_id, COALESCE(variant_id, 0)"
        );
        let taken: Vec<(i64, i64, i64)> = self.select_of(Of::Order, "taken_for", order_id, &sql, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(taken.iter().find(|t| (t.0, t.1) == (product_id, variant_id.unwrap_or(0))).map_or(0, |t| t.2))
    }
}

// ---------- steps ----------

/// Everything the steps of an order depend on.
struct Facts<'a> {
    db: &'a Db,
    o: &'a Order,
    ticks: HashMap<String, String>,
    items: Vec<Item>,
    calcs: Vec<(i64, ItemCalc)>,
    prints: Vec<OrderPrint>,
    /// Newest first, also those that could not be sent.
    mails: Vec<MailLog>,
    listing: Option<Listing>,
    ebay: Option<EbayOrder>,
    etsy: Option<EtsyOrder>,
    label: bool,
    invoice: Option<Invoice>,
    /// Its mail: wartet, gesendet or fehler, empty if Layra was not asked to send it.
    invoice_mail: String,
    /// When the customer last wrote.
    answered: Option<String>,
    /// Carrier and tracking number typed in for a parcel without eBay or Etsy.
    sent_with: (String, String),
}

/// Since when Layra keeps steps: the first start of a version that does. No customer is reminded
/// of an older quote, and what was shipped before counts as handed over.
pub fn since(db: &Db) -> DbResult<String> {
    if let Some(t) = db.setting("quotes_since") {
        return Ok(t);
    }
    db.c()
        .execute(
            "INSERT INTO order_steps (order_id, step, done)
             SELECT e.order_id, 'versand', MAX(CASE WHEN e.shipped = '' THEN e.updated ELSE e.shipped END) FROM ebay_orders e
             WHERE e.fulfillment = 'FULFILLED' AND EXISTS (SELECT 1 FROM orders o WHERE o.id = e.order_id)
               AND NOT EXISTS (SELECT 1 FROM order_steps s WHERE s.order_id = e.order_id AND s.step = 'versand')
             GROUP BY e.order_id",
            [],
        )
        .map_err(err)?;
    let t = now();
    db.set_setting("quotes_since", &t)?;
    Ok(t)
}

/// Until 2.107.0 the real cost of the prints replaced the working time, too. Puts it back into the
/// cost of what was printed before, and notes it for the articles that were sold. Runs once.
pub fn add_labor(db: &Db) -> DbResult<()> {
    if db.setting("labor_in_cost").is_some() {
        return Ok(());
    }
    db.atomic(|| {
        for o in db.orders()? {
            for i in db.items(o.id)? {
                if let Some(p) = i.product_id {
                    db.set_item_labor(i.id, (p, i.variant_id))?;
                }
                let Some(c) = db.item_calc(i.id)?.filter(|_| i.quantity > 0.0) else { continue };
                // a cost the owner put in stays
                if c.printed.is_some_and(|p| (p / i.quantity - i.cost).abs() < 0.006) {
                    db.set_item_cost(i.id, crate::orders::round2(i.cost + c.work_per_piece()))?;
                }
            }
        }
        db.set_setting("labor_in_cost", "1")
    })
}

/// Days an order shipped by a label from eBay stays on the list until the parcel is handed over.
const HANDOVER_DAYS: i64 = 3;

/// eBay puts a single article back on sale by itself when its purchase is cancelled. Layra would
/// not know that listing.
const NO_RELIST: &str = "Fragt eBay, ob der Artikel wieder eingestellt werden soll, nimm „Nein“. Darum kümmert sich Layra.";

fn is_article(i: &Item) -> bool {
    i.product_id.is_some()
}

fn is_ware(i: &Item) -> bool {
    !i.discount && !crate::discounts::is_shipping(&i.description)
}

impl<'a> Facts<'a> {
    fn load(db: &'a Db, o: &'a Order) -> DbResult<Self> {
        let invoice = db.order_invoice(o.id)?;
        Ok(Self {
            ticks: db.ticks(o.id)?,
            items: db.items(o.id)?,
            calcs: db.order_calcs(o.id)?,
            prints: db.order_prints(o.id)?,
            mails: db.mail_log(o.id)?,
            listing: db.ebay_listing(o.id),
            ebay: db.ebay_order_for(o.id),
            etsy: db.etsy_order_for(o.id),
            label: db.ship_labels(o.id)?.iter().any(|l| !l.old),
            invoice_mail: invoice.as_ref().map(|i| db.order_invoice_mail(o.id, i.id)).transpose()?.unwrap_or_default(),
            invoice,
            answered: db.last_answer(o.id)?,
            sent_with: db.order_parcel(o.id)?,
            db,
            o,
        })
    }

    fn tick(&self, key: &str) -> Option<&str> {
        self.ticks.get(key).map(String::as_str)
    }

    fn mail(&self, kind: &str) -> Option<&MailLog> {
        self.mails.iter().find(|m| m.kind == kind && m.error.is_none())
    }

    /// Step with the tick of the owner, if there is one.
    fn step(&self, key: &'static str, title: &'static str, hint: impl Into<String>) -> Step {
        let at = self.tick(key);
        Step {
            key,
            title,
            state: if at.is_some() { State::Done } else { State::Open },
            hint: if at.is_some() { String::new() } else { hint.into() },
            at: at.unwrap_or("").to_string(),
            ticked: at.is_some(),
            manual: true,
        }
    }

    fn sold(&self) -> bool {
        self.ebay.is_some() || self.etsy.is_some()
    }

    fn paid(&self) -> bool {
        self.ebay.as_ref().is_some_and(|e| matches!(e.payment.as_str(), "PAID" | "PARTIALLY_REFUNDED" | "FULLY_REFUNDED")) || self.etsy.as_ref().is_some_and(|e| e.paid)
    }

    /// eBay calls an order shipped as soon as its label is bought there. The parcel may still be
    /// on the table, so the last steps stay for a few days unless they are ticked off.
    fn label_bought(&self) -> bool {
        self.tick("versand").is_none()
            && self.ebay.as_ref().is_some_and(|e| e.fulfillment == "FULFILLED" && days_since(if e.shipped.is_empty() { &e.updated } else { &e.shipped }) < HANDOVER_DAYS)
    }

    /// Handed over, with the time if it is known.
    fn shipped(&self) -> Option<&str> {
        if let Some(at) = self.tick("versand") {
            return Some(at);
        }
        if self.label_bought() {
            return None;
        }
        if let Some(e) = self.ebay.as_ref().filter(|e| e.fulfillment == "FULFILLED") {
            return Some(&e.shipped);
        }
        if let Some(e) = self.etsy.as_ref().filter(|e| e.shipped) {
            return Some(&e.shipped_at);
        }
        (self.o.status == "abgerechnet").then_some("")
    }

    /// When the quote went out (eBay listing or mail), if it did.
    fn quoted(&self) -> Option<&str> {
        crate::quotes::sent_at(&self.mails, self.listing.as_ref())
    }

    /// Made for this customer: needs a quote. Sold articles and those from the catalog do not.
    fn custom(&self) -> bool {
        let mut ware = self.items.iter().filter(|i| is_ware(i)).peekable();
        !self.market() && (ware.peek().is_none() || !ware.all(is_article))
    }

    /// Came in as a purchase on eBay or Etsy.
    fn market(&self) -> bool {
        matches!(self.o.source.as_str(), "ebay" | "etsy")
    }

    /// The values of the slicer are in the calculation of a part made for this order.
    fn sliced(&self) -> bool {
        self.calcs.iter().any(|(id, c)| (c.edited || c.source == "druck") && self.items.iter().any(|i| i.id == *id && !is_article(i)))
    }

    /// No part of the request is only estimated any more.
    fn all_sliced(&self) -> bool {
        self.sliced() && !self.calcs.iter().any(|(id, c)| c.source == "shop" && !c.edited && self.items.iter().any(|i| i.id == *id && !is_article(i)))
    }

    /// Positions that have to be printed.
    fn to_print(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| is_ware(i) && (i.to_print || !is_article(i) && (i.job_id.is_some() || i.description.starts_with("3D-Druck"))))
    }

    /// Positions that are on the shelf.
    fn shelved(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| is_ware(i) && !i.to_print && (is_article(i) || self.market()))
    }

    /// How many prints each position takes: as many as the sliced files or the articles say, else one.
    fn prints_needed(&self) -> DbResult<Vec<(i64, usize)>> {
        let mut out = Vec::new();
        for i in self.to_print() {
            let n = match self.calcs.iter().find(|(id, _)| *id == i.id) {
                Some((_, c)) => c.prints.max(1),
                None => {
                    let pieces = i.product_id.map(|p| self.db.product(p)).transpose()?.flatten().map_or(1, |p| p.print_pieces.max(1));
                    if is_article(i) { (i.count() / pieces as f64).ceil().max(1.0) as u32 } else { 1 }
                }
            };
            out.push((i.id, n as usize));
        }
        Ok(out)
    }

    /// The part of the order a linked print is for: what the owner chose, else by the names of its
    /// files and the parts.
    fn part_of(&self, p: &OrderPrint) -> DbResult<Part> {
        let items = print_items(&self.items);
        match p.chosen {
            Some(0) => return Ok(Part::Together),
            Some(id) if items.iter().any(|i| i.id == id) => return Ok(Part::Item(id)),
            _ => {}
        }
        let print = untagged(&p.filename);
        let fit = |name: &str| {
            let name = untagged(name);
            if same_file(&print, &name.join(" ")) { name.len() } else { 0 }
        };
        let score = |i: &Item| {
            let files = self.calcs.iter().filter(|(id, _)| *id == i.id).flat_map(|(_, c)| &c.files).map(|f| fit(f)).max();
            fit(&item_name(i)).max(files.unwrap_or(0))
        };
        let scores: Vec<(usize, i64)> = items.iter().map(|i| (score(i), i.id)).collect();
        let best = scores.iter().map(|s| s.0).max().unwrap_or(0);
        if best > 0 {
            let hits: Vec<i64> = scores.iter().filter(|s| s.0 == best).map(|s| s.1).collect();
            return Ok(if let [one] = hits[..] { Part::Item(one) } else { Part::Unknown });
        }
        let articles: Vec<i64> = self.items.iter().filter(|i| i.to_print).filter_map(|i| i.product_id).collect();
        if !articles.is_empty() && crate::article_prints::articles_of(self.db, self.db.job_model(p.job_id)?, &p.filename, false)?.iter().any(|a| articles.contains(a)) {
            return Ok(Part::Article);
        }
        // nothing else it could be for
        Ok(if let [only] = items[..] { Part::Item(only.id) } else { Part::Unknown })
    }

    /// How many of the prints the order takes are there, and the names of the parts that are not.
    /// A second print of one part does not stand for another.
    fn prints_there(&self, finished: &[&OrderPrint], needed: &[(i64, usize)]) -> DbResult<(usize, Vec<String>)> {
        let parts = print_items(&self.items);
        if parts.len() < 2 {
            return Ok((finished.len(), Vec::new()));
        }
        let mut count: HashMap<i64, usize> = HashMap::new();
        let mut other = 0;
        for p in finished {
            match self.part_of(p)? {
                _ if p.position => other += 1,
                Part::Item(id) => *count.entry(id).or_default() += 1,
                Part::Together => parts.iter().for_each(|i| *count.entry(i.id).or_default() += 1),
                Part::Article | Part::Unknown => other += 1,
            }
        }
        let (mut there, mut missing) = (other, Vec::new());
        for i in parts {
            let need = needed.iter().find(|n| n.0 == i.id).map_or(0, |n| n.1);
            let have = count.get(&i.id).copied().unwrap_or(0).min(need);
            there += have;
            if have < need && other == 0 {
                missing.push(item_name(i));
            }
        }
        Ok((there, missing))
    }

    /// Prints that count: after "Nochmal drucken" only newer ones.
    fn prints(&self) -> impl Iterator<Item = &OrderPrint> {
        let from = self.tick("nachdruck").unwrap_or("");
        self.prints.iter().filter(move |p| p.started.as_str() >= from)
    }

    /// What the order charges for shipping.
    fn shipping(&self) -> f64 {
        self.items.iter().filter(|i| !i.discount && crate::discounts::is_shipping(&i.description)).map(Item::total).sum()
    }

    /// Carrier and number of the parcel, once they are known.
    fn tracking(&self) -> Option<(&str, &str)> {
        let ebay = self.ebay.as_ref().map(|e| (e.carrier.as_str(), e.tracking.as_str()));
        let etsy = self.etsy.as_ref().map(|e| (e.carrier.as_str(), e.tracking.as_str()));
        let own = Some((self.sent_with.0.as_str(), self.sent_with.1.as_str()));
        let (carrier, number) = ebay.into_iter().chain(etsy).chain(own).find(|(_, number)| !number.is_empty())?;
        Some((crate::ebay_orders::carrier_name(carrier), number))
    }

    /// Goes out as a parcel, else the customer picks it up. For a request from the shop that is
    /// chosen with the quote or when the customer agrees without one.
    fn parcel(&self) -> bool {
        let chosen = self.quoted().is_some() || self.tick("kauf").is_some();
        self.sold() || self.label || self.items.iter().any(|i| !i.discount && crate::discounts::is_shipping(&i.description)) || (self.o.source == "shop" && !chosen)
    }

    /// Everything is an article from the shelf: prints of the order are history.
    fn all_shelved(&self) -> bool {
        let mut ware = self.items.iter().filter(|i| is_ware(i)).peekable();
        self.tick("nachdruck").is_none() && ware.peek().is_some() && ware.all(|i| is_article(i) && !i.to_print)
    }

    fn calcs_to_print(&self) -> Vec<ItemCalc> {
        self.to_print().filter_map(|i| self.calcs.iter().find(|(id, _)| *id == i.id)).map(|(_, c)| c.clone()).collect()
    }

    /// Filament that is missing for what is still to print.
    fn shortage(&self) -> DbResult<Option<String>> {
        let calcs = self.calcs_to_print();
        if calcs.iter().all(|c| c.filaments.iter().all(|f| f.material.is_empty())) {
            return Ok(None);
        }
        Ok(crate::slicer::shortage(&calcs, &self.db.spools(false)?))
    }

    fn check(&self) -> Step {
        let mut s = self.step("pruefen", "Anfrage prüfen", "Passen Modell, Farbe und Wunsch? Sonst frag nach oder sag ab.");
        let asked = self.mail("rueckfrage").map(|m| m.created.clone());
        // nobody slices what cannot be printed
        if s.state != State::Done && (self.o.status != "anfrage" || self.sold() || self.sliced() || asked.is_some()) {
            s.state = State::Done;
            s.hint.clear();
            s.at = asked.unwrap_or_default();
        }
        s
    }

    /// Waits for the answer to a question, as long as there is no quote.
    fn answer(&self) -> Option<Step> {
        let asked = self.mail("rueckfrage").filter(|_| self.quoted().is_none() && !self.sold())?;
        let mut s = self.step("antwort", "Antwort des Kunden", "");
        // a new question after the last answer
        if let Some(at) = self.answered.as_ref().filter(|t| **t >= asked.created && s.at < asked.created) {
            (s.ticked, s.state, s.at) = (false, State::Done, at.clone());
            s.hint.clear();
        }
        if s.at.as_str() < asked.created.as_str() {
            let days = days_since(&asked.created);
            (s.ticked, s.at) = (false, String::new());
            (s.state, s.hint) = if days < 4 {
                (State::Waiting, format!("Rückfrage vom {} ist verschickt. {}", short(&asked.created), if self.db.mail_settings().inbox().is_some() { "Layra meldet sich, sobald die Antwort da ist." } else { "Hak den Schritt ab, sobald die Antwort da ist." }))
            } else {
                (State::Open, format!("Seit {days} Tagen keine Antwort auf deine Rückfrage. Frag noch einmal nach oder sag ab."))
            };
        }
        Some(s)
    }

    fn slice(&self) -> Step {
        let shop = self.o.source == "shop";
        let hint = if shop && self.to_print().count() > 1 {
            "Slice jedes Teil und zieh die Druckdateien hierher, gern alle auf einmal. Heißen sie wie die Teile, ordnet Layra sie selbst zu und rechnet mit echter Druckzeit und echtem Verbrauch."
        } else if shop {
            "Slice das Modell und zieh die fertige Druckdatei hierher. Layra rechnet dann mit echter Druckzeit und echtem Verbrauch."
        } else {
            "Zieh eine Druckdatei hierher oder leg die Positionen von Hand an."
        };
        let mut s = self.step("slicen", if shop { "Druckdatei einlesen" } else { "Positionen anlegen" }, hint);
        if s.state != State::Done && (self.all_sliced() || !self.prints.is_empty() || (!shop && self.items.iter().any(is_ware))) {
            s.state = State::Done;
            s.hint.clear();
        }
        s.manual = shop;
        s
    }

    fn quote(&self) -> Step {
        let mut s = self.step("angebot", "Angebot senden", "");
        if let Some(at) = self.quoted() {
            (s.state, s.at, s.ticked) = (State::Done, at.to_string(), false);
        } else if self.sold() || self.invoice.is_some() || self.tick("kauf").is_some() || !matches!(self.o.status.as_str(), "anfrage" | "angebot" | "offen") {
            s.state = State::Done;
        }
        if s.state == State::Done {
            if self.tick("kauf").is_some() && self.mail("angebot").is_none() && !self.sold() {
                s.hint = "Der Kunde hat ohne Angebot zugesagt.".into();
            }
            return s;
        }
        let price: f64 = self.items.iter().filter(|i| is_ware(i) || i.discount).map(Item::total).sum();
        let shipping = self.shipping();
        s.hint = match &self.listing {
            Some(l) if l.status == "fehler" => {
                s.state = State::Problem;
                format!("Das eBay-Angebot hat nicht geklappt: {}", l.error)
            }
            Some(l) if l.status == "beendet" => "Das eBay-Angebot ist beendet. Schick ein neues oder sag ab.".into(),
            Some(_) => {
                s.state = State::Problem;
                "Das Angebot steht bei eBay, aber die E-Mail an den Kunden ging nicht raus. Schick es noch einmal.".into()
            }
            _ if price <= 0.0 => "Es fehlt noch ein Preis.".into(),
            _ if shipping > 0.0 => format!("{} und {} Versand.", crate::invoice::money(price), crate::invoice::money(shipping)),
            _ => format!("{}, noch ohne Versand.", crate::invoice::money(price)),
        };
        s
    }

    fn purchase(&self, custom: bool) -> Step {
        let mut s = self.step("kauf", if custom { "Kunde kauft bei eBay" } else { "Bezahlung" }, "");
        let bought = self.ebay.as_ref().map(|e| e.created.clone()).or(self.etsy.as_ref().map(|e| e.created.clone()));
        if self.paid() || (!self.sold() && (self.invoice.is_some() || matches!(self.o.status.as_str(), "in_arbeit" | "fertig" | "abgerechnet"))) {
            (s.state, s.ticked, s.at) = (State::Done, false, bought.clone().unwrap_or(s.at));
            s.hint.clear();
        }
        if s.state == State::Done && !self.sold() {
            s.title = "Zusage";
            let how = self.invoice.as_ref().map(|i| crate::orders::paid_by(&i.payment)).filter(|h| !h.is_empty());
            s.hint = how.map(|h| format!("Der Kunde zahlt {h}, nicht bei eBay.")).unwrap_or_default();
        } else if s.state != State::Done {
            (s.state, s.hint) = match (bought, self.quoted()) {
                // eBay lets the seller cancel an unpaid purchase after four days
                (Some(t), _) if days_since(&t) >= 4 => {
                    (State::Open, format!("Seit {} Tagen nicht bezahlt. Du kannst den Kauf bei eBay abbrechen. {NO_RELIST}", days_since(&t)))
                }
                (Some(t), _) => (State::Waiting, format!("Gekauft am {}, die Zahlung steht noch aus.", short(&t))),
                (None, Some(t)) => self.waiting_for_purchase(t),
                (None, None) => (State::Waiting, "Wartet auf den Kauf.".into()),
            };
        }
        s
    }

    /// "Angebot vom 25.12., gültig bis 24.01. Layra erinnert am 01.01." A quote that ran out and
    /// is not ended by Layra is up to the owner.
    fn waiting_for_purchase(&self, sent: &str) -> (State, String) {
        let Some((from, until)) = crate::quotes::period(self.db, sent, self.listing.as_ref()) else { return (State::Waiting, String::new()) };
        let auto = self.db.automation();
        let show = |d: NaiveDate| d.format("%d.%m.").to_string();
        if until < today() && !crate::quotes::ends_by_itself(self.db, sent) {
            return (State::Open, format!("Das Angebot vom {} ist seit dem {} abgelaufen. Schick es noch einmal oder zieh es zurück.", show(from), show(until)));
        }
        let remind = from + Duration::days(auto.remind_after as i64);
        let more = match self.mail("erinnerung").filter(|m| m.created.as_str() > sent) {
            Some(m) => format!(" Erinnert am {}", short(&m.created)),
            None if auto.remind_after > 0 && remind < until && remind >= today() && !self.o.customer_email.is_empty() => format!(" Layra erinnert am {}", show(remind)),
            None => String::new(),
        };
        (State::Waiting, format!("Angebot vom {}, gültig bis {}{more}", show(from), show(until)))
    }

    /// Fetching articles from the shelf.
    fn fetch(&self) -> DbResult<Option<Step>> {
        if self.shelved().next().is_none() {
            return Ok(None);
        }
        let list = self.shelved().map(|i| {
            let name = i.description.lines().next().unwrap_or("").to_string();
            let variant = i.variant_id.and_then(|v| self.db.variant(v).ok().flatten()).map(|v| format!(" ({})", v.values.join(", ")));
            let place = i.product_id.and_then(|p| self.db.product(p).ok().flatten()).map(|p| p.location.trim().to_string()).filter(|l| !l.is_empty());
            let qty = if i.count() > 1.0 { format!("{} × ", i.count()) } else { String::new() };
            format!("{qty}{name}{}{}", variant.unwrap_or_default(), place.map(|p| format!(", Lagerort {p}")).unwrap_or_default())
        });
        Ok(Some(self.step("holen", "Ware aus dem Lager holen", list.collect::<Vec<_>>().join("; "))))
    }

    fn print(&self) -> DbResult<Step> {
        let mut s = self.step("drucken", "Drucken", "Starte den Druck. Layra erkennt ihn am Dateinamen.");
        let prints: Vec<&OrderPrint> = self.prints().collect();
        let finished: Vec<&OrderPrint> = prints.iter().copied().filter(|p| p.status == "finished").collect();
        let needed = self.prints_needed()?;
        let (there, missing) = self.prints_there(&finished, &needed)?;
        let needed = needed.iter().map(|n| n.1).sum::<usize>().max(1);
        if self.all_shelved() {
            s.state = State::Done;
            s.hint.clear();
        } else if let Some(p) = prints.iter().find(|p| p.status == "running") {
            s.state = State::Running;
            s.hint = format!("Druckt gerade: {}", file_label(&p.filename));
            s.ticked = false;
        } else if s.state == State::Done {
        } else if there >= needed {
            s.state = State::Done;
            s.at = finished.last().and_then(|p| p.ended.clone()).unwrap_or_default();
            let (sec, g) = finished.iter().fold((0.0, 0.0), |a, p| (a.0 + p.seconds, a.1 + p.grams));
            s.hint = format!("{} h, {} g", crate::mail::number(sec / 3600.0, 1), crate::mail::number(g, 0));
        } else if let Some(p) = prints.last().filter(|p| p.status != "finished") {
            s.state = State::Problem;
            s.hint = match p.status.as_str() {
                "failed" => format!("Der Druck „{}“ ist fehlgeschlagen. Starte ihn neu.", file_label(&p.filename)),
                "cancelled" => format!("Der Druck „{}“ wurde abgebrochen. Starte ihn neu.", file_label(&p.filename)),
                _ => format!("Der Druck „{}“ ist zu Ende, aber Layra weiß nicht, ob er gelungen ist.", file_label(&p.filename)),
            };
        } else if !finished.is_empty() {
            s.hint = format!("{there} von {needed} Drucken fertig.");
            if !missing.is_empty() {
                s.hint += &format!(" Es fehlt noch: {}.", missing.join(", "));
            }
        } else if needed > 1 {
            s.hint = format!("Dafür sind {needed} Drucke nötig. Layra erkennt sie am Dateinamen.");
        }
        Ok(s)
    }

    fn pack(&self, parcel: bool) -> Step {
        let hint = if parcel {
            "Teil prüfen, mit Lieferschein, Rechnung und Infobrief einpacken, Siegel aufkleben.".to_string()
        } else {
            let s = self.db.mail_settings();
            let told = s.configured() && s.tell_shipped && !self.o.customer_email.trim().is_empty();
            let mail = if told { " Klickst du auf „Liegt bereit“, schreibt Layra dem Kunden, dass die Ware abgeholt werden kann." } else { "" };
            format!("Teil prüfen und mit der Rechnung bereitlegen, der Kunde holt es ab.{mail} Soll es doch verschickt werden, trag unten bei den Positionen den Versand ein.")
        };
        let mut s = self.step("packen", if parcel { "Kontrollieren und verpacken" } else { "Kontrollieren und bereitlegen" }, hint);
        if s.state != State::Done && self.o.status == "fertig" {
            s.state = State::Done;
        }
        s
    }

    fn label(&self) -> Step {
        let mut s = self.step(
            "label",
            "Versandlabel",
            if self.ebay.is_some() { "Bei eBay kaufen und hierher ziehen, dann auf den Etikettenbogen drucken." } else { "Label kaufen und hierher ziehen." },
        );
        if s.state != State::Done && (self.label || self.tracking().is_some() || self.label_bought()) {
            s.state = State::Done;
        }
        s
    }

    fn handover(&self, parcel: bool) -> Step {
        let hint = match (parcel, self.sold()) {
            (false, _) => "Gib dem Kunden die Ware.",
            (true, _) if self.label_bought() => "Bei eBay gilt die Bestellung mit dem Label schon als verschickt. Hak ab, sobald das Paket abgegeben ist.",
            (true, true) => "Gib das Paket ab und melde den Versand, dann bekommt der Käufer die Sendungsnummer.",
            (true, false) => "Gib das Paket ab.",
        };
        let tracking = self.tracking().map(|(carrier, number)| format!("{carrier} {number}")).unwrap_or_default();
        let mut s = self.step("versand", if parcel { "Paket abgeben" } else { "Übergeben" }, hint);
        // else eBay would not hear of it
        s.manual = !self.sold() || self.label_bought();
        if let Some(at) = self.shipped() {
            s.state = State::Done;
            if s.at.is_empty() {
                s.at = at.to_string();
            }
            s.hint = tracking;
        }
        s
    }

    /// Layra writes the invoice as soon as the order is paid on eBay or Etsy.
    fn bill_comes(&self, bought_later: bool) -> bool {
        let auto = || if self.o.source == "etsy" { self.db.etsy_settings().auto_invoice } else { self.db.ebay_settings().auto_invoice };
        !self.paid() && self.tick("kauf").is_none() && (self.sold() || bought_later) && auto()
    }

    /// The invoice: Layra writes and sends it with the payment, else the owner does.
    fn bill(&self, bought_later: bool) -> Step {
        let by_mail = self.db.mail_settings().configured() && !self.o.customer_email.trim().is_empty();
        let hint = match (by_mail, self.shipped().is_some()) {
            (true, false) => "Sie geht per E-Mail an den Kunden und liegt gedruckt bei.",
            (true, true) => "Sie geht per E-Mail an den Kunden.",
            (false, false) => "Leg sie gedruckt bei.",
            (false, true) => "",
        };
        let mut s = self.step("rechnung", "Rechnung schreiben", hint);
        let Some(inv) = &self.invoice else {
            if s.state == State::Done {
                s.hint = "Ohne Rechnung.".into();
            } else if self.o.status == "abgerechnet" {
                (s.state, s.hint) = (State::Done, String::new());
            } else if self.bill_comes(bought_later) {
                (s.state, s.title, s.hint) = (State::Waiting, "Rechnung", "Layra schreibt sie, sobald der Kunde bezahlt hat.".into());
            }
            return s;
        };
        let sent = self.mails.iter().find(|m| m.kind == "rechnung" && m.error.is_none() && m.created >= inv.created);
        let failed = self.invoice_mail == "fehler" && sent.is_none();
        if failed && s.state != State::Done {
            let why = self.mails.iter().find(|m| m.kind == "rechnung").and_then(|m| m.error.as_deref()).map(|e| format!(" ({e})")).unwrap_or_default();
            let how = if self.market() { "Schick sie noch einmal oder häng das PDF an eine Nachricht bei eBay." } else { "Schick sie noch einmal oder leg sie ins Paket." };
            (s.state, s.title) = (State::Problem, "Rechnung schicken");
            s.hint = format!("Rechnung {} kam nicht beim Kunden an{why}. {how}", inv.number);
            return s;
        }
        (s.state, s.title, s.ticked, s.at) = (State::Done, "Rechnung", s.ticked && failed, inv.created.clone());
        s.hint = match sent {
            Some(m) => format!("{} ging am {} an {}.", inv.number, short(&m.created), m.recipient),
            None if self.invoice_mail == "wartet" => format!("{} geht gleich per E-Mail an {}.", inv.number, inv.customer_email),
            None => format!("{}, noch nicht per E-Mail verschickt.", inv.number),
        };
        s
    }

    /// The money for an invoice that is not paid on eBay or Etsy, and whether the work goes on
    /// without waiting for it: paid in cash with the goods, or the owner said so.
    fn money(&self) -> Option<(Step, bool)> {
        let inv = self.invoice.as_ref().filter(|_| !self.sold())?;
        let later = inv.payment == "bar" || self.tick("spaeter").is_some();
        let how = crate::orders::paid_by(&inv.payment);
        let amount = [crate::invoice::money(inv.total).as_str(), how].join(" ").trim_end().to_string();
        let mut s = self.step("zahlung", "Zahlungseingang", "");
        (s.state, s.hint, s.at, s.ticked) = if inv.status == "bezahlt" {
            (State::Done, format!("{amount}."), inv.paid_date.clone().unwrap_or_default(), true)
        } else if inv.payment == "bar" {
            (State::Open, format!("{amount} bei der Übergabe."), String::new(), false)
        } else if day(&inv.due_date).is_some_and(|d| d < today()) {
            (State::Open, format!("{amount}, fällig seit dem {} Ist das Geld nicht da, erinnere den Kunden.", short(&inv.due_date)), String::new(), false)
        } else {
            (State::Waiting, format!("{amount}, fällig am {}", short(&inv.due_date)), String::new(), false)
        };
        Some((s, later))
    }

    /// Articles that can go back on stock: taken from it or printed for the order.
    fn returnable(&self) -> DbResult<Vec<&Item>> {
        let printed = self.prints().any(|p| p.status == "finished");
        let mut out = Vec::new();
        for i in self.items.iter().filter(|i| !i.to_print || printed) {
            let Some(p) = i.product_id else { continue };
            if self.market() || i.to_print || self.db.taken_for(self.o.id, p, i.variant_id)? > 0 {
                out.push(i);
            }
        }
        Ok(out)
    }

    /// Cancelled or paid back: do the pieces go back on stock?
    fn back_to_stock(&self) -> DbResult<Option<Step>> {
        let cancelled = self.o.status == "storniert";
        let refunded = self.ebay.as_ref().map_or(0.0, |e| e.refunded);
        if !(cancelled || refunded > 0.0) || (self.tick("bestand").is_none() && self.returnable()?.is_empty()) {
            return Ok(None);
        }
        let hint = if cancelled {
            format!("{} ist storniert. Liegt die Ware wieder im Lager, buch sie zurück in den Bestand.", if self.sold() { "Die Bestellung" } else { "Der Auftrag" })
        } else {
            format!("{} sind erstattet. Kommt die Ware zurück, buch sie nach der Kontrolle wieder ein.", crate::invoice::money(refunded))
        };
        Ok(Some(self.step("bestand", "Bestand nach Rückgabe", hint)))
    }

    /// The buyer wants to cancel: that has to be answered on eBay.
    fn cancel_request(&self) -> Option<Step> {
        self.ebay.as_ref().filter(|e| e.cancel_asked && e.fulfillment != "FULFILLED")?;
        let hint = format!("Der Käufer möchte die Bestellung stornieren. Beantworte das bei eBay, bevor du weitermachst. {NO_RELIST}");
        let mut s = self.step("storno", "Stornowunsch beantworten", hint);
        (s.state, s.manual) = (State::Problem, false);
        Some(s)
    }

    fn steps(&self) -> DbResult<Vec<Step>> {
        if self.o.status == "storniert" {
            return Ok(self.back_to_stock()?.into_iter().collect());
        }
        let custom = self.custom();
        let mut agreed = false;
        let mut steps: Vec<Step> = self.cancel_request().into_iter().collect();
        if custom {
            if self.o.source == "shop" {
                steps.push(self.check());
            }
            steps.extend(self.answer());
            let quote = self.quote();
            let slice = self.slice();
            // sent without slicing: that comes with the print now
            if slice.state == State::Done || quote.state != State::Done {
                steps.push(slice);
            }
            agreed = quote.ticked && !self.sold();
            steps.push(quote);
            if !agreed {
                steps.push(self.purchase(true));
            }
        } else if self.market() {
            steps.push(self.purchase(false));
        }
        steps.extend(self.fetch()?);
        if custom || self.items.iter().any(|i| i.to_print) || self.tick("nachdruck").is_some() || self.prints.iter().any(|p| !p.position) {
            steps.push(self.print()?);
        }
        let parcel = self.parcel();
        steps.push(self.pack(parcel));
        if parcel {
            steps.push(self.label());
        }
        steps.push(self.handover(parcel));
        // handed over: everything before it is done, too
        if self.shipped().is_some() {
            for s in steps.iter_mut().filter(|s| s.state != State::Done) {
                s.state = State::Done;
                s.hint.clear();
            }
        } else if self.o.status == "fertig" {
            // set to "fertig" by hand
            for s in steps.iter_mut().take_while(|s| s.key != "packen").filter(|s| s.state != State::Done && !matches!(s.key, "kauf" | "storno")) {
                s.state = State::Done;
                s.hint.clear();
            }
        }
        // the invoice comes with the purchase, one written by hand has to be ready for the parcel
        let place = |key: &str| steps.iter().position(|s| s.key == key);
        let bought_later = custom && !agreed;
        let with_purchase = place("kauf").map(|i| i + 1).filter(|_| self.invoice.is_some() || self.bill_comes(bought_later));
        let at = with_purchase.or(place("packen")).unwrap_or(steps.len());
        steps.insert(at, self.bill(bought_later));
        match self.money() {
            Some((s, true)) => steps.push(s),
            Some((s, false)) => steps.insert(at + 1, s),
            None => {}
        }
        steps.extend(self.back_to_stock()?);
        Ok(steps)
    }

    fn due(&self, current: &str) -> Option<NaiveDate> {
        let auto = self.db.automation();
        if matches!(current, "pruefen" | "slicen" | "angebot") && self.o.source == "shop" && self.quoted().is_none() {
            return day(&self.o.created).map(|d| add_workdays(d, auto.quote_within, &auto.holidays));
        }
        if self.paid() && self.shipped().is_none() && self.o.status != "storniert" {
            let ship_by = self.ebay.as_ref().and_then(|e| day(&e.ship_by));
            let bought = self.ebay.as_ref().map(|e| e.created.as_str()).or(self.etsy.as_ref().map(|e| e.created.as_str()));
            return ship_by.or_else(|| bought.and_then(day).map(|d| add_workdays(d, auto.ship_within, &auto.holidays)));
        }
        None
    }
}

/// File name of a print as it is shown: without folders and ".gcode".
fn file_label(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let lower = base.to_lowercase();
    let end = [".gcode.3mf", ".gcode", ".bgcode", ".3mf"].iter().find(|e| lower.ends_with(*e)).map_or(base.len(), |e| base.len() - e.len());
    base[..end].to_string()
}

/// Whether prices of the order may still change by themselves: no quote is out, nothing is
/// bought or invoiced.
pub fn price_open(db: &Db, o: &Order) -> DbResult<bool> {
    let f = Facts::load(db, o)?;
    Ok(!f.sold() && f.quoted().is_none() && f.invoice.is_none() && matches!(o.status.as_str(), "anfrage" | "angebot" | "offen"))
}

/// Positions a sliced file can be for: parts made for this order.
pub fn print_items(items: &[Item]) -> Vec<&Item> {
    items.iter().filter(|i| is_ware(i) && !is_article(i) && i.job_id.is_none()).collect()
}

/// "3D-Druck: Halter V2\nPLA, Schwarz" → "Halter V2"
fn item_name(i: &Item) -> String {
    i.description.lines().next().unwrap_or("").trim_start_matches("3D-Druck:").trim().to_string()
}

/// Words of a file name without the mark of the order.
fn untagged(filename: &str) -> Vec<String> {
    let mut file = words(filename);
    if file.len() > 1 && file[0].strip_prefix('a').is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
        file.remove(0);
    }
    file
}

/// The position a file is for: the only one, or the one with the same name.
pub fn item_for_file(items: &[Item], filename: &str) -> Option<i64> {
    let list = print_items(items);
    if let [only] = list[..] {
        return Some(only.id);
    }
    let file = untagged(filename);
    let hits: Vec<i64> = list.iter().filter(|i| same_file(&file, &item_name(i))).map(|i| i.id).collect();
    if let [one] = hits[..] { Some(one) } else { None }
}

/// The steps of an order and where it stands.
pub fn flow(db: &Db, o: &Order) -> DbResult<Flow> {
    let mut f = Facts::load(db, o)?;
    let steps = f.steps()?;
    if print_items(&f.items).len() > 1 {
        for n in 0..f.prints.len() {
            let part = f.part_of(&f.prints[n])?;
            let p = &mut f.prints[n];
            p.choose = !p.position && part != Part::Article;
            p.item_id = match part {
                Part::Item(id) => Some(id),
                Part::Together => Some(0),
                _ => None,
            };
        }
    }
    let current = steps.iter().find(|s| s.state != State::Done).map_or("", |s| s.key);
    let due = f.due(current).map(|d| d.to_string());
    let printing = steps.iter().any(|s| s.key == "drucken" && matches!(s.state, State::Open | State::Problem));
    let warn = if printing { f.shortage()? } else { None };
    Ok(Flow { steps, current, due, warn, prints: f.prints, mail: db.customer_mail(o)? })
}

/// A spool the order's print needs and where it is.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct SpoolPlace {
    pub id: i64,
    pub label: String,
    pub color: String,
    /// What the print takes and what is on the spool.
    pub grams: f64,
    pub left: f64,
    /// Printer and head it is in ("Snapmaker U1 T2"), empty if it is in none.
    pub loaded: String,
    /// Storage place, empty if none is noted.
    pub location: String,
    pub dried: Option<String>,
    /// Still closed, it has to be opened for the print.
    pub sealed: bool,
}

/// Spools to load for what the order has to print.
pub fn spools_to_load(db: &Db, o: &Order) -> DbResult<Vec<SpoolPlace>> {
    let calcs = Facts::load(db, o)?.calcs_to_print();
    if calcs.iter().all(|c| c.filaments.is_empty()) {
        return Ok(Vec::new());
    }
    let (spools, heads, printers, dried) = (db.spools(false)?, db.assignments()?, db.printers()?, db.spools_dried()?);
    let loaded: Vec<i64> = heads.iter().map(|a| a.spool_id).collect();
    let place = |id: i64| {
        let a = heads.iter().find(|a| a.spool_id == id)?;
        let name = printers.iter().find(|p| p.name == a.printer).map(|p| p.display_name.trim()).filter(|n| !n.is_empty()).unwrap_or(&a.printer);
        Some(format!("{name} T{}", a.toolhead + 1))
    };
    let show = |(grams, s): (f64, &crate::db::Spool)| SpoolPlace {
        id: s.id,
        label: s.label(),
        color: s.color_hex.clone(),
        grams,
        left: s.remaining_g(),
        loaded: place(s.id).unwrap_or_default(),
        location: s.location.trim().to_string(),
        dried: dried.get(&s.id).cloned(),
        sealed: s.sealed,
    };
    Ok(crate::slicer::spools_to_load(&calcs, &spools, &loaded).into_iter().map(show).collect())
}

/// Other orders of the same customer that are sold and not on their way yet: one parcel may do
/// for all of them.
pub fn same_parcel(db: &Db, o: &Order) -> DbResult<Vec<Order>> {
    let key = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    // eBay gives every purchase another mail address
    let who = |x: &Order| (key(&x.customer_name), key(&x.customer_address));
    let (mail, me) = (key(&o.customer_email), who(o));
    let same = |x: &Order| (!mail.is_empty() && key(&x.customer_email) == mail) || (!me.0.is_empty() && !me.1.is_empty() && who(x) == me);
    let mut others = db.open_orders()?;
    others.retain(|x| x.id != o.id && matches!(x.status.as_str(), "offen" | "in_arbeit" | "fertig") && same(x));
    let waits = db.each_order(&others, |x| Ok(matches!(flow(db, x)?.current, "holen" | "drucken" | "packen" | "label" | "versand")))?;
    Ok(others.into_iter().zip(waits).filter(|x| x.1).map(|x| x.0).collect())
}

// ---------- what the customer sees ----------

/// A step on the status page of the shop.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CustomerStep {
    /// request, quote, purchase, print or shipping.
    pub key: &'static str,
    /// done, current or open.
    pub state: &'static str,
    /// Day (YYYY-MM-DD) it was done, empty if unknown.
    pub date: String,
    /// More about the step: question (since `date`), payment, transfer or printing for the current
    /// one, direct if it was agreed without a quote or without buying on eBay, pickup or ready (for
    /// it) instead of shipping.
    pub note: &'static str,
}

/// A quote that can be bought on eBay right now.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct OpenQuote {
    pub total: f64,
    /// Part of `total`.
    pub shipping: f64,
    /// Day (YYYY-MM-DD), empty when it is over but still online.
    pub valid_until: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Tracking {
    pub carrier: String,
    pub number: String,
}

/// An order as its customer sees it: where it stands, nothing of the notes, files or costs.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct CustomerView {
    /// Empty when the order is closed.
    pub steps: Vec<CustomerStep>,
    pub quote: Option<OpenQuote>,
    pub tracking: Option<Tracking>,
    /// Why it does not go on: expired, declined or cancelled, else empty.
    pub closed: &'static str,
}

pub fn customer_view(db: &Db, o: &Order) -> DbResult<CustomerView> {
    let f = Facts::load(db, o)?;
    let date = |ts: &str| day(ts).map(|d| d.to_string()).unwrap_or_default();
    let until = |sent: &str| crate::quotes::period(db, sent, f.listing.as_ref()).map(|(_, until)| until);
    if o.status == "storniert" {
        let over = f.mail("angebot").and_then(|m| until(&m.created)).is_some_and(|d| d < today());
        let closed = match f.mail("absage") {
            Some(_) => "declined",
            None if over && !f.sold() => "expired",
            None => "cancelled",
        };
        return Ok(CustomerView { closed, ..Default::default() });
    }
    let all = f.steps()?;
    let done = |key: &str| all.iter().any(|s| s.key == key && s.state == State::Done);
    let mut steps: Vec<CustomerStep> = Vec::new();
    if !f.market() {
        steps.push(CustomerStep { key: "request", state: "done", date: date(&o.created), note: "" });
    }
    let question = f.mail("rueckfrage").filter(|_| all.iter().any(|s| s.key == "antwort" && s.state != State::Done));
    for (name, key) in [("angebot", "quote"), ("kauf", "purchase"), ("drucken", "print"), ("versand", "shipping")] {
        let Some(s) = all.iter().find(|s| s.key == name) else { continue };
        let pickup = key == "shipping" && !f.parcel();
        let mut step = CustomerStep { key, state: "open", date: String::new(), note: if pickup { "pickup" } else { "" } };
        // the invoice waits for its money
        let unpaid = key == "purchase" && f.money().is_some_and(|(m, later)| m.state != State::Done && !later);
        if s.state == State::Done && !unpaid {
            (step.state, step.date) = ("done", date(&s.at));
            // agreed without a quote, or without buying on eBay
            if !f.sold() && (key == "purchase" || key == "quote" && f.mail("angebot").is_none()) {
                step.note = "direct";
            }
        } else if steps.iter().all(|s| s.state == "done") {
            step.state = "current";
            match (key, question) {
                ("quote", Some(m)) => (step.note, step.date) = ("question", date(&m.created)),
                ("purchase", _) if f.sold() => step.note = "payment",
                ("purchase", _) if unpaid => step.note = "transfer",
                ("shipping", _) if pickup && done("packen") => step.note = "ready",
                ("print", _) if s.state == State::Running => step.note = "printing",
                _ => {}
            }
        }
        steps.push(step);
    }
    let quote = f.listing.as_ref().filter(|l| l.status == "aktiv" && !f.sold()).map(|l| {
        let shipping = f.shipping();
        let valid = f.quoted().and_then(until).filter(|d| *d >= today());
        OpenQuote { total: crate::orders::round2(l.price + shipping), shipping, valid_until: valid.map(|d| d.to_string()).unwrap_or_default() }
    });
    let tracking = f.tracking().map(|(carrier, number)| Tracking { carrier: carrier.into(), number: number.into() });
    Ok(CustomerView { steps, quote, tracking, closed: "" })
}

/// Steps that can be ticked off by hand. Two are no steps: "nachdruck" starts the printing again,
/// with "spaeter" the work goes on before the invoice is paid.
const TICKS: &[&str] =
    &["pruefen", "antwort", "slicen", "angebot", "kauf", "holen", "drucken", "nachdruck", "packen", "label", "versand", "rechnung", "zahlung", "spaeter", "bestand"];

/// What the mails to the customer of an order are about.
pub(crate) struct News {
    /// Kind of the mail that fits where the order is now, None if there is nothing to tell.
    pub kind: Option<&'static str>,
    /// What is still to be done for it: "drucken", "packen" or empty.
    pub next: &'static str,
    /// Goes out as a parcel, else the customer picks it up.
    pub parcel: bool,
    /// Carrier and number of the parcel.
    pub tracking: Option<(String, String)>,
    /// Address the mail goes to, may be empty.
    pub to: String,
    /// It goes to the one who asked and may look at the request in the shop.
    pub asked: bool,
    /// Bought on eBay or Etsy, not paid to the owner.
    pub sold: bool,
    pub paid: bool,
    pub invoice: Option<Invoice>,
    /// See [`Db::order_invoice_mail`].
    pub invoice_mail: String,
}

/// The customer took the order without eBay: it costs no fees.
pub(crate) fn sold_direct(db: &Db, order_id: i64) -> bool {
    db.ticks(order_id).is_ok_and(|t| t.contains_key("kauf")) || db.order_invoice(order_id).ok().flatten().is_some_and(|i| !i.payment.is_empty())
}

/// How far an order is for its customer. Purchases of articles on eBay and Etsy have no news
/// here, the marketplace tells its buyers itself.
pub(crate) fn news(db: &Db, o: &Order) -> DbResult<News> {
    let f = Facts::load(db, o)?;
    let steps = f.steps()?;
    let state = |key: &str| steps.iter().find(|s| s.key == key).map(|s| s.state);
    let done = |key: &str| state(key) == Some(State::Done);
    let parcel = f.parcel();
    let next = match state("drucken") {
        Some(State::Open | State::Problem) => "drucken",
        _ if !done("packen") => "packen",
        _ => "",
    };
    // everybody can buy the listing: the mails are for the one who did
    let other = f.ebay.as_ref().is_some_and(|e| e.asked_by_other(&o.customer_name).is_some());
    let to = if other { f.invoice.as_ref().map(|i| i.customer_email.clone()).unwrap_or_default() } else { o.customer_email.clone() };
    // a print before anybody bought it is nobody's business
    let agreed = steps.iter().filter(|s| matches!(s.key, "angebot" | "kauf")).all(|s| s.state == State::Done);
    let paid = f.paid() || !f.sold() && f.invoice.as_ref().is_some_and(|i| i.status == "bezahlt");
    // a parcel that left days ago is no news any more
    let left = f.tick("versand").or(f.ebay.as_ref().filter(|e| e.fulfillment == "FULFILLED").map(|e| e.shipped.as_str()));
    let on_its_way = left.is_some_and(|at| days_since(at) <= crate::invoice_mail::MAX_AGE_DAYS);
    let printing = state("drucken") == Some(State::Running) || f.prints().any(|p| p.status == "finished");
    let kind = if f.market() || o.status == "storniert" || !agreed {
        None
    } else if done("versand") {
        (parcel && on_its_way).then_some("versendet")
    } else if !parcel && done("packen") {
        Some("abholbereit")
    } else if done("drucken") && !f.all_shelved() {
        Some("druck_fertig")
    } else if state("drucken").is_some() && printing {
        Some("druck_start")
    } else {
        paid.then_some("bezahlt")
    };
    let tracking = f.tracking().map(|(carrier, number)| (carrier.to_string(), number.to_string()));
    Ok(News {
        kind,
        next,
        parcel,
        tracking,
        to: to.trim().to_string(),
        asked: !other && o.source == "shop",
        sold: f.sold(),
        paid,
        invoice: f.invoice.clone(),
        invoice_mail: f.invoice_mail.clone(),
    })
}

/// Ticks a step off (or takes the tick away) and moves the status of the order along.
pub fn tick(db: &Db, order_id: i64, step: &str, done: bool) -> DbResult<()> {
    set_step(db, order_id, step, done)?;
    if step == "drucken" && done {
        take_costs(db, order_id, false);
    }
    crate::customer_mails::update(db, order_id, When::Soon);
    Ok(())
}

fn set_step(db: &Db, order_id: i64, step: &str, done: bool) -> DbResult<()> {
    db.atomic(|| {
        let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
        if !TICKS.contains(&step) {
            return Err("Unbekannter Schritt".into());
        }
        if step == "nachdruck" && done {
            return reprint(db, order_id, None).map(|_| ());
        }
        if step == "zahlung" {
            let inv = db.order_invoice(order_id)?.ok_or("Der Auftrag hat noch keine Rechnung")?;
            return db.set_invoice_status(inv.id, if done { "bezahlt" } else { "offen" }, None);
        }
        db.set_tick(order_id, step, done)?;
        let status = o.status.as_str();
        let next = match (step, done) {
            // the listing went out with the request already
            ("pruefen", true) if status == "anfrage" && db.ebay_listing(order_id).is_some_and(|l| l.status == "aktiv") => "angebot",
            ("angebot" | "kauf", true) if matches!(status, "anfrage" | "angebot") => "offen",
            ("holen" | "drucken", true) if status == "offen" => "in_arbeit",
            ("packen", true) if matches!(status, "offen" | "in_arbeit") => "fertig",
            ("packen", false) if status == "fertig" => "in_arbeit",
            ("versand", true) if matches!(status, "offen" | "in_arbeit" | "fertig") => {
                if db.order_invoice(order_id)?.is_some() {
                    "abgerechnet"
                } else {
                    "fertig"
                }
            }
            ("versand", false) if status == "abgerechnet" => "fertig",
            _ => status,
        };
        if next != status {
            db.set_order_status(order_id, next)?;
        }
        if step == "holen" && !done {
            put_back(db, order_id)
        } else {
            take_from_stock(db, order_id)
        }
    })
}

/// The articles of an order from the shelf, how many of each.
fn from_shelf(f: &Facts) -> Vec<(Ware, i64)> {
    let mut list: Vec<(Ware, i64)> = Vec::new();
    for i in f.shelved() {
        let Some(p) = i.product_id else { continue };
        match list.iter_mut().find(|x| x.0 == (p, i.variant_id)) {
            Some(x) => x.1 += i.count() as i64,
            None => list.push(((p, i.variant_id), i.count() as i64)),
        }
    }
    list
}

/// Articles leave the stock when they were fetched from the shelf. Those bought on eBay or Etsy
/// did so with the purchase.
pub fn take_from_stock(db: &Db, order_id: i64) -> DbResult<()> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let f = Facts::load(db, &o)?;
    let fetched = f.tick("holen").is_some() || f.shipped().is_some() || o.status == "fertig";
    if f.market() || o.status == "storniert" || !fetched {
        return Ok(());
    }
    for ((product, variant), n) in from_shelf(&f) {
        let missing = n - db.taken_for(order_id, product, variant)?;
        if missing > 0 {
            db.book_pieces((product, variant), -missing, &Move { order_id: Some(order_id), ..Move::new("auftrag") })?;
            crate::ebay_products::STOCK_CHANGED.notify_one();
        }
    }
    Ok(())
}

/// The articles were not fetched after all.
fn put_back(db: &Db, order_id: i64) -> DbResult<()> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let f = Facts::load(db, &o)?;
    if f.market() {
        return Ok(());
    }
    for ((product, variant), _) in from_shelf(&f) {
        let taken = db.taken_for(order_id, product, variant)?;
        if taken > 0 {
            db.book_pieces((product, variant), taken, &Move { order_id: Some(order_id), ..Move::new("auftrag") })?;
            crate::ebay_products::STOCK_CHANGED.notify_one();
        }
    }
    Ok(())
}

/// Prints the goods of an order (again): only one position, or everything. Returns how many pieces
/// Layra still counts of the articles that were not on the shelf.
pub fn reprint(db: &Db, order_id: i64, item: Option<i64>) -> DbResult<i64> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let f = Facts::load(db, &o)?;
    let missing = f.tick("holen").is_none();
    let mut stock = 0;
    for i in f.shelved().filter(|i| item.is_none_or(|x| x == i.id)) {
        db.set_to_print(i.id, true)?;
        if let Some(p) = i.product_id.filter(|_| missing) {
            stock += match i.variant_id {
                Some(v) => db.variant(v)?.map_or(0, |v| v.stock),
                None => db.products()?.iter().find(|x| x.id == p).map_or(0, |x| x.stock),
            };
        }
    }
    db.set_tick(order_id, "nachdruck", true)?;
    for s in ["drucken", "packen"] {
        db.set_tick(order_id, s, false)?;
    }
    if matches!(o.status.as_str(), "offen" | "fertig") {
        db.set_order_status(order_id, "in_arbeit")?;
    }
    Ok(stock)
}

/// Puts the articles of a cancelled or refunded order back on stock. Returns the articles.
pub fn back_on_stock(db: &Db, order_id: i64) -> DbResult<Vec<i64>> {
    db.atomic(|| {
        let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
        let f = Facts::load(db, &o)?;
        if f.back_to_stock()?.is_none_or(|s| s.state == State::Done) {
            return Err("Die Ware ist schon zurückgebucht".into());
        }
        db.set_tick(order_id, "bestand", true)?;
        let mut articles = Vec::new();
        for i in f.returnable()? {
            let Some(p) = i.product_id else { continue };
            db.book_pieces((p, i.variant_id), i.count() as i64, &Move { order_id: Some(order_id), ..Move::new("retoure") })?;
            if !articles.contains(&p) {
                articles.push(p);
            }
        }
        Ok(articles)
    })
}

/// Takes up a cancelled order again where it stood: the customer buys after all, or a purchase
/// was cancelled so that it can be done again with another address.
pub fn reopen(db: &Db, order_id: i64) -> DbResult<()> {
    db.atomic(|| {
        let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
        if o.status != "storniert" || Facts::load(db, &o)?.market() {
            return Err("Wieder aufnehmen geht nur bei einem stornierten Auftrag, der nicht als Bestellung von eBay oder Etsy kam".into());
        }
        take_up(db, order_id)?;
        db.set_order_status(order_id, "offen")
    })
}

/// Opens the steps that have to be done again when a cancelled order goes on.
pub fn take_up(db: &Db, order_id: i64) -> DbResult<()> {
    db.atomic(|| {
        let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
        let f = Facts::load(db, &o)?;
        if f.market() {
            return Ok(());
        }
        // articles that went back on stock have to be fetched again
        for ((product, variant), n) in from_shelf(&f) {
            if db.taken_for(order_id, product, variant)? < n {
                db.set_tick(order_id, "holen", false)?;
                db.set_tick(order_id, "packen", false)?;
            }
        }
        db.set_tick(order_id, "bestand", false)?;
        // the next purchase needs its own quote and label
        if f.ebay.as_ref().is_some_and(|e| e.cancelled) {
            for step in ["angebot", "kauf", "label", "versand"] {
                db.set_tick(order_id, step, false)?;
            }
            db.drop_purchase(order_id)?;
            db.forget_customer_mails(order_id)?;
        }
        Ok(())
    })
}

/// The articles an order needs printed (with their number) and its finished prints.
pub(crate) struct Printed {
    pub needed: Vec<(Ware, i64)>,
    pub prints: Vec<OrderPrint>,
}

pub(crate) fn printed_for(db: &Db, order_id: i64) -> DbResult<Printed> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let f = Facts::load(db, &o)?;
    let needed = f.items.iter().filter(|i| i.to_print).filter_map(|i| Some(((i.product_id?, i.variant_id), i.count() as i64))).collect();
    let prints = f.prints().filter(|p| p.status == "finished" && !p.position).cloned().collect();
    Ok(Printed { needed, prints })
}

/// Pieces came on stock: orders that wait for a print of the article get theirs from the shelf,
/// the most urgent one first. Returns these orders.
pub(crate) fn serve_waiting(db: &Db, product_id: i64, variant_id: Option<i64>) -> DbResult<Vec<i64>> {
    let mut served = Vec::new();
    let mut waiting = Vec::new();
    let mut orders = db.open_orders()?;
    orders.retain(|o| matches!(o.status.as_str(), "offen" | "in_arbeit"));
    db.each_order(&orders, |o| {
        let f = Facts::load(db, o)?;
        let open: Vec<(i64, i64)> = f
            .items
            .iter()
            .filter(|i| i.to_print && i.product_id == Some(product_id) && i.variant_id == variant_id)
            .map(|i| (i.id, i.count() as i64))
            .collect();
        // has its own print, or is not paid yet
        let own = f.prints().any(|p| matches!(p.status.as_str(), "finished" | "running"));
        if !open.is_empty() && !own && (!f.sold() || f.paid()) && f.tick("drucken").is_none() {
            waiting.push((f.due("drucken").unwrap_or(NaiveDate::MAX), o.created.clone(), o.id, open));
        }
        Ok(())
    })?;
    waiting.sort();
    db.atomic(|| {
        for (_, _, order, items) in waiting {
            for (item, n) in items {
                let stock = match variant_id {
                    Some(v) => db.variant(v)?.map_or(0, |v| v.stock),
                    None => db.product(product_id)?.map_or(0, |p| p.stock),
                };
                if stock < n {
                    continue;
                }
                db.set_to_print(item, false)?;
                db.set_tick(order, "nachdruck", false)?;
                db.book_pieces((product_id, variant_id), -n, &Move { order_id: Some(order), ..Move::new("auftrag") })?;
                tracing::info!("Auftrag {}: {n} Stück von Artikel {product_id} aus dem Lager", crate::orders::order_number(order));
                served.push(order);
            }
        }
        Ok(served)
    })
}

/// Links several prints to one order at once, all or none. Everything that follows from it (stock,
/// real cost, mails) happens after the last one, so it never sees only a part of them.
pub fn link_prints(db: &Db, job_ids: &[i64], order_id: i64) -> DbResult<()> {
    db.atomic(|| {
        let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
        free_prints(db, job_ids)?;
        for id in job_ids {
            db.set_job_order(*id, Some(o.id))?;
        }
        for id in job_ids {
            crate::article_prints::rebook(db, *id)?;
        }
        if o.status == "offen" {
            db.set_order_status(o.id, "in_arbeit")?;
        }
        if let Some(last) = job_ids.last() {
            print_ended(db, *last);
        }
        crate::customer_mails::update(db, o.id, When::Soon);
        Ok(())
    })
}

/// The prints, if all of them can still go into an order.
pub fn free_prints(db: &Db, job_ids: &[i64]) -> DbResult<Vec<crate::db::Job>> {
    let mut jobs = Vec::new();
    for (n, id) in job_ids.iter().enumerate() {
        let job = db.job(*id)?.ok_or("Druck nicht gefunden")?;
        if job.private {
            return Err(PRIVATE.into());
        }
        if let Some(o) = db.job_order(*id)? {
            return Err(format!("Der Druck „{}“ ist schon in Auftrag {}", file_label(&job.filename), crate::orders::order_number(o)));
        }
        if job_ids[..n].contains(id) {
            return Err("Ein Druck ist doppelt ausgewählt".into());
        }
        jobs.push(job);
    }
    if jobs.is_empty() {
        return Err("Kein Druck ausgewählt".into());
    }
    Ok(jobs)
}

/// The prints whose real cost is in the positions of the order, failed ones included (see
/// `take_costs`).
pub fn prints_in_cost(db: &Db, order_id: i64) -> DbResult<Vec<i64>> {
    let Some(o) = db.order(order_id)? else { return Ok(Vec::new()) };
    let f = Facts::load(db, &o)?;
    // before 2.107.0 only orders with one part had them, without the mark
    let taken = f.tick(IN_COST).is_some() || print_items(&f.items).len() == 1;
    if !taken || f.print()?.state != State::Done {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for p in f.prints.iter().filter(|p| !p.position) {
        if f.part_of(p)? != Part::Article {
            out.push(p.job_id);
        }
    }
    Ok(out)
}

/// The owner says which part a print is for: a position, 0 = several together, None = by its name.
pub fn choose_part(db: &Db, job_id: i64, item_id: Option<i64>) -> DbResult<()> {
    let order = db.job_order(job_id)?.ok_or("Der Druck gehört zu keinem Auftrag")?;
    if let Some(id) = item_id.filter(|i| *i != 0) {
        if !print_items(&db.items(order)?).iter().any(|i| i.id == id) {
            return Err("Position nicht gefunden".into());
        }
    }
    db.set_print_part(job_id, item_id)?;
    take_costs(db, order, true);
    crate::customer_mails::update(db, order, When::Soon);
    Ok(())
}

/// Links a print to an order by hand (or takes the link away).
pub fn link_print(db: &Db, job_id: i64, order_id: Option<i64>) -> DbResult<()> {
    let before = db.job_order(job_id)?;
    db.set_job_order(job_id, order_id)?;
    crate::article_prints::rebook(db, job_id)?;
    if let Some(o) = before.filter(|b| Some(*b) != order_id) {
        take_costs(db, o, true);
        crate::customer_mails::update(db, o, When::Soon);
    }
    let Some(o) = order_id.and_then(|o| db.order(o).ok().flatten()) else { return Ok(()) };
    if o.status == "offen" {
        db.set_order_status(o.id, "in_arbeit")?;
    }
    print_ended(db, job_id);
    crate::customer_mails::update(db, o.id, When::Soon);
    Ok(())
}

/// Button for steps that take nothing but a tick.
fn quick_tick(s: &Step) -> &'static str {
    match s.key {
        "zahlung" if s.state != State::Done => "Geld ist da",
        _ if s.state != State::Open || !s.manual => "",
        "holen" => "Geholt",
        "packen" if s.title.ends_with("bereitlegen") => "Liegt bereit",
        "packen" => "Verpackt",
        "versand" if s.title == "Übergeben" => "Übergeben",
        "versand" => "Abgegeben",
        _ => "",
    }
}

/// Everything that is not finished, what the owner has to do first.
pub fn todo(db: &Db) -> DbResult<Vec<Todo>> {
    let cutoff = (chrono::Utc::now() - Duration::days(30)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    // of the closed orders only some: parcel not handed over yet, cancelled, paid back, not paid
    let recent = db
        .c()
        .query_all(
            "SELECT order_id FROM ebay_orders WHERE updated >= ?1 UNION SELECT order_id FROM stock_moves WHERE order_id IS NOT NULL AND ts >= ?1
             UNION SELECT order_id FROM invoices WHERE order_id IS NOT NULL AND status = 'offen'",
            params![cutoff],
        )
        .map_err(err)?;
    let recent: Vec<i64> = recent.iter().filter_map(|r| r.get(0).ok()).collect();
    let answers = db.unread_answers()?;
    let mut orders = db.orders()?;
    orders.retain(|o| !matches!(o.status.as_str(), "abgerechnet" | "storniert") || recent.contains(&o.id) || answers.iter().any(|m| m.order_id == Some(o.id)));
    let of_orders = db.each_order(&orders, |o| {
        let f = flow(db, o)?;
        let step = f.steps.iter().find(|s| s.key == f.current);
        let answer = answers.iter().find(|m| m.order_id == Some(o.id)).map(answer_step);
        // what went wrong stays in front
        let (step, answer) = match (step, answer) {
            (Some(s), Some(a)) if s.state == State::Problem => (Some(s.clone()), Some(format!("{}: {}", a.title, a.hint.trim_end_matches('.')))),
            (_, Some(a)) => (Some(a), None),
            (s, None) => (s.cloned(), None),
        };
        let Some(s) = &step else { return Ok(None) };
        let unsent = f.mail.as_ref().filter(|m| m.status == "fehler").map(|m| format!("Die E-Mail „{}“ ging nicht an den Kunden raus.", m.title));
        let days = f.due.as_deref().and_then(day).map(|d| (d - today()).num_days());
        let wish = matches!(s.key, "holen" | "drucken") && !crate::article_requests::wishes(db, o)?.is_empty();
        let wish = wish.then(|| "Vielleicht in einer Wunschfarbe, sieh im Auftrag nach".to_string());
        Ok(Some(Todo {
            order_id: o.id,
            number: crate::orders::order_number(o.id),
            name: o.title.clone(),
            customer: o.customer_name.clone(),
            source: o.source.clone(),
            key: s.key,
            title: s.title,
            hint: s.hint.clone(),
            // while the owner can still do something about it
            warn: f.warn.clone().filter(|_| !matches!(s.key, "antwort" | "kauf" | "mail")).or(unsent).or(answer).or(wish),
            state: s.state,
            due: f.due.clone(),
            days,
            tick: quick_tick(s),
            ..Default::default()
        }))
    })?;
    let mut list: Vec<Todo> = of_orders.into_iter().flatten().collect();
    list.extend(crate::article_requests::todo(db)?);
    list.extend(article_todo(db)?);
    list.extend(packaging_todo(db)?);
    list.extend(heater_todo(db)?);
    let rank = |s: State| match s {
        State::Problem | State::Open => 0,
        State::Running => 1,
        _ => 2,
    };
    // what went wrong is as urgent as what is due today
    let days = |t: &Todo| t.days.unwrap_or(i64::MAX).min(if t.state == State::Problem { 0 } else { i64::MAX });
    list.sort_by_key(|t| (rank(t.state), days(t), t.order_id == 0, t.order_id));
    Ok(list)
}

/// A mail of the customer that nobody has looked at yet.
fn answer_step(m: &crate::inbox::InboxMail) -> Step {
    let text = m.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = text.chars().take(160).collect();
    let lost = m.kind == "fehler";
    Step {
        key: "mail",
        title: if lost { "E-Mail kam nicht an" } else { "Kunde hat geschrieben" },
        state: if lost { State::Problem } else { State::Open },
        hint: if lost { "Prüf die Adresse des Kunden.".into() } else if short.len() < text.len() { format!("„{} …“", short.trim_end()) } else { format!("„{short}“") },
        at: String::new(),
        ticked: false,
        manual: false,
    }
}

/// What waits for the owner about articles: prints to sort, stock to fill up, errors of eBay.
fn article_todo(db: &Db) -> DbResult<Vec<Todo>> {
    let mut list = Vec::new();
    for u in crate::article_prints::unsorted(db)? {
        let file = file_label(&u.job.filename);
        list.push(Todo {
            product_id: Some(u.article.id),
            job_id: Some(u.job.id),
            name: u.article.name.clone(),
            key: "einlagern",
            title: "Druck einlagern",
            hint: if u.good {
                format!("Welche Variante ist der Druck „{file}“?")
            } else {
                format!("Der Druck „{file}“ ist zu Ende, aber Layra weiß nicht, ob er gelungen ist.")
            },
            ..Default::default()
        });
    }
    let printing = crate::article_prints::printing(db)?;
    let spools = db.spools(false)?;
    let products = db.products()?;
    let kept: Vec<&Product> = products.iter().filter(|p| !p.archived && p.min_stock > 0).collect();
    let ids: Vec<i64> = kept.iter().map(|p| p.id).collect();
    let stock = db.many(&[(Of::Product, &ids)], || ids.iter().map(|p| Ok((db.singles(*p)?, db.product_calc(*p)?))).collect::<DbResult<Vec<_>>>())?;
    for (p, (variants, calc)) in kept.into_iter().zip(stock) {
        let low: Vec<String> = if variants.is_empty() {
            (p.stock < p.min_stock).then(|| format!("{} auf Lager", p.stock)).into_iter().collect()
        } else {
            variants.iter().filter(|v| v.stock < p.min_stock).map(|v| format!("{}: {}", v.name(), v.stock)).collect()
        };
        if low.is_empty() {
            continue;
        }
        let mut hint = format!("{}, mindestens {} {} da sein.", low.join(", "), p.min_stock, if p.min_stock == 1 { "soll" } else { "sollen" });
        // variants with a model of their own are prints of their own
        let short: Vec<_> = variants.iter().filter(|v| v.stock < p.min_stock).collect();
        let shared = variants.is_empty() || short.iter().any(|v| v.model_id.is_none());
        let calcs: Vec<ItemCalc> = calc.into_iter().filter(|_| shared).chain(short.iter().filter_map(|v| v.calc.clone())).collect();
        let mut files: Vec<&str> = calcs.iter().flat_map(|c| &c.files).map(String::as_str).collect();
        files.dedup();
        if !files.is_empty() {
            let label = if files.len() > 1 { "Druckdateien" } else { "Druckdatei" };
            hint += &format!(" {label}: {}", files.join(", "));
        }
        list.push(Todo {
            product_id: Some(p.id),
            name: p.name.clone(),
            key: "nachdrucken",
            title: "Nachdrucken",
            hint,
            warn: crate::slicer::shortage(&calcs, &spools),
            state: if printing.contains(&p.id) { State::Running } else { State::Open },
            ..Default::default()
        });
    }
    let names: HashMap<i64, String> = products.into_iter().map(|p| (p.id, p.name)).collect();
    for e in db.ebay_products()?.into_iter().filter(|e| e.enabled && !e.error.is_empty()) {
        let Some(name) = names.get(&e.product_id) else { continue };
        list.push(Todo {
            product_id: Some(e.product_id),
            name: name.clone(),
            source: "ebay".into(),
            key: "ebay",
            title: "eBay-Angebot prüfen",
            hint: e.error,
            state: State::Problem,
            ..Default::default()
        });
    }
    Ok(list)
}

/// Packaging material that has to be bought.
fn packaging_todo(db: &Db) -> DbResult<Vec<Todo>> {
    let amount = |v: f64| crate::mail::number(v, 2).trim_end_matches('0').trim_end_matches(',').to_string();
    let low = db.packaging()?.into_iter().filter(|m| m.low);
    Ok(low
        .map(|m| Todo {
            packaging_id: Some(m.id),
            key: "nachkaufen",
            title: "Nachkaufen",
            hint: format!("Noch {} {} da, mindestens {} sollen es sein.", amount(m.stock), m.unit, amount(m.min_stock)),
            name: m.name,
            ..Default::default()
        })
        .collect())
}

/// The power of the chamber heater is missing, so prices of ABS and ASA are too low.
fn heater_todo(db: &Db) -> DbResult<Option<Todo>> {
    let materials = crate::power_stats::heater_gaps(db)?.join(", ");
    Ok((!materials.is_empty()).then(|| Todo {
        key: "heizung",
        title: "Nennleistung der Bauraumheizung eintragen",
        hint: "Bis dahin fehlt ihr Strom im Preis, auch im Shop. Einstellungen → Drucker, Spalte Bauraumheizung (W).".into(),
        name: materials.clone(),
        material: Some(materials),
        ..Default::default()
    }))
}

// ---------- prints ----------

/// "/sd/Halter V2_PLA_2h3m.gcode" → ["halter", "v2", "pla", "2h3m"]
pub(crate) fn words(name: &str) -> Vec<String> {
    crate::library::stem(name).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Whether a print is of this file: the slicer adds material, time and the like to the name.
pub(crate) fn same_file(print: &[String], file: &str) -> bool {
    let f = words(file);
    let long_enough = f.iter().map(|w| w.chars().count()).sum::<usize>() >= 3;
    !f.is_empty() && (print == f.as_slice() || (long_enough && print.starts_with(&f)))
}

/// Short mark of an order for file names: "A48213" for A-20261225-48213, "A12" for A-12.
pub fn file_tag(order_id: i64) -> String {
    format!("A{}", order_id % 100_000)
}

/// Whether the name of a print starts with the mark of the order.
fn has_tag(print: &[String], order_id: i64) -> bool {
    print.first().is_some_and(|w| *w == file_tag(order_id).to_lowercase())
}

/// Name under which a 3D file of the order is handed out: with the mark in front, so the slicer
/// keeps it in the name of the print. Other files keep their name.
pub fn tagged_name(order_id: i64, name: &str) -> String {
    if !(crate::preview::is_model(name) || crate::slicer::may_be_sliced(name)) || has_tag(&words(name), order_id) {
        return name.to_string();
    }
    format!("{}_{name}", file_tag(order_id))
}

/// Readable name of the part in a print file: "A48213_Halter_V2_PLA_1h9m.gcode" → "Halter V2".
/// The slicer adds material, layer height and time, the mark of the order comes from Layra.
pub fn part_name(filename: &str) -> String {
    let base = crate::web::print_name(filename);
    if !crate::slicer::may_be_sliced(filename) {
        return base;
    }
    let digits = |w: &str| w.chars().next().is_some_and(|c| c.is_ascii_digit());
    // "1h9m", "45m", "1d2h", "0.2mm"
    let from_slicer = |w: &str| {
        let w = w.to_lowercase();
        let time = digits(&w) && w.chars().all(|c| c.is_ascii_digit() || matches!(c, 'd' | 'h' | 'm' | 's')) && w.ends_with(['d', 'h', 'm', 's']);
        let layer = digits(&w) && w.strip_suffix("mm").is_some_and(|n| n.contains('.') && n.parse::<f64>().is_ok());
        time || layer || matches!(w.as_str(), "pla" | "pla+" | "petg" | "pctg" | "abs" | "asa" | "tpu" | "pc" | "pa" | "pva" | "pla cf" | "petg cf" | "cf")
    };
    let mut list: Vec<&str> = base.split_whitespace().collect();
    let tag = |w: &str| w.strip_prefix(['A', 'a']).is_some_and(|n| n.len() >= 5 && n.chars().all(|c| c.is_ascii_digit()));
    if list.len() > 1 && tag(list[0]) {
        list.remove(0);
    }
    while list.len() > 1 && from_slicer(list[list.len() - 1]) {
        list.pop();
    }
    list.join(" ")
}

/// Finds the order a print is for: by the mark in the file name, a file of the order or the
/// model of an ordered article that has to be printed. None if it is not clear.
fn order_for_print(db: &Db, job_id: i64, filename: &str) -> DbResult<Option<i64>> {
    let print = words(filename);
    if print.is_empty() {
        return Ok(None);
    }
    let model = db.job_model(job_id)?;
    let articles = crate::article_prints::articles_of(db, model, filename, false)?;
    struct Hit {
        order: i64,
        tagged: bool,
        /// Still needs this print and is bought already.
        rank: (bool, bool),
        article: bool,
        /// The most urgent one first: day it is due, then the older order.
        due: (String, String),
    }
    let mut hits: Vec<Hit> = Vec::new();
    for o in db.open_orders()?.into_iter().filter(|o| o.status != "fertig") {
        let tagged = has_tag(&print, o.id);
        let file = || -> DbResult<bool> { Ok(db.files(o.id)?.iter().any(|f| same_file(&print, &f.name))) };
        let article = db.items(o.id)?.iter().filter(|i| i.to_print).filter_map(|i| i.product_id).any(|p| articles.contains(&p));
        if !tagged && !article && !file()? {
            continue;
        }
        let f = flow(db, &o)?;
        let open = f.steps.iter().any(|s| s.key == "drucken" && !matches!(s.state, State::Done | State::Running));
        hits.push(Hit { order: o.id, tagged, rank: (open, matches!(o.status.as_str(), "offen" | "in_arbeit")), article: article && !tagged, due: (f.due.unwrap_or("9".into()), o.created) });
    }
    // two orders may have the same mark: the one that still needs a print, then the newer one
    if let Some(h) = hits.iter().rev().filter(|h| h.tagged).max_by_key(|h| h.rank) {
        return Ok(Some(h.order));
    }
    let Some(best) = hits.iter().map(|h| h.rank).max() else { return Ok(None) };
    hits.retain(|h| h.rank == best);
    if hits.iter().all(|h| h.article) {
        // the same article for several buyers
        return Ok(hits.iter().filter(|h| h.rank.0).min_by_key(|h| &h.due).map(|h| h.order));
    }
    Ok(if hits.len() == 1 { Some(hits[0].order) } else { None })
}

/// A print of an order ended: its real cost goes into the order.
pub fn print_ended(db: &Db, job_id: i64) {
    let Ok(Some(order)) = db.job_order(job_id) else { return };
    take_costs(db, order, false);
    crate::customer_mails::update(db, order, When::Daytime);
}

/// Once everything is printed, the real cost of the prints (also of those that failed) replaces
/// the estimate of the parts they are for. Working time and extras stay as calculated. The price
/// stays as it is, the customer knows it.
/// `moved`: a print went to another part or order, so one without a print gets its estimate back.
fn take_costs(db: &Db, order_id: i64, moved: bool) {
    let take = || -> DbResult<f64> {
        let Some(order) = db.order(order_id)? else { return Ok(0.0) };
        let f = Facts::load(db, &order)?;
        let items = print_items(&f.items);
        let done = f.print()?.state == State::Done;
        if items.is_empty() || !(done || moved) {
            return Ok(0.0);
        }
        let calcs: Vec<Option<ItemCalc>> = items.iter().map(|i| db.item_calc(i.id)).collect::<DbResult<_>>()?;
        let costs = if done { real_costs(&f, &items, &calcs)? } else { vec![0.0; items.len()] };
        for ((item, calc), cost) in items.iter().zip(calcs).zip(&costs).filter(|((i, _), _)| i.quantity > 0.0) {
            let per_piece = if *cost > 0.0 {
                cost / item.quantity + calc.as_ref().map_or(0.0, |c| c.work_per_piece()) * item.pieces.max(1) as f64
            } else {
                match calc.as_ref().filter(|c| c.printed.is_some()).and_then(|c| c.result.as_ref()) {
                    Some(r) => r.cost_per_piece * item.pieces.max(1) as f64,
                    None => continue,
                }
            };
            db.set_item_cost(item.id, crate::orders::round2(per_piece))?;
            if let Some(mut c) = calc {
                c.printed = (*cost > 0.0).then(|| crate::orders::round2(*cost));
                db.set_item_calc(item.id, &c)?;
            }
        }
        let total = costs.iter().sum();
        // the failed ones are no cost of their own any more, see `prints_in_cost`
        db.set_tick(order_id, IN_COST, total > 0.0)?;
        Ok(total)
    };
    match db.atomic(take) {
        Ok(cost) if cost > 0.0 => tracing::info!("Auftrag {}: gedruckt für {cost:.2} €", crate::orders::order_number(order_id)),
        Ok(_) => {}
        Err(e) => tracing::warn!("Druckkosten von Auftrag {} nicht übernommen: {e}", crate::orders::order_number(order_id)),
    }
}

/// What the linked prints cost, for each of the parts.
fn real_costs(f: &Facts, items: &[&Item], calcs: &[Option<ItemCalc>]) -> DbResult<Vec<f64>> {
    let db = f.db;
    let settings = db.settings();
    // prints without a spool have no filament cost: use the price of the calculation
    let per_g = |list: &[Option<ItemCalc>]| {
        let (g, eur) = list.iter().flatten().flat_map(|c| &c.filaments).fold((0.0, 0.0), |a, x| (a.0 + x.grams, a.1 + x.grams * x.price_per_kg / 1000.0));
        if g > 0.0 { eur / g } else { 0.02 }
    };
    let (mut costs, mut own, mut shared) = (vec![0.0; items.len()], vec![false; items.len()], 0.0);
    for p in f.prints.iter().filter(|p| !p.position && p.status != "running") {
        let part = f.part_of(p)?;
        let Some(job) = db.job(p.job_id)?.filter(|_| part != Part::Article) else { continue };
        let at = if let Part::Item(id) = part { items.iter().position(|i| i.id == id) } else { None };
        let per_g = per_g(at.map_or(calcs, |n| &calcs[n..=n]));
        let filament: f64 = db.usages(job.id)?.iter().map(|u| if u.spool_id.is_none() && u.cost <= 0.0 { u.grams * per_g } else { u.cost }).sum();
        let cost = crate::web::cost_of(db, &job, filament, &settings).total * (1.0 - db.split_off(job.id)?);
        match at {
            Some(n) => {
                costs[n] += cost;
                own[n] |= p.status == "finished";
            }
            None => shared += cost,
        }
    }
    // several parts on one plate: those without a print of their own share it, in proportion to
    // what each was calculated with
    let all = own.iter().all(|o| *o);
    let mut weight: Vec<f64> = calcs.iter().map(|c| c.as_ref().and_then(|c| c.result.as_ref()).map_or(0.0, |r| (r.total_cost - r.labor - r.extras).max(0.0))).collect();
    if weight.iter().any(|w| *w <= 0.0) {
        weight.fill(1.0);
    }
    weight.iter_mut().zip(&own).filter(|(_, own)| **own && !all).for_each(|(w, _)| *w = 0.0);
    let sum: f64 = weight.iter().sum();
    costs.iter_mut().zip(&weight).for_each(|(c, w)| *c += shared * w / sum);
    Ok(costs)
}

/// A print started: links it to its order and sets the order to "in Arbeit".
pub fn print_started(db: &Db, job_id: i64, filename: &str) {
    let link = || -> DbResult<Option<i64>> {
        if !db.automation().link_prints || db.job_order(job_id)?.is_some() {
            return Ok(None);
        }
        let Some(order) = order_for_print(db, job_id, filename)? else { return Ok(None) };
        db.set_job_order(job_id, Some(order))?;
        if db.order(order)?.is_some_and(|o| o.status == "offen") {
            db.set_order_status(order, "in_arbeit")?;
        }
        Ok(Some(order))
    };
    match db.atomic(link) {
        Ok(Some(o)) => {
            tracing::info!("Druck #{job_id} gehört zu Auftrag {}", crate::orders::order_number(o));
            crate::customer_mails::update(db, o, When::Daytime);
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("Druck #{job_id} nicht zugeordnet: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput, ProductInput};
    use serde_json::{json, Value};

    fn state(db: &Db, id: i64) -> Flow {
        flow(db, &db.order(id).unwrap().unwrap()).unwrap()
    }

    fn step(db: &Db, id: i64, key: &str) -> Step {
        state(db, id).steps.into_iter().find(|s| s.key == key).unwrap_or_else(|| panic!("no step {key}"))
    }

    fn keys(db: &Db, id: i64) -> Vec<&'static str> {
        state(db, id).steps.iter().map(|s| s.key).collect()
    }

    /// Request from the shop with a model, ready to be looked at.
    fn request(db: &Db, name: &str) -> i64 {
        let input = OrderInput { title: format!("Anfrage: {name}"), customer_name: "Max Muster".into(), customer_email: "max@example.org".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "r1", "", "de").unwrap();
        db.add_item(id, &ItemInput { description: format!("3D-Druck: {name}\nPLA, Schwarz, Qualität Standard"), quantity: Some(1.0), unit_price: 15.0, cost: 4.0, ..Default::default() }).unwrap();
        db.add_file(id, &format!("{name}.stl"), "model/stl", b"solid").unwrap();
        id
    }

    fn purchase(id: &str, sku: &str, total: f64) -> Value {
        json!({
            "orderId": id, "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED",
            "buyer": { "username": "kaeufer42" }, "buyerCheckoutNotes": "Bitte schnell",
            "pricingSummary": { "total": { "value": format!("{total}"), "currency": "EUR" }, "deliveryCost": { "value": "5.49", "currency": "EUR" } },
            "fulfillmentStartInstructions": [{ "shippingStep": { "shipTo": { "fullName": "Max Muster", "contactAddress": { "addressLine1": "Weg 1", "city": "Berlin", "postalCode": "10115" } } } }],
            "lineItems": [{ "lineItemId": "L1", "sku": sku, "title": "Halter", "quantity": 1, "lineItemCost": { "value": format!("{}", total - 5.49), "currency": "EUR" },
                "lineItemFulfillmentInstructions": { "shipByDate": "2027-01-05T22:59:59.000Z" } }]
        })
    }

    fn finish(db: &Db, job: i64, status: &str) {
        db.update_job_progress(job, 4000.0, 3600.0, None).unwrap();
        db.add_usage(job, 0, None, 4000.0).unwrap();
        db.finish_job(job, status).unwrap();
        print_ended(db, job);
    }

    fn start(db: &Db, file: &str) -> i64 {
        let job = db.create_job("U1", file, None).unwrap();
        print_started(db, job, file);
        job
    }

    #[test]
    fn a_request_from_the_question_to_the_parcel() {
        let db = Db::open_memory();
        let id = request(&db, "Halter V2");
        assert_eq!(keys(&db, id), ["pruefen", "slicen", "angebot", "kauf", "rechnung", "drucken", "packen", "label", "versand"]);
        assert_eq!(step(&db, id, "rechnung").state, State::Waiting, "Layra writes it with the purchase");
        let f = state(&db, id);
        assert_eq!(f.current, "pruefen");
        assert_eq!(f.due, Some(add_workdays(today(), 2, "SL").to_string()));
        assert!(step(&db, id, "angebot").hint.starts_with("15,00 €, noch ohne Versand"));

        // a question: now the customer has to answer
        db.log_mail(Some(id), "rueckfrage", "max@example.org", "Frage", None);
        assert_eq!(state(&db, id).current, "antwort");
        assert_eq!((step(&db, id, "pruefen").state, step(&db, id, "antwort").state), (State::Done, State::Waiting));
        assert_eq!(todo(&db).unwrap()[0].state, State::Waiting);
        db.c().execute("UPDATE mail_log SET created = ?1", params!["2026-01-01T08:00:00Z"]).unwrap();
        assert_eq!(step(&db, id, "antwort").state, State::Open, "no answer for days");
        tick(&db, id, "antwort", true).unwrap();
        assert_eq!(state(&db, id).current, "slicen");

        // the quote went out without slicing: that step is over
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        db.set_order_status(id, "angebot").unwrap();
        let f = state(&db, id);
        assert_eq!((f.current, f.due.as_deref()), ("kauf", None));
        assert!(!keys(&db, id).contains(&"slicen"));
        assert!(step(&db, id, "kauf").hint.contains("gültig bis") && step(&db, id, "kauf").hint.contains("Layra erinnert am"));

        // bought: eBay names the day, the message of the buyer is in the note
        crate::ebay_orders::import(&db, &purchase("1-1", &format!("LAYRA-A{id}-1"), 20.49)).unwrap();
        let o = db.order(id).unwrap().unwrap();
        assert_eq!(o.status, "offen");
        assert!(o.note.contains("Nachricht des Käufers bei eBay: Bitte schnell"), "{}", o.note);
        let f = state(&db, id);
        assert_eq!((f.current, f.due.as_deref()), ("drucken", Some("2027-01-05")));
        let total: f64 = db.items(id).unwrap().iter().map(|i| i.total()).sum();
        assert!((total - 20.49).abs() < 0.001, "the shipping the buyer paid is a position now");
        assert_eq!(db.invoices().unwrap()[0].total, 20.49);
        let s = step(&db, id, "rechnung");
        assert!(s.state == State::Done && s.hint.starts_with(&db.invoices().unwrap()[0].number), "{}", s.hint);

        // the print is found by its name; it fails and is printed again
        let job = start(&db, "Halter_V2_PLA_1h2m.gcode");
        assert_eq!(db.job_order(job).unwrap(), Some(id));
        assert_eq!(db.order(id).unwrap().unwrap().status, "in_arbeit");
        assert_eq!(step(&db, id, "drucken").state, State::Running);
        finish(&db, job, "failed");
        assert_eq!(step(&db, id, "drucken").state, State::Problem);
        assert_eq!(todo(&db).unwrap()[0].key, "drucken");
        assert_eq!(db.items(id).unwrap()[0].cost, 4.0, "not done yet: the estimate stays");
        let job = start(&db, "Halter_V2_PLA_1h2m.gcode");
        finish(&db, job, "finished");
        let done = step(&db, id, "drucken");
        assert_eq!((done.state, done.hint.as_str()), (State::Done, "1,0 h, 12 g"));
        assert_ne!(db.items(id).unwrap()[0].cost, 4.0, "the real cost of both prints");
        assert_eq!(state(&db, id).current, "packen");

        tick(&db, id, "packen", true).unwrap();
        assert_eq!(db.order(id).unwrap().unwrap().status, "fertig");
        assert_eq!(state(&db, id).current, "label");
        // the label is bought on eBay: shipped for eBay, but the parcel is still here
        let mut o = purchase("1-1", &format!("LAYRA-A{id}-1"), 20.49);
        o["orderFulfillmentStatus"] = json!("FULFILLED");
        crate::ebay_orders::import(&db, &o).unwrap();
        assert_eq!(db.order(id).unwrap().unwrap().status, "abgerechnet");
        assert_eq!((state(&db, id).current, step(&db, id, "label").state), ("versand", State::Done));
        assert_eq!(todo(&db).unwrap().len(), 1);
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(state(&db, id).current, "");
        assert!(todo(&db).unwrap().is_empty());
        assert_eq!(db.order(id).unwrap().unwrap().status, "abgerechnet");
    }

    #[test]
    fn a_quote_that_ran_out_is_up_to_the_owner_unless_layra_ends_it() {
        let db = Db::open_memory();
        let id = request(&db, "Halter");
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        db.set_order_status(id, "angebot").unwrap();
        let sent = |days: i64| {
            let t = (chrono::Utc::now() - Duration::days(days)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
            db.c().execute("UPDATE mail_log SET created = ?1", params![t]).unwrap();
            step(&db, id, "kauf")
        };
        assert_eq!(sent(40).state, State::Waiting, "Layra ends it today");
        db.save_automation(&Automation { end_quotes: false, ..Default::default() }).unwrap();
        assert_eq!(sent(20).state, State::Waiting);
        let s = sent(40);
        assert!(s.state == State::Open && s.hint.contains("abgelaufen"), "{}", s.hint);
        assert_eq!(todo(&db).unwrap()[0].state, State::Open);
        // sent before Layra looked after quotes
        db.save_automation(&Automation::default()).unwrap();
        db.set_setting("quotes_since", &crate::db::now()).unwrap();
        assert_eq!(sent(40).state, State::Open);
    }

    #[test]
    fn the_customer_sees_where_the_request_stands() {
        let db = Db::open_memory();
        let id = request(&db, "Halter V2");
        let view = || customer_view(&db, &db.order(id).unwrap().unwrap()).unwrap();
        // "request- quote*question purchase" …: done "-", current "*" with its note
        let show = |v: &CustomerView| {
            v.steps.iter().map(|s| format!("{}{}{}", s.key, match s.state { "done" => "-", "current" => "*", _ => "" }, s.note)).collect::<Vec<_>>().join(" ")
        };
        let today = today().to_string();
        assert_eq!(show(&view()), "request- quote* purchase print shipping");
        assert_eq!((view().steps[0].date.as_str(), view().steps[1].date.as_str()), (today.as_str(), ""));

        db.log_mail(Some(id), "rueckfrage", "max@example.org", "Frage", None);
        assert_eq!((show(&view()).as_str(), view().steps[1].date.as_str()), ("request- quote*question purchase print shipping", today.as_str()));
        tick(&db, id, "antwort", true).unwrap();
        assert_eq!(show(&view()), "request- quote* purchase print shipping");

        // the quote is on eBay, which adds the shipping to the price
        db.add_item(id, &ItemInput { description: "Versand: DHL Päckchen M".into(), quantity: Some(1.0), unit_price: 5.49, ..Default::default() }).unwrap();
        db.save_listing(&Listing {
            order_id: id, sku: "S".into(), offer_id: "O".into(), listing_id: "777".into(), url: "https://www.ebay.de/itm/777".into(),
            price: 15.0, status: "aktiv".into(), error: String::new(), checked: now(), created: now(),
        })
        .unwrap();
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        db.set_order_status(id, "angebot").unwrap();
        let until = crate::quotes::valid_until(&db, chrono::Utc::now(), db.ebay_listing(id).as_ref()).to_string();
        assert_eq!(show(&view()), "request- quote- purchase* print shipping");
        assert_eq!(view().quote, Some(OpenQuote { total: 20.49, shipping: 5.49, valid_until: until }));

        // bought, but not paid
        let mut o = purchase("3-1", &format!("LAYRA-A{id}-1"), 20.49);
        o["orderPaymentStatus"] = json!("PENDING");
        crate::ebay_orders::import(&db, &o).unwrap();
        assert_eq!((show(&view()).as_str(), view().quote), ("request- quote- purchase*payment print shipping", None));
        o["orderPaymentStatus"] = json!("PAID");
        crate::ebay_orders::import(&db, &o).unwrap();
        assert_eq!(show(&view()), "request- quote- purchase- print* shipping");
        let job = start(&db, "Halter_V2_PLA_1h2m.gcode");
        assert_eq!(show(&view()), "request- quote- purchase- print*printing shipping");
        finish(&db, job, "finished");
        assert_eq!(show(&view()), "request- quote- purchase- print- shipping*");
        db.c().execute("UPDATE ebay_orders SET carrier = 'DHL', tracking = '00340434161094000001'", params![]).unwrap();
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(show(&view()), "request- quote- purchase- print- shipping-");
        assert_eq!(view().tracking, Some(Tracking { carrier: "DHL".into(), number: "00340434161094000001".into() }));
        let text = serde_json::to_string(&view()).unwrap();
        assert!(!text.contains("Halter") && !text.contains("Max"), "{text}");
    }

    #[test]
    fn the_customer_sees_why_a_request_ended() {
        let db = Db::open_memory();
        let closed = |id: i64| {
            let v = customer_view(&db, &db.order(id).unwrap().unwrap()).unwrap();
            assert!(v.closed.is_empty() || v.steps.is_empty() && v.quote.is_none());
            v.closed
        };
        let id = request(&db, "Halter");
        assert_eq!(closed(id), "");
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        db.set_order_status(id, "storniert").unwrap();
        assert_eq!(closed(id), "cancelled", "the quote was still valid");
        db.c().execute("UPDATE mail_log SET created = ?1", params!["2026-01-01T08:00:00Z"]).unwrap();
        assert_eq!(closed(id), "expired");
        db.log_mail(Some(id), "absage", "max@example.org", "Absage", None);
        assert_eq!(closed(id), "declined");
    }

    #[test]
    fn articles_come_from_the_shelf_and_go_back() {
        let db = Db::open_memory();
        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 14.5, stock: Some(3), location: Some("Regal 2".into()), ..Default::default() }).unwrap();
        let mut o = purchase("2-2", &format!("LAYRA-P{p}"), 19.99);
        let id = crate::ebay_orders::import(&db, &o).unwrap().unwrap();
        assert_eq!(keys(&db, id), ["kauf", "rechnung", "holen", "packen", "label", "versand"]);
        assert_eq!((state(&db, id).current, step(&db, id, "holen").hint.as_str()), ("holen", "Vase, Lagerort Regal 2"));
        let quick = || todo(&db).unwrap()[0].tick;
        assert_eq!(quick(), "Geholt");
        // broken on the way out: print a new one
        tick(&db, id, "holen", true).unwrap();
        assert_eq!(db.order(id).unwrap().unwrap().status, "in_arbeit");
        assert_eq!(quick(), "Verpackt");
        tick(&db, id, "packen", true).unwrap();
        assert_eq!(quick(), "", "the label is dropped on the order");
        tick(&db, id, "label", true).unwrap();
        assert_eq!(quick(), "", "eBay wants to know the tracking number");
        tick(&db, id, "label", false).unwrap();
        tick(&db, id, "nachdruck", true).unwrap();
        assert_eq!((state(&db, id).current, db.order(id).unwrap().unwrap().status.as_str()), ("drucken", "in_arbeit"));
        assert_eq!(keys(&db, id), ["kauf", "rechnung", "drucken", "packen", "label", "versand"]);

        // the buyer asks to cancel, then the order is cancelled: the vase goes back
        o["cancelStatus"] = json!({ "cancelState": "IN_PROGRESS" });
        crate::ebay_orders::import(&db, &o).unwrap();
        assert_eq!(state(&db, id).current, "storno");
        assert!(tick(&db, id, "storno", true).is_err(), "that is answered on eBay");
        o["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        crate::ebay_orders::import(&db, &o).unwrap();
        assert!(keys(&db, id).is_empty() && todo(&db).unwrap().is_empty(), "the broken one stays gone, a new one was not printed");
        assert_eq!(db.products().unwrap()[0].stock, 2);

        // cancelled with the vase still whole
        let mut o = purchase("2-3", &format!("LAYRA-P{p}"), 19.99);
        let id = crate::ebay_orders::import(&db, &o).unwrap().unwrap();
        assert_eq!(db.products().unwrap()[0].stock, 1);
        o["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        crate::ebay_orders::import(&db, &o).unwrap();
        assert_eq!(keys(&db, id), ["bestand"]);
        assert_eq!(back_on_stock(&db, id).unwrap(), vec![p]);
        tick(&db, id, "bestand", true).unwrap();
        assert_eq!(db.products().unwrap()[0].stock, 2);
        assert_eq!(db.stock_moves(Some(p), 1).unwrap()[0].reason, "retoure");
        assert!(back_on_stock(&db, id).is_err(), "only once");
        assert!(todo(&db).unwrap().is_empty());
    }

    #[test]
    fn articles_of_own_orders_leave_the_stock_when_fetched() {
        let db = Db::open_memory();
        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 14.5, stock: Some(3), ..Default::default() }).unwrap();
        let stock = || db.products().unwrap()[0].stock;
        let id = db.create_order(&OrderInput { title: "Für Oma".into(), ..Default::default() }).unwrap();
        db.add_product_item(id, p, 2.0, None).unwrap();
        assert_eq!(stock(), 3, "only planned");
        tick(&db, id, "holen", true).unwrap();
        tick(&db, id, "packen", true).unwrap();
        assert_eq!(stock(), 1, "once");
        tick(&db, id, "holen", false).unwrap();
        assert_eq!(stock(), 3);
        // set to finished by hand
        db.set_order_status(id, "fertig").unwrap();
        take_from_stock(&db, id).unwrap();
        take_from_stock(&db, id).unwrap();
        assert_eq!((stock(), db.stock_moves(Some(p), 1).unwrap()[0].order_id), (1, Some(id)));
        db.set_order_status(id, "storniert").unwrap();
        assert_eq!((keys(&db, id), todo(&db).unwrap()[0].order_id), (vec!["bestand"], id));
        back_on_stock(&db, id).unwrap();
        assert_eq!((stock(), todo(&db).unwrap().len()), (3, 0));
        // wanted after all: fetched again
        reopen(&db, id).unwrap();
        assert_eq!((state(&db, id).current, db.order(id).unwrap().unwrap().status.as_str(), stock()), ("holen", "offen", 3));
        assert!(reopen(&db, id).is_err());
        tick(&db, id, "rechnung", true).unwrap();
        tick(&db, id, "holen", true).unwrap();
        assert_eq!((state(&db, id).current, stock()), ("packen", 1));
        // cancelled before anything was fetched
        let id = db.create_order(&OrderInput { title: "Doch nicht".into(), ..Default::default() }).unwrap();
        db.add_product_item(id, p, 1.0, None).unwrap();
        db.set_order_status(id, "storniert").unwrap();
        assert!(keys(&db, id).is_empty());
    }

    #[test]
    fn a_cancelled_purchase_can_be_quoted_again() {
        let db = Db::open_memory();
        let id = request(&db, "Halter V2");
        let status = || (db.order(id).unwrap().unwrap().status, db.ebay_listing(id).unwrap().status);
        let is = |a: &str, b: &str| (a.to_string(), b.to_string());
        let offer = |n: i64| {
            let l = Listing {
                order_id: id, sku: format!("LAYRA-A{id}-{n}"), offer_id: "O".into(), listing_id: "777".into(), url: "https://www.ebay.de/itm/777".into(),
                price: 15.0, status: "aktiv".into(), error: String::new(), checked: now(), created: now(),
            };
            db.save_listing(&l).unwrap();
            db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
            db.set_order_status(id, "angebot").unwrap();
        };
        let buy = |nr: &str, n: i64| {
            let o = purchase(nr, &format!("LAYRA-A{id}-{n}"), 20.49);
            crate::ebay_orders::import(&db, &o).unwrap();
            o
        };
        tick(&db, id, "slicen", true).unwrap();
        offer(1);
        let mut first = buy("1-1", 1);
        db.add_ship_label(id, "falsch.pdf", b"%PDF-1").unwrap();
        assert_eq!((status(), step(&db, id, "label").state), (is("offen", "verkauft"), State::Done));

        // cancelled because of the address, then taken up again
        first["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        crate::ebay_orders::import(&db, &first).unwrap();
        assert_eq!((status(), keys(&db, id).is_empty()), (is("storniert", "beendet"), true));
        reopen(&db, id).unwrap();
        assert_eq!((state(&db, id).current, step(&db, id, "angebot").hint.as_str()), ("angebot", "Das eBay-Angebot ist beendet. Schick ein neues oder sag ab."));
        assert!(db.order_fees(id, &db.ebay_settings()).unwrap().amount > 1.0, "the cancelled purchase does not count any more");

        // the second purchase needs its own label
        offer(2);
        assert_eq!(state(&db, id).current, "kauf");
        let mut second = buy("1-2", 2);
        assert_eq!((status(), step(&db, id, "label").state), (is("offen", "verkauft"), State::Open));
        // eBay pays the first one back and ends its label: nothing changes for the second
        first["orderPaymentStatus"] = json!("FULLY_REFUNDED");
        first["orderFulfillmentStatus"] = json!("FULFILLED");
        crate::ebay_orders::import(&db, &first).unwrap();
        assert_eq!((status(), db.ebay_order_for(id).unwrap().ebay_order_id), (is("offen", "verkauft"), "1-2".to_string()));

        // cancelled as well, but eBay put the article back on sale and somebody buys it
        second["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        crate::ebay_orders::import(&db, &second).unwrap();
        assert_eq!(status(), is("storniert", "beendet"));
        buy("1-3", 2);
        assert_eq!((status(), db.ebay_order_for(id).unwrap().ebay_order_id), (is("offen", "verkauft"), "1-3".to_string()));

        // orders that came from eBay are over
        let sale = crate::ebay_orders::import(&db, &purchase("2-1", "x", 20.49)).unwrap().unwrap();
        db.set_order_status(sale, "storniert").unwrap();
        assert!(reopen(&db, sale).is_err());
    }

    #[test]
    fn only_what_is_missing_gets_printed() {
        let db = Db::open_memory();
        let vase = db.create_product(&ProductInput { name: "Vase".into(), price: 14.5, stock: Some(3), ..Default::default() }).unwrap();
        let dose = db.create_product(&ProductInput { name: "Dose".into(), price: 5.0, stock: Some(1), ..Default::default() }).unwrap();
        db.set_product_model(vase, "Vase.stl", "model/stl", b"solid", b"").unwrap();
        let id = db.create_order(&OrderInput { title: "Vase und Dose".into(), ..Default::default() }).unwrap();
        let item = db.add_product_item(id, vase, 1.0, None).unwrap();
        db.add_product_item(id, dose, 1.0, None).unwrap();
        assert_eq!(step(&db, id, "holen").hint, "Vase; Dose");
        assert_eq!(reprint(&db, id, Some(item)).unwrap(), 3, "Layra counts three, but there is none");
        assert_eq!((state(&db, id).current, step(&db, id, "holen").hint.as_str()), ("holen", "Dose"));
        assert_eq!(step(&db, id, "drucken").state, State::Open);
        // the print of the missing one finds its order
        let job = start(&db, "Vase_PLA_2h.gcode");
        assert_eq!(db.job_order(job).unwrap(), Some(id));
        db.finish_job(job, "finished").unwrap();
        tick(&db, id, "holen", true).unwrap();
        assert_eq!(state(&db, id).current, "rechnung", "it has to be ready for the parcel");
        tick(&db, id, "rechnung", true).unwrap();
        assert_eq!((state(&db, id).current, step(&db, id, "rechnung").hint.as_str()), ("packen", "Ohne Rechnung."));
    }

    #[test]
    fn parcels_from_before_the_update_are_not_asked_for() {
        let db = Db::open_memory();
        let ship = |n: &str| {
            let mut o = purchase(n, "fremd", 14.5);
            let id = crate::ebay_orders::import(&db, &o).unwrap().unwrap();
            o["orderFulfillmentStatus"] = json!("FULFILLED");
            crate::ebay_orders::import(&db, &o).unwrap();
            id
        };
        let old = ship("4-1");
        assert_ne!(state(&db, old).current, "");
        let from = since(&db).unwrap();
        assert_eq!(state(&db, old).current, "");
        let new = ship("4-2");
        assert_eq!(since(&db).unwrap(), from);
        assert_ne!(state(&db, new).current, "", "the label may just be bought");
    }

    #[test]
    fn refund_asks_for_the_stock() {
        let db = Db::open_memory();
        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 14.5, stock: Some(3), ..Default::default() }).unwrap();
        let mut o = purchase("3-3", &format!("LAYRA-P{p}"), 19.99);
        o["orderFulfillmentStatus"] = json!("FULFILLED");
        let id = crate::ebay_orders::import(&db, &o).unwrap().unwrap();
        assert_eq!(state(&db, id).current, "", "shipped before Layra saw it");
        o["orderPaymentStatus"] = json!("FULLY_REFUNDED");
        o["paymentSummary"] = json!({ "refunds": [{ "amount": { "value": "19.99", "currency": "EUR" }, "refundStatus": "REFUNDED" }] });
        crate::ebay_orders::import(&db, &o).unwrap();
        assert_eq!(state(&db, id).current, "bestand");
        assert!(step(&db, id, "bestand").hint.starts_with("19,99 € sind erstattet."));
        assert_eq!(todo(&db).unwrap()[0].key, "bestand");
        tick(&db, id, "bestand", true).unwrap();
        assert_eq!(state(&db, id).current, "");
    }

    #[test]
    fn order_by_hand_and_agreed_without_ebay() {
        let db = Db::open_memory();
        let id = db.create_order(&OrderInput { title: "Halter".into(), customer_name: "Max".into(), ..Default::default() }).unwrap();
        assert_eq!((state(&db, id).current, step(&db, id, "slicen").title), ("slicen", "Positionen anlegen"));
        assert_eq!(step(&db, id, "drucken").state, State::Open, "nothing there to be printed yet");
        db.add_item(id, &ItemInput { description: "Halter".into(), quantity: Some(1.0), unit_price: 9.0, ..Default::default() }).unwrap();
        assert_eq!(state(&db, id).current, "angebot");
        // no quote needed: no purchase either, but an invoice to write
        tick(&db, id, "angebot", true).unwrap();
        assert_eq!(keys(&db, id), ["slicen", "angebot", "drucken", "rechnung", "packen", "versand"]);
        assert_eq!(state(&db, id).current, "drucken");
        tick(&db, id, "drucken", true).unwrap();
        tick(&db, id, "packen", true).unwrap();
        tick(&db, id, "versand", true).unwrap();
        assert_eq!((state(&db, id).current, db.order(id).unwrap().unwrap().status.as_str()), ("rechnung", "fertig"));
        // written at the end: the order is over once it is paid
        db.create_invoice(id, &Default::default()).unwrap();
        assert_eq!((state(&db, id).current, db.order(id).unwrap().unwrap().status.as_str()), ("zahlung", "abgerechnet"));
        assert_eq!((todo(&db).unwrap()[0].state, todo(&db).unwrap()[0].tick), (State::Waiting, "Geld ist da"));
        tick(&db, id, "zahlung", true).unwrap();
        assert_eq!((state(&db, id).current, todo(&db).unwrap().len()), ("", 0));
        tick(&db, id, "packen", false).unwrap();
        assert!(tick(&db, id, "quatsch", true).is_err());
    }

    #[test]
    fn unpaid_and_failed_listing() {
        let db = Db::open_memory();
        let mut o = purchase("4-4", "x", 19.99);
        o["orderPaymentStatus"] = json!("PENDING");
        let id = crate::ebay_orders::import(&db, &o).unwrap().unwrap();
        assert_eq!((state(&db, id).current, step(&db, id, "kauf").state), ("kauf", State::Waiting));
        db.c().execute("UPDATE ebay_orders SET created = ?1", params!["2026-01-01T08:00:00Z"]).unwrap();
        assert_eq!(step(&db, id, "kauf").state, State::Open);

        let id = request(&db, "Ring");
        let listing = |status: &str| Listing {
            order_id: id, sku: "x".into(), offer_id: "O".into(), listing_id: "1".into(), url: "https://ebay.de/itm/1".into(), price: 15.0,
            status: status.into(), error: "Kategorie fehlt".into(), checked: now(), created: "2026-12-01T08:00:00Z".into(),
        };
        db.save_listing(&listing("fehler")).unwrap();
        let s = step(&db, id, "angebot");
        assert_eq!((s.state, s.hint.as_str()), (State::Problem, "Das eBay-Angebot hat nicht geklappt: Kategorie fehlt"));
        // listed, but the customer did not get the mail
        db.save_listing(&listing("aktiv")).unwrap();
        assert_eq!(step(&db, id, "angebot").state, State::Done, "listed with the request, the link was in the first mail");
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", Some("Postfach voll"));
        assert_eq!(step(&db, id, "angebot").state, State::Problem);
        // taken back: open again, although a mail went out before
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        assert_eq!(step(&db, id, "angebot").state, State::Done);
        db.save_listing(&Listing { checked: "2999-01-01T00:00:00Z".into(), ..listing("beendet") }).unwrap();
        assert_eq!(step(&db, id, "angebot").state, State::Open);
    }

    #[test]
    fn an_invoice_that_did_not_arrive() {
        let db = Db::open_memory();
        let id = crate::ebay_orders::import(&db, &purchase("5-5", "x", 19.99)).unwrap().unwrap();
        let s = step(&db, id, "rechnung");
        assert!(s.state == State::Done && s.hint.contains("geht gleich per E-Mail an"), "Layra wrote and sends it: {s:?}");
        let inv = db.invoices().unwrap()[0].id;
        db.c().execute("INSERT INTO invoice_mails (invoice_id, status, next_try, created) VALUES (?1, 'fehler', ?2, ?2) ON CONFLICT(invoice_id) DO UPDATE SET status = 'fehler'", params![inv, now()]).unwrap();
        db.log_mail(Some(id), "rechnung", "max@example.org", "Rechnung", Some("Postfach voll"));
        let s = step(&db, id, "rechnung");
        assert!(s.state == State::Problem && s.hint.contains("(Postfach voll)"), "{s:?}");
        tick(&db, id, "rechnung", true).unwrap();
        assert_eq!(step(&db, id, "rechnung").state, State::Done, "handed over another way");
        tick(&db, id, "rechnung", false).unwrap();
        db.invoice_mail_sent(&db.invoice(inv).unwrap().unwrap()).unwrap();
        db.log_mail(Some(id), "rechnung", "max@example.org", "Rechnung", None);
        let s = step(&db, id, "rechnung");
        assert!(s.state == State::Done && s.hint.ends_with(" an max@example.org."), "{s:?}");
    }

    #[test]
    fn sliced_files_say_how_many_prints_and_what_is_missing() {
        let db = Db::open_memory();
        let id = request(&db, "Halter");
        let item = db.items(id).unwrap()[0].id;
        assert_eq!(state(&db, id).current, "pruefen");
        db.save_item_calc(item, ItemCalc { edited: true, hours: 4.0, ..Default::default() }).unwrap();
        assert_eq!(state(&db, id).current, "angebot", "who slices the model has looked at it");
        let pla = |grams: f64| crate::item_calc::Filament { label: "PLA Schwarz".into(), grams, price_per_kg: 20.0, material: "PLA".into(), color: "#000000".into() };
        db.save_item_calc(item, ItemCalc { edited: true, hours: 4.0, prints: 2, filaments: vec![pla(300.0)], ..Default::default() }).unwrap();
        db.set_order_status(id, "offen").unwrap();
        db.create_spools(&crate::db::SpoolInput { material: "PLA".into(), color_name: "Schwarz".into(), color_hex: "#000000".into(), initial_g: 200.0, ..Default::default() }).unwrap();
        assert_eq!(state(&db, id).warn.as_deref(), Some("PLA Schwarz reicht nicht: 300 g nötig, 200 g da"));
        let job = start(&db, "Halter_1.gcode");
        assert_eq!(state(&db, id).warn, None, "it runs, too late to say so");
        finish(&db, job, "finished");
        assert_eq!(step(&db, id, "drucken").hint, "1 von 2 Drucken fertig.");
        assert!(state(&db, id).warn.is_some());
        finish(&db, start(&db, "Halter_2.gcode"), "finished");
        assert_eq!(step(&db, id, "drucken").state, State::Done);
    }

    #[test]
    fn every_part_gets_the_cost_of_its_prints() {
        let db = Db::open_memory();
        let id = request(&db, "Halter");
        for name in ["Halter lang", "Deckel"] {
            db.add_item(id, &ItemInput { description: format!("3D-Druck: {name}\nPLA"), quantity: Some(2.0), unit_price: 9.0, cost: 3.0, ..Default::default() }).unwrap();
        }
        db.set_order_status(id, "offen").unwrap();
        let items = db.items(id).unwrap();
        let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
        for i in &ids {
            db.save_item_calc(*i, ItemCalc { hours: 1.0, quantity: 2, ..Default::default() }).unwrap();
        }
        let costs = || db.items(id).unwrap().iter().map(|i| i.cost).collect::<Vec<_>>();
        let print = |file: &str, status: &str| {
            let job = start(&db, &format!("{}_{file}", file_tag(id)));
            finish(&db, job, status);
            job
        };
        // the longer name wins, and a second print of one part does not stand for another
        print("Halter.gcode", "finished");
        print("Halter_lang_PLA_1h.gcode", "failed");
        print("Halter_lang_PLA_1h.gcode", "finished");
        print("Halter_lang_PLA_1h.gcode", "finished");
        let s = step(&db, id, "drucken");
        assert_eq!((s.state, s.hint.as_str()), (State::Open, "2 von 3 Drucken fertig. Es fehlt noch: Deckel."));
        assert_eq!(costs(), [4.0, 3.0, 3.0], "not done yet: the estimate stays");
        assert!(prints_in_cost(&db, id).unwrap().is_empty());
        let last = print("Platte.gcode", "finished");
        assert_eq!(step(&db, id, "drucken").state, State::Done);
        let c = costs();
        let one = c[0];
        assert!(one > 0.0 && (c[1] - one * 1.5).abs() < 0.02, "three prints for two pieces: {c:?}");
        assert!((c[2] - one / 2.0).abs() < 0.02, "the print without a name is for the part that has none: {c:?}");
        assert!(db.items(id).unwrap().iter().zip(&items).all(|(a, b)| (a.unit_price, a.quantity) == (b.unit_price, b.quantity)), "the price is fixed");
        assert_eq!(prints_in_cost(&db, id).unwrap().len(), 5, "the failed one is in there");
        // the owner knows better: it was the first part, the last one has its estimate again
        assert_eq!(state(&db, id).prints.iter().map(|p| (p.choose, p.item_id)).next_back(), Some((true, None)));
        choose_part(&db, last, Some(ids[0])).unwrap();
        assert_eq!(state(&db, id).prints.iter().map(|p| p.item_id).next_back(), Some(Some(ids[0])));
        assert_eq!(step(&db, id, "drucken").state, State::Open);
        let estimate = db.item_calc(ids[2]).unwrap().unwrap();
        assert_eq!((costs()[2], estimate.printed), (crate::orders::round2(estimate.result.unwrap().cost_per_piece), None));
        // several on one plate
        choose_part(&db, last, Some(0)).unwrap();
        assert_eq!(step(&db, id, "drucken").state, State::Done);
        assert_eq!(costs(), c);
        assert!(choose_part(&db, last, Some(999)).is_err());
        assert!(db.items(id).unwrap().iter().zip(&items).all(|(a, b)| a.unit_price == b.unit_price));
    }

    #[test]
    fn working_time_stays_in_the_cost() {
        let db = Db::open_memory();
        let id = request(&db, "Halter");
        db.add_item(id, &ItemInput { description: "3D-Druck: Deckel\nPLA".into(), quantity: Some(2.0), unit_price: 9.0, cost: 3.0, ..Default::default() }).unwrap();
        let ids: Vec<i64> = db.items(id).unwrap().iter().map(|i| i.id).collect();
        db.save_item_calc(ids[0], ItemCalc { hours: 1.0, labor_minutes: 15.0, extras: 0.5, ..Default::default() }).unwrap();
        db.save_item_calc(ids[1], ItemCalc { hours: 1.0, quantity: 2, labor_minutes: 6.0, ..Default::default() }).unwrap();
        db.set_order_status(id, "offen").unwrap();
        let rate = db.settings().hourly_rate;
        assert!(rate > 0.0);
        // one failed: the work is still only once in there
        for (file, status) in [("Halter.gcode", "failed"), ("Halter.gcode", "finished"), ("Deckel.gcode", "finished")] {
            finish(&db, start(&db, &format!("{}_{file}", file_tag(id))), status);
        }
        let check = || {
            let (a, b) = (db.item_calc(ids[0]).unwrap().unwrap(), db.item_calc(ids[1]).unwrap().unwrap());
            let (pa, pb) = (a.printed.unwrap(), b.printed.unwrap());
            assert!(pb > 0.0 && (pa - 2.0 * pb).abs() < 0.02, "{pa} {pb}");
            let cost = db.items(id).unwrap().iter().map(|i| i.cost).collect::<Vec<_>>();
            assert!((cost[0] - pa - rate / 4.0 - 0.5).abs() < 0.02, "{cost:?}");
            assert!((cost[1] - pb / 2.0 - rate / 20.0).abs() < 0.02, "{cost:?}");
            let labor = db.order_labor(id).unwrap();
            assert!((labor[0].1 - rate / 4.0).abs() < 0.01 && (labor[1].1 - rate / 10.0).abs() < 0.01, "{labor:?}");
        };
        check();
        // printed with an older version: the work comes back once, a cost of the owner stays
        let printed = |n: usize| db.item_calc(ids[n]).unwrap().unwrap().printed.unwrap();
        db.set_item_cost(ids[0], printed(0)).unwrap();
        db.set_item_cost(ids[1], printed(1) / 2.0).unwrap();
        add_labor(&db).unwrap();
        check();
        db.set_item_cost(ids[0], printed(0)).unwrap();
        add_labor(&db).unwrap();
        assert_eq!(db.items(id).unwrap()[0].cost, printed(0));
        assert!(db.order_labor(id).unwrap()[0].1 <= printed(0));
    }

    #[test]
    fn spools_and_the_second_order_of_a_buyer() {
        let db = Db::open_memory();
        let id = request(&db, "Halter");
        let load = |id: i64| spools_to_load(&db, &db.order(id).unwrap().unwrap()).unwrap();
        assert!(load(id).is_empty(), "nothing known about it");
        let pla = crate::item_calc::Filament { grams: 80.0, material: "PLA".into(), color: "#000000".into(), ..Default::default() };
        db.save_item_calc(db.items(id).unwrap()[0].id, ItemCalc { filaments: vec![pla], ..Default::default() }).unwrap();
        let input = crate::db::SpoolInput { material: "PLA".into(), color_name: "Schwarz".into(), color_hex: "#000000".into(), initial_g: 500.0, location: "Regal 3".into(), ..Default::default() };
        let spool = db.create_spools(&input).unwrap()[0];
        let s = load(id).remove(0);
        assert_eq!((s.id, s.grams, s.left, s.loaded.as_str(), s.location.as_str()), (spool, 80.0, 500.0, "", "Regal 3"));
        db.assign("u1", 1, Some(spool), true).unwrap();
        assert_eq!(load(id)[0].loaded, "u1 T2");

        // two purchases of one buyer, a third at another address
        let buy = |n: &str, street: &str| {
            let mut o = purchase(n, "", 19.99);
            o["fulfillmentStartInstructions"][0]["shippingStep"]["shipTo"]["contactAddress"]["addressLine1"] = json!(street);
            crate::ebay_orders::import(&db, &o).unwrap().unwrap()
        };
        let (a, b, c) = (buy("1-1", "Weg 1"), buy("1-2", "Weg 1"), buy("1-3", "Weg 2"));
        let same = |id: i64| -> Vec<i64> { same_parcel(&db, &db.order(id).unwrap().unwrap()).unwrap().iter().map(|o| o.id).collect() };
        assert_eq!((same(a), same(b), same(c)), (vec![b], vec![a], vec![]));
        tick(&db, b, "versand", true).unwrap();
        assert!(same(a).is_empty(), "that one is on its way");
    }

    #[test]
    fn prints_find_their_order() {
        let db = Db::open_memory();
        let (a, b) = (request(&db, "Halter"), request(&db, "Halter"));
        // two orders for a file of the same name: only the mark tells them apart
        let job = start(&db, "Halter_PLA_1h.gcode");
        assert_eq!(db.job_order(job).unwrap(), None);
        db.finish_job(job, "finished").unwrap();
        let job = start(&db, &format!("{}_Halter_PLA_1h.gcode", file_tag(b)));
        assert_eq!(db.job_order(job).unwrap(), Some(b));
        db.finish_job(job, "finished").unwrap();
        // one is bought: it comes first
        db.set_order_status(a, "offen").unwrap();
        let job = start(&db, "Halter_PLA_1h.gcode");
        assert_eq!(db.job_order(job).unwrap(), Some(a));
        db.finish_job(job, "finished").unwrap();
        // not for a file that only starts alike, nor when it is switched off
        assert!(!same_file(&words("Halterung.gcode"), "Halter.stl"));
        assert!(same_file(&words("/sd/Halter V2_PETG.gcode.3mf"), "halter-v2.3mf"));
        db.save_automation(&Automation { link_prints: false, ..Default::default() }).unwrap();
        let c = request(&db, "Dose");
        assert_eq!(db.job_order(start(&db, "Dose.gcode")).unwrap(), None);
        // by hand, and not twice
        let job = db.jobs(1).unwrap()[0].id;
        link_print(&db, job, Some(c)).unwrap();
        assert_eq!(db.job_orders().unwrap().iter().find(|x| x.0 == job), Some(&(job, c)));
        link_print(&db, job, None).unwrap();
        assert_eq!(db.job_order(job).unwrap(), None);
        db.add_item(c, &ItemInput { job_id: Some(job), description: "Dose".into(), ..Default::default() }).unwrap();
        assert!(link_print(&db, job, Some(a)).is_err(), "it is a position already");
    }

    #[test]
    fn an_article_to_print_goes_to_the_most_urgent_order() {
        let db = Db::open_memory();
        let p = db.create_product(&ProductInput { name: "Vase".into(), price: 14.5, stock: Some(0), ..Default::default() }).unwrap();
        db.set_product_model(p, "Vase.stl", "model/stl", b"solid", b"").unwrap();
        let orders: Vec<i64> = (1..3)
            .map(|day| {
                let o = db.create_order(&OrderInput { title: "Vase".into(), ..Default::default() }).unwrap();
                db.add_product_item(o, p, 1.0, None).unwrap();
                db.c().execute("UPDATE orders SET created = ?2 WHERE id = ?1", params![o, format!("2026-12-0{day}T08:00:00Z")]).unwrap();
                o
            })
            .collect();
        assert!(db.items(orders[0]).unwrap()[0].to_print);
        assert!(keys(&db, orders[0]).contains(&"drucken") && !keys(&db, orders[0]).contains(&"holen"));
        for o in orders {
            let job = start(&db, "Vase_PLA_2h.gcode");
            assert_eq!(db.job_order(job).unwrap(), Some(o));
            db.finish_job(job, "finished").unwrap();
        }
        assert_eq!(db.job_order(start(&db, "Vase_PLA_2h.gcode")).unwrap(), None, "nobody needs a third one");
    }

    #[test]
    fn names_and_dates() {
        assert_eq!(part_name("/sd/A48213_Halter_V2_PLA_0.2mm_1h9m.gcode"), "Halter V2");
        assert_eq!(part_name("Vase PETG 45m.gcode.3mf"), "Vase");
        assert_eq!(part_name("PLA.gcode"), "PLA");
        assert_eq!(part_name("Teil 2h.stl"), "Teil 2h", "only slicers add the time");
        assert_eq!(tagged_name(12, "Halter.3mf"), "A12_Halter.3mf");
        assert_eq!(tagged_name(12, "A12_Halter.gcode"), "A12_Halter.gcode");
        assert_eq!(tagged_name(12, "Foto.jpg"), "Foto.jpg");
    }

    #[test]
    fn file_for_its_position() {
        let db = Db::open_memory();
        let id = request(&db, "Halter");
        let items = db.items(id).unwrap();
        assert_eq!(item_for_file(&items, "irgendwas.gcode"), Some(items[0].id), "there is only one");
        let lid = db.add_item(id, &ItemInput { description: "3D-Druck: Deckel\nPLA".into(), unit_price: 5.0, ..Default::default() }).unwrap();
        let items = db.items(id).unwrap();
        assert_eq!(item_for_file(&items, "A7_Deckel_PLA_1h.gcode"), Some(lid));
        assert_eq!(item_for_file(&items, "irgendwas.gcode"), None);
        assert!(price_open(&db, &db.order(id).unwrap().unwrap()).unwrap());
        db.log_mail(Some(id), "angebot", "max@example.org", "Angebot", None);
        assert!(!price_open(&db, &db.order(id).unwrap().unwrap()).unwrap(), "the customer knows the price");
    }
}
