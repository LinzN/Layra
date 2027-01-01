//! Revenue, costs and profit (Übersicht).
//!
//! Everything becomes an [`Entry`] with a date, a kind and an amount; a period is their sum.
//! A sale counts on the date of its invoice (without one: on the day it was bought on eBay or
//! Etsy), with all its costs on the same day. What eBay takes for a running listing is counted
//! on every day the listing was put online or went on for another month.

use crate::db::{now, Db, DbResult, Job};
use crate::ebay::EbaySettings;
use crate::many::Of;
use crate::orders::{order_number, round2};
use crate::sql::params;
use chrono::{DateTime, Datelike, Days, Local, Months, NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS expenses (
    id     INTEGER PRIMARY KEY,
    name   TEXT NOT NULL,
    amount REAL NOT NULL DEFAULT 0,
    every  TEXT NOT NULL DEFAULT 'einmalig',
    start  TEXT NOT NULL,
    until  TEXT NOT NULL DEFAULT '',
    note   TEXT NOT NULL DEFAULT ''
);
-- when a listing was online on eBay, also after its article or order is gone
CREATE TABLE IF NOT EXISTS ebay_listing_times (
    listing_id TEXT PRIMARY KEY,
    name       TEXT NOT NULL DEFAULT '',
    sandbox    INTEGER NOT NULL DEFAULT 0,
    started    TEXT NOT NULL,
    ended      TEXT NOT NULL DEFAULT ''
);
"#;

/// Longest a regular cost is followed, against a mistyped year.
const MAX_REPEATS: u32 = 1200;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Expense {
    pub id: i64,
    pub name: String,
    pub amount: f64,
    /// "einmalig", "monatlich" or "jaehrlich".
    pub every: String,
    /// First (or only) day it is paid, YYYY-MM-DD.
    pub start: String,
    /// Last day it may be paid, empty = goes on.
    pub until: String,
    pub note: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ExpenseInput {
    pub name: String,
    pub amount: f64,
    pub every: String,
    pub start: String,
    pub until: String,
    pub note: String,
}

fn day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

impl ExpenseInput {
    fn check(&self) -> DbResult<()> {
        if self.name.trim().is_empty() {
            return Err("Bitte eine Bezeichnung angeben".into());
        }
        if !self.amount.is_finite() || self.amount <= 0.0 {
            return Err("Der Betrag muss über 0 € liegen".into());
        }
        if !["einmalig", "monatlich", "jaehrlich"].contains(&self.every.as_str()) {
            return Err("Unbekannter Zeitraum".into());
        }
        let start = day(&self.start).ok_or("Bitte ein Datum angeben")?;
        if !self.until.is_empty() && day(&self.until).ok_or("Ungültiges Enddatum")? < start {
            return Err("Das Ende liegt vor dem Beginn".into());
        }
        Ok(())
    }
}

/// Settings of this page (stored as "finance").
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FinanceSettings {
    /// Carton, padding, tape, label … of a parcel whose material was not taken from the stock (€).
    pub packaging: f64,
}

/// One amount on one day. Costs are positive.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Entry {
    #[serde(skip)]
    kind: &'static str,
    pub date: NaiveDate,
    pub name: String,
    pub amount: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_id: Option<i64>,
    pub estimated: bool,
}

/// A time as Layra or eBay write it (RFC 3339) on the clock of the owner.
fn local(s: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Local).naive_local())
}

/// Days on which eBay takes its listing fee: when it goes online and every month after that,
/// as long as it is online. Never after `last`.
fn listing_days(started: NaiveDateTime, ended: Option<NaiveDateTime>, last: NaiveDate) -> Vec<NaiveDate> {
    (0..MAX_REPEATS)
        .map_while(|n| started.checked_add_months(Months::new(n)))
        .take_while(|t| t.date() <= last && ended.is_none_or(|e| *t <= e))
        .map(|t| t.date())
        .collect()
}

/// Days on which a cost is paid, up to `last`.
fn expense_days(e: &Expense, last: NaiveDate) -> Vec<NaiveDate> {
    let Some(start) = day(&e.start) else { return Vec::new() };
    let last = day(&e.until).map_or(last, |u| u.min(last));
    let (step, count) = match e.every.as_str() {
        "monatlich" => (1, MAX_REPEATS),
        "jaehrlich" => (12, MAX_REPEATS / 12),
        _ => (0, 1),
    };
    (0..count).map_while(|n| start.checked_add_months(Months::new(n * step))).take_while(|d| *d <= last).collect()
}

struct ListingTime {
    id: String,
    name: String,
    started: NaiveDateTime,
    ended: Option<NaiveDateTime>,
}

impl Db {
    pub fn finance_settings(&self) -> FinanceSettings {
        self.setting_json("finance").unwrap_or_default()
    }

    pub fn save_finance_settings(&self, s: &FinanceSettings) -> DbResult<()> {
        if !s.packaging.is_finite() || s.packaging < 0.0 {
            return Err("Ungültiger Betrag".into());
        }
        self.set_setting("finance", &serde_json::to_string(s).map_err(err)?)
    }

    pub fn expenses(&self) -> DbResult<Vec<Expense>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id, name, amount, every, start, until, note FROM expenses ORDER BY start DESC, id DESC").map_err(err)?;
        let rows = st
            .query_map([], |r| {
                Ok(Expense { id: r.get(0)?, name: r.get(1)?, amount: r.get(2)?, every: r.get(3)?, start: r.get(4)?, until: r.get(5)?, note: r.get(6)? })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn create_expense(&self, e: &ExpenseInput) -> DbResult<i64> {
        e.check()?;
        let c = self.c();
        c.execute(
            "INSERT INTO expenses (name, amount, every, start, until, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![e.name.trim(), round2(e.amount), e.every, e.start, e.until, e.note.trim()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_expense(&self, id: i64, e: &ExpenseInput) -> DbResult<()> {
        e.check()?;
        let n = self
            .c()
            .execute(
                "UPDATE expenses SET name = ?2, amount = ?3, every = ?4, start = ?5, until = ?6, note = ?7 WHERE id = ?1",
                params![id, e.name.trim(), round2(e.amount), e.every, e.start, e.until, e.note.trim()],
            )
            .map_err(err)?;
        if n == 0 { Err("Diesen Eintrag gibt es nicht mehr".into()) } else { Ok(()) }
    }

    pub fn delete_expense(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM expenses WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }

    /// Notes which listings went online or offline on eBay since the last call. Called whenever
    /// the state of a listing is saved.
    pub fn track_ebay_listings(&self) -> DbResult<()> {
        let sandbox = self.ebay_settings().sandbox as i64;
        let c = self.c();
        // after an error the listing may still be online
        let rows = c
            .query_all(
                "SELECT e.listing_id, e.status, COALESCE(p.name, '') FROM ebay_products e LEFT JOIN products p ON p.id = e.product_id
                 WHERE e.listing_id <> '' AND e.status IN ('aktiv', 'fehler')
                 UNION ALL
                 SELECT l.listing_id, l.status, COALESCE(o.title, '') FROM ebay_listings l LEFT JOIN orders o ON o.id = l.order_id
                 WHERE l.listing_id <> '' AND l.status IN ('aktiv', 'fehler')",
                [],
            )
            .map_err(err)?;
        let known = c.query_all("SELECT listing_id, name FROM ebay_listing_times WHERE ended = ''", []).map_err(err)?;
        let known: HashMap<String, String> = known.iter().map(|r| Ok((r.get(0)?, r.get(1)?))).collect::<crate::sql::Result<_>>().map_err(err)?;
        let mut online = HashSet::new();
        for r in rows {
            let (id, status, name): (String, String, String) = (r.get(0usize).map_err(err)?, r.get(1usize).map_err(err)?, r.get(2usize).map_err(err)?);
            if status == "aktiv" && known.get(&id) != Some(&name) {
                c.execute(
                    "INSERT INTO ebay_listing_times (listing_id, name, sandbox, started) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(listing_id) DO UPDATE SET name = excluded.name, ended = ''",
                    params![id, name, sandbox, now()],
                )
                .map_err(err)?;
            }
            online.insert(id);
        }
        for id in known.keys().filter(|id| !online.contains(*id)) {
            c.execute("UPDATE ebay_listing_times SET ended = ?2 WHERE listing_id = ?1", params![id, now()]).map_err(err)?;
        }
        Ok(())
    }

    fn listing_times(&self, sandbox: bool) -> DbResult<Vec<ListingTime>> {
        let rows = self
            .c()
            .query_all("SELECT listing_id, name, started, ended FROM ebay_listing_times WHERE sandbox = ?1 ORDER BY started", params![sandbox as i64])
            .map_err(err)?;
        let mut out = Vec::new();
        for r in rows {
            let (started, ended): (String, String) = (r.get(2usize).map_err(err)?, r.get(3usize).map_err(err)?);
            let Some(started) = local(&started) else { continue };
            out.push(ListingTime { id: r.get(0usize).map_err(err)?, name: r.get(1usize).map_err(err)?, started, ended: local(&ended) });
        }
        Ok(out)
    }

    /// Prints that failed and are not part of an order or of the stock, without private ones.
    fn failed_prints(&self) -> DbResult<Vec<Entry>> {
        let settings = self.settings();
        let sold: HashSet<i64> = self
            .c()
            .query_all("SELECT job_id FROM order_items WHERE job_id IS NOT NULL", [])
            .map_err(err)?
            .iter()
            .map(|r| r.get(0usize))
            .collect::<Result<_, _>>()
            .map_err(err)?;
        let linked: HashMap<i64, i64> = self.job_orders()?.into_iter().collect();
        let stocked: HashSet<i64> = self.stocked_jobs()?.into_iter().map(|(j, _)| j).collect();
        let mut failed = self.failed_jobs()?;
        failed.retain(|j| !sold.contains(&j.id) && !stocked.contains(&j.id));
        // the cost of some is in the position of their order already
        let orders: HashSet<i64> = failed.iter().filter_map(|j| linked.get(&j.id).copied()).collect();
        let orders: Vec<i64> = orders.into_iter().collect();
        let paid = self.many(&[(Of::Order, &orders)], || orders.iter().map(|o| crate::workflow::prints_in_cost(self, *o)).collect::<DbResult<Vec<Vec<i64>>>>())?;
        let paid: HashSet<i64> = paid.into_iter().flatten().collect();
        failed.retain(|j| !paid.contains(&j.id));
        let costs = crate::web::job_costs(self, &failed, &settings)?;
        let entry = |(j, (_, cost)): (Job, (_, crate::calc::JobCost))| {
            let date = local(&j.started)?.date();
            Some(Entry { kind: "fehldruck", date, name: j.filename, amount: cost.total, order_id: None, estimated: false })
        };
        Ok(failed.into_iter().zip(costs).filter_map(entry).collect())
    }
}

/// What the owner should know about the numbers.
#[derive(Default)]
struct Notes {
    /// Days of sales whose positions have no production cost, and whose shipping has no postage.
    no_cost: Vec<NaiveDate>,
    no_postage: Vec<NaiveDate>,
    /// Days of parcels nobody knows the packaging material of.
    no_packaging: Vec<NaiveDate>,
    /// Orders that are going on, but not sold yet: count and value.
    open_orders: usize,
    open_value: f64,
    /// Days and amounts of invoices that are not paid.
    unpaid: Vec<(NaiveDate, f64)>,
}

/// Sales with their costs.
fn sales(db: &Db, ebay: &EbaySettings, notes: &mut Notes) -> DbResult<Vec<Entry>> {
    let packaging = db.finance_settings().packaging;
    let (packed, pieces) = (db.packaging_costs()?, db.piece_packaging_costs()?);
    let mut invoices: HashMap<i64, Vec<crate::orders::Invoice>> = HashMap::new();
    let mut out = Vec::new();
    let orders = db.orders()?;
    let ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
    let known: HashSet<i64> = ids.iter().copied().collect();
    for i in db.invoices()?.into_iter().filter(|i| i.status != "storniert") {
        let Some(date) = day(&i.date) else { continue };
        if i.status == "offen" {
            notes.unpaid.push((date, i.total));
        }
        match i.order_id.filter(|o| known.contains(o)) {
            Some(o) => invoices.entry(o).or_default().push(i),
            // its order was deleted
            None => out.push(Entry { kind: "umsatz", date, name: format!("Rechnung {}", i.number), amount: i.total, order_id: None, estimated: false }),
        }
    }
    db.many(&[(Of::Order, &ids)], || -> DbResult<()> {
        for o in orders {
            let bought = db.ebay_order_for(o.id).filter(|e| !e.cancelled);
            let etsy = db.etsy_order_for(o.id).filter(|e| !e.cancelled);
            let items = db.items(o.id)?;
            let sale = match invoices.get(&o.id) {
                Some(list) => list.iter().filter_map(|i| day(&i.date)).min().map(|d| (d, list.iter().map(|i| i.total).sum())),
                None if o.status == "storniert" => None,
                None => match (&bought, &etsy) {
                    (Some(e), _) => local(&e.created).map(|t| (t.date(), e.total)),
                    (_, Some(e)) => local(&e.created).map(|t| (t.date(), e.total)),
                    _ => None,
                },
            };
            let Some((date, revenue)) = sale else {
                if !matches!(o.status.as_str(), "storniert" | "anfrage" | "angebot") && !items.is_empty() {
                    notes.open_orders += 1;
                    notes.open_value += items.iter().map(|i| i.total()).sum::<f64>();
                }
                continue;
            };
            let title = if o.title.is_empty() { o.customer_name.as_str() } else { o.title.as_str() };
            let name = format!("{} {title}", order_number(o.id)).trim().to_string();
            let mut add = |kind, amount: f64, estimated| {
                if amount.abs() >= 0.005 {
                    out.push(Entry { kind, date, name: name.clone(), amount, order_id: Some(o.id), estimated });
                }
            };
            add("umsatz", revenue, false);
            if let Some(e) = &bought {
                add("erstattung", e.refunded, false);
            }
            let (shipping, goods): (Vec<_>, Vec<_>) = items.iter().filter(|i| !i.discount).partition(|i| crate::discounts::is_shipping(&i.description));
            let cost = |list: &[&crate::orders::Item]| list.iter().map(|i| i.cost * i.quantity).sum::<f64>();
            let labor: f64 = db.order_labor(o.id)?.iter().filter(|(id, _)| goods.iter().any(|i| i.id == *id)).map(|(_, eur)| eur).sum();
            add("herstellung", cost(&goods) - labor, false);
            add("arbeitszeit", labor, false);
            add("porto", cost(&shipping), false);
            if goods.iter().any(|i| i.cost <= 0.0 && i.unit_price > 0.0) {
                notes.no_cost.push(date);
            }
            // a position for the shipping, or it went through a marketplace: a parcel
            let parcel = !shipping.is_empty() || bought.is_some() || etsy.is_some();
            // the packaging of the pieces themselves says nothing about the parcel
            let own = pieces.get(&o.id).copied().unwrap_or(0.0);
            match packed.get(&o.id) {
                Some(cost) => add("verpackung", own + cost, false),
                None if parcel && packaging > 0.0 => add("verpackung", own + packaging, true),
                None => {
                    add("verpackung", own, false);
                    if parcel {
                        notes.no_packaging.push(date);
                    }
                }
            }
            if parcel && cost(&shipping) <= 0.0 {
                notes.no_postage.push(date);
            }
            if let Some(f) = db.order_fees(o.id, ebay) {
                add(if f.platform == "etsy" { "etsy" } else { "ebay" }, f.amount, f.estimated);
            }
        }
        Ok(())
    })?;
    Ok(out)
}

/// Kinds of costs that Layra works out itself: key, title, where the amount comes from.
const COSTS: &[(&str, &str, &str)] = &[
    ("herstellung", "Herstellung", "Filament, Strom und Verschleiß der verkauften Teile"),
    ("arbeitszeit", "Arbeitszeit", "deine Zeit laut Kalkulation, kein ausgegebenes Geld"),
    ("fehldruck", "Fehldrucke", "abgebrochene Drucke, die in keinem Auftrag stehen"),
    ("ebay", "eBay-Verkaufsgebühren", "Provision und Fixgebühr, einmal je Verkauf"),
    ("angebot", "eBay-Angebotsgebühren", "je Angebot beim Einstellen und danach jeden Monat neu"),
    ("etsy", "Etsy-Gebühren", "je Verkauf"),
    ("porto", "Porto", "aus den Versandarten"),
    ("verpackung", "Verpackung", "womit du das Paket und die Teile selbst verpackt hast"),
];

const NOT_A_COST: [&str; 2] = ["umsatz", "erstattung"];

fn sum<'a>(list: impl IntoIterator<Item = &'a Entry>) -> f64 {
    round2(list.into_iter().map(|e| e.amount).sum())
}

/// (revenue after refunds, costs)
fn totals(list: &[&Entry]) -> (f64, f64) {
    let of = |f: &dyn Fn(&str) -> bool| sum(list.iter().copied().filter(|e| f(e.kind)));
    (round2(of(&|k| k == "umsatz") - of(&|k| k == "erstattung")), of(&|k| !NOT_A_COST.contains(&k)))
}

/// What is on stock right now, at what it cost: filament left on the spools, finished pieces and
/// packaging. `no_price` counts what is there without a price, so the value is too low.
fn stock(db: &Db) -> DbResult<Value> {
    let spools: Vec<_> = db.spools(false)?.into_iter().filter(|s| !s.archived && s.remaining_g() > 0.0).collect();
    let filament = round2(spools.iter().map(|s| s.remaining_g() * s.purchase_per_g()).sum());
    let (pieces, parts, selling) = db.parts_on_stock()?;
    let materials: Vec<_> = db.packaging()?.into_iter().filter(|m| !m.archived && m.stock > 0.0).collect();
    let packaging = round2(materials.iter().map(|m| m.stock * m.price).sum());
    Ok(json!({
        "total": round2(filament + parts + packaging),
        "filament": {
            "value": filament,
            "spools": spools.len(),
            "grams": spools.iter().map(|s| s.remaining_g()).sum::<f64>(),
            "no_price": spools.iter().filter(|s| s.price <= 0.0).count(),
        },
        "parts": {
            "value": parts,
            "pieces": pieces,
            "selling": selling,
            "labor": db.labor_on_stock()?,
            "no_price": db.products()?.iter().filter(|p| p.stock > 0 && p.cost <= 0.0).count(),
        },
        "packaging": {
            "value": packaging,
            "materials": materials.len(),
            "no_price": materials.iter().filter(|m| m.price <= 0.0).count(),
        },
    }))
}

/// Revenue, costs and profit of a month ("2027-01") or a year ("2027").
pub fn summary(db: &Db, period: &str, today: NaiveDate) -> DbResult<Value> {
    let bad = || "Ungültiger Zeitraum".to_string();
    let (y, m) = period.split_once('-').map_or((period, None), |(y, m)| (y, Some(m)));
    let year: i32 = y.parse().ok().filter(|y| (2000..2200).contains(y)).ok_or_else(bad)?;
    let first = |month| NaiveDate::from_ymd_opt(year, month, 1).ok_or_else(bad);
    let (from, months) = match m {
        Some(m) => (first(m.parse().map_err(|_| bad())?)?, 1),
        None => (first(1)?, 12),
    };
    let to = from + Months::new(months) - Days::new(1);
    let year_end = first(12)? + Months::new(1) - Days::new(1);

    if let Err(e) = db.track_ebay_listings() {
        tracing::warn!("eBay-Angebote: {e}");
    }
    let ebay = db.ebay_settings();
    let mut notes = Notes::default();
    let mut all = sales(db, &ebay, &mut notes)?;
    all.extend(db.failed_prints()?);

    let fee = ebay.listing_fee();
    let listings = db.listing_times(ebay.sandbox)?;
    let mut next: Vec<(String, NaiveDate, String)> = Vec::new();
    for l in &listings {
        let name = if l.name.is_empty() { format!("Angebot {}", l.id) } else { l.name.clone() };
        for date in listing_days(l.started, l.ended, year_end.max(today + Months::new(1))) {
            if fee > 0.0 {
                all.push(Entry { kind: "angebot", date, name: name.clone(), amount: fee, order_id: None, estimated: true });
            }
            if date > today && l.ended.is_none() && next.iter().all(|(id, ..)| *id != l.id) {
                next.push((l.id.clone(), date, name.clone()));
            }
        }
    }
    next.sort_by_key(|n| n.1);

    let expenses = db.expenses()?;
    for e in &expenses {
        for date in expense_days(e, year_end) {
            all.push(Entry { kind: "eigene", date, name: e.name.clone(), amount: e.amount, order_id: None, estimated: false });
        }
    }
    all.sort_by(|a, b| b.date.cmp(&a.date).then(b.order_id.cmp(&a.order_id)));

    // what is still to come does not count yet
    let (booked, planned): (Vec<Entry>, Vec<Entry>) = all.into_iter().partition(|e| e.date <= today);
    let within = |d: NaiveDate| from <= d && d <= to;
    let shown: Vec<&Entry> = booked.iter().filter(|e| within(e.date)).collect();
    let coming: Vec<&Entry> = planned.iter().filter(|e| within(e.date) && !NOT_A_COST.contains(&e.kind)).collect();
    let line = |key: &str, title: &str, hint: &str, list: Vec<&Entry>| {
        json!({ "key": key, "title": title, "hint": hint, "amount": sum(list.iter().copied()), "estimated": list.iter().any(|e| e.estimated), "entries": list })
    };
    let mut lines: Vec<Value> = COSTS
        .iter()
        .map(|(key, title, hint)| (*key, *title, *hint, shown.iter().copied().filter(|e| e.kind == *key).collect::<Vec<_>>()))
        .filter(|(key, .., list)| !matches!(*key, "etsy" | "arbeitszeit") || !list.is_empty())
        .map(|(key, title, hint, list)| line(key, title, hint, list))
        .collect();
    let mut own: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for e in shown.iter().copied().filter(|e| e.kind == "eigene") {
        own.entry(&e.name).or_default().push(e);
    }
    lines.extend(own.into_iter().map(|(name, list)| line("eigene", name, "selbst eingetragen", list)));

    let (revenue, costs) = totals(&shown);
    let by_month: Vec<Value> = (1..=12)
        .map(|m| {
            let list: Vec<&Entry> = booked.iter().filter(|e| e.date.year() == year && e.date.month() == m).collect();
            let (revenue, costs) = totals(&list);
            json!({ "month": format!("{year}-{m:02}"), "revenue": revenue, "costs": costs, "profit": round2(revenue - costs) })
        })
        .collect();
    let of = |kind: &str| shown.iter().copied().filter(|e| e.kind == kind).collect::<Vec<_>>();
    let count = |days: &[NaiveDate]| days.iter().filter(|d| within(**d)).count();
    let filament: f64 = db.spools(true)?.iter().filter(|s| s.purchased.as_deref().and_then(day).is_some_and(within)).map(|s| s.price).sum();
    let running = listings.iter().filter(|l| l.ended.is_none()).count();
    Ok(json!({
        "period": period,
        "from": from,
        "to": to,
        "today": today,
        "revenue": revenue,
        "costs": costs,
        "profit": round2(revenue - costs),
        "labor": sum(of("arbeitszeit")),
        "sales": of("umsatz"),
        "refunds": sum(of("erstattung")),
        "unpaid": round2(notes.unpaid.iter().filter(|(d, _)| within(*d)).map(|(_, a)| a).sum()),
        "lines": lines,
        "coming": { "amount": sum(coming.iter().copied()), "entries": coming },
        "months": by_month,
        "listings": {
            "running": running,
            "fee": fee,
            "monthly": round2(fee * running as f64),
            "next": next.iter().take(5).map(|(_, date, name)| json!({ "date": date, "name": name })).collect::<Vec<_>>(),
        },
        "expenses": expenses,
        "settings": db.finance_settings(),
        "sandbox": ebay.sandbox,
        "filament_bought": round2(filament),
        "stock": stock(db)?,
        "open_orders": { "count": notes.open_orders, "value": round2(notes.open_value) },
        "missing": { "cost": count(&notes.no_cost), "postage": count(&notes.no_postage), "packaging": count(&notes.no_packaging) },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ebay::Listing;
    use crate::item_calc::ItemCalc;
    use crate::orders::{InvoiceInput, ItemInput, OrderInput};

    fn d(s: &str) -> NaiveDate {
        day(s).unwrap()
    }

    fn at(s: &str) -> NaiveDateTime {
        d(s).and_hms_opt(12, 0, 0).unwrap()
    }

    fn cost(v: &Value, key: &str) -> f64 {
        v["lines"].as_array().unwrap().iter().filter(|l| l["key"] == key).map(|l| l["amount"].as_f64().unwrap()).sum()
    }

    fn expense(name: &str, amount: f64, every: &str, start: &str, until: &str) -> ExpenseInput {
        ExpenseInput { name: name.into(), amount, every: every.into(), start: start.into(), until: until.into(), note: String::new() }
    }

    /// An order with goods for 20 € (cost 4 €) and shipping for 6 € (postage 5 €).
    fn order(db: &Db, date: Option<&str>) -> i64 {
        let oid = db.create_order(&OrderInput { customer_name: "Erika Muster".into(), ..Default::default() }).unwrap();
        db.add_item(oid, &ItemInput { description: "Vase".into(), quantity: Some(2.0), unit_price: 10.0, cost: 2.0, ..Default::default() }).unwrap();
        db.add_item(oid, &ItemInput { description: "Versand\nDHL".into(), unit_price: 6.0, cost: 5.0, ..Default::default() }).unwrap();
        db.set_order_status(oid, "offen").unwrap();
        if let Some(date) = date {
            db.create_invoice(oid, &InvoiceInput { date: Some(date.into()), ..Default::default() }).unwrap();
        }
        oid
    }

    #[test]
    fn listing_fee_comes_every_month() {
        let days = |ended: Option<&str>, last| listing_days(at("2027-01-31"), ended.map(at), d(last));
        assert_eq!(days(None, "2027-01-30"), [], "not online yet");
        assert_eq!(days(None, "2027-04-15"), [d("2027-01-31"), d("2027-02-28"), d("2027-03-31")], "short months do not move the day");
        assert_eq!(days(Some("2027-02-10"), "2027-12-31"), [d("2027-01-31")], "nothing after the end");
    }

    #[test]
    fn regular_costs() {
        let e = |every: &str, until: &str| Expense {
            id: 1,
            name: "x".into(),
            amount: 1.0,
            every: every.into(),
            start: "2027-01-10".into(),
            until: until.into(),
            note: String::new(),
        };
        assert_eq!(expense_days(&e("einmalig", ""), d("2028-12-31")), [d("2027-01-10")]);
        assert_eq!(expense_days(&e("jaehrlich", ""), d("2028-12-31")), [d("2027-01-10"), d("2028-01-10")]);
        assert_eq!(expense_days(&e("monatlich", "2027-03-09"), d("2028-12-31")).len(), 2);
        assert!(expense_days(&e("monatlich", ""), d("2027-01-09")).is_empty());
    }

    #[test]
    fn a_month_with_everything() {
        let db = Db::open_memory();
        db.save_finance_settings(&FinanceSettings { packaging: 0.8 }).unwrap();
        order(&db, Some("2027-01-05"));
        order(&db, None); // not sold yet
        let gone = order(&db, Some("2027-01-06"));
        let inv = db.order_invoice(gone).unwrap().unwrap();
        db.set_invoice_status(inv.id, "storniert", None).unwrap();
        db.set_order_status(gone, "storniert").unwrap();
        db.create_expense(&expense("Verpackungslizenz", 16.45, "einmalig", "2027-01-01", "")).unwrap();
        db.create_expense(&expense("Server", 5.0, "monatlich", "2027-01-20", "")).unwrap();

        let v = summary(&db, "2027-01", d("2027-01-15")).unwrap();
        assert_eq!((v["revenue"].as_f64(), v["sales"].as_array().unwrap().len()), (Some(26.0), 1));
        // 14 % of 26 € + 0.45 €, plus VAT
        assert_eq!((cost(&v, "herstellung"), cost(&v, "porto"), cost(&v, "verpackung"), cost(&v, "ebay")), (4.0, 5.0, 0.8, 4.87));
        assert_eq!(cost(&v, "eigene"), 16.45, "the server is not due yet");
        assert_eq!(v["coming"]["amount"], 5.0);
        assert_eq!((v["costs"].as_f64(), v["profit"].as_f64()), (Some(31.12), Some(-5.12)));
        assert_eq!(v["open_orders"], json!({ "count": 1, "value": 26.0 }));
        assert_eq!((v["unpaid"].as_f64(), &v["missing"]), (Some(26.0), &json!({ "cost": 0, "postage": 0, "packaging": 0 })));

        let y = summary(&db, "2027", d("2027-03-31")).unwrap();
        assert_eq!(y["profit"], -20.12);
        assert_eq!((&y["months"][0]["profit"], &y["months"][1]["costs"], &y["months"][3]["costs"]), (&json!(-10.12), &json!(5.0), &json!(0.0)));
        assert!(summary(&db, "2027-13", d("2027-01-01")).is_err() && summary(&db, "abc", d("2027-01-01")).is_err());
    }

    #[test]
    fn material_from_the_stock_replaces_the_fixed_amount() {
        use crate::packaging::{MaterialInput, UsedInput};
        let db = Db::open_memory();
        let packed = order(&db, Some("2027-01-05"));
        order(&db, Some("2027-01-06"));
        let id = db.create_packaging(&MaterialInput { name: "Karton".into(), stock: 5.0, price: 0.6, ..Default::default() }).unwrap();
        db.set_order_packaging(packed, &[UsedInput { id, amount: 1.0 }]).unwrap();
        let month = || summary(&db, "2027-01", d("2027-01-31")).unwrap();
        assert_eq!((cost(&month(), "verpackung"), &month()["missing"]["packaging"]), (0.6, &json!(1)));
        db.save_finance_settings(&FinanceSettings { packaging: 0.8 }).unwrap();
        assert_eq!((cost(&month(), "verpackung"), &month()["missing"]["packaging"]), (1.4, &json!(0)));
        // the bag of a piece comes on top, for the packed parcel and for the other one
        let bag = db.create_packaging(&MaterialInput { name: "Beutel".into(), stock: 5.0, price: 0.1, ..Default::default() }).unwrap();
        let vase = db.create_product(&crate::orders::ProductInput { name: "Vase".into(), ..Default::default() }).unwrap();
        db.set_ware_packaging(vase, &crate::piece_packaging::PackInput { variant_id: None, items: vec![UsedInput { id: bag, amount: 1.0 }], stock: false }).unwrap();
        db.adjust_product_stock(vase, 3, &crate::inventory::Move::new("manuell")).unwrap();
        for o in db.orders().unwrap() {
            db.adjust_product_stock(vase, -1, &crate::inventory::Move { order_id: Some(o.id), ..crate::inventory::Move::new("auftrag") }).unwrap();
        }
        assert_eq!((db.orders().unwrap().len(), cost(&month(), "verpackung")), (2, 1.6));
    }

    #[test]
    fn working_time_is_shown_apart() {
        let db = Db::open_memory();
        let calc = ItemCalc { hours: 1.0, labor_minutes: 15.0, ..Default::default() };
        let r = crate::item_calc::compute(&db, &calc);
        let (labor, each) = (round2(r.labor), round2(r.cost_per_piece));
        let calc = ItemCalc { result: Some(r), ..calc };
        let input = crate::orders::ProductInput { name: "Vase".into(), price: 20.0, cost: each, stock: Some(5), calc: Some(calc), ..Default::default() };
        let vase = db.create_product(&input).unwrap();
        // without a calculation nobody knows the working time
        db.create_product(&crate::orders::ProductInput { name: "Topf".into(), price: 20.0, cost: 9.0, stock: Some(1), ..Default::default() }).unwrap();
        let v = stock(&db).unwrap();
        assert_eq!((v["parts"]["labor"].as_f64(), v["parts"]["value"].as_f64()), (Some(round2(labor * 5.0)), Some(round2(each * 5.0 + 9.0))));

        let o = db.create_order(&crate::orders::OrderInput { title: "Vasen".into(), customer_name: "Eva".into(), ..Default::default() }).unwrap();
        db.add_product_item(o, vase, 2.0, None).unwrap();
        db.create_invoice(o, &InvoiceInput { date: Some("2027-01-05".into()), ..Default::default() }).unwrap();
        let month = || summary(&db, "2027-01", d("2027-01-31")).unwrap();
        let v = month();
        assert_eq!((cost(&v, "arbeitszeit"), v["labor"].as_f64()), (round2(labor * 2.0), Some(round2(labor * 2.0))));
        assert!((cost(&v, "herstellung") - (each - labor) * 2.0).abs() < 0.011);
        let goods = cost(&v, "herstellung") + cost(&v, "arbeitszeit");
        assert!((goods - each * 2.0).abs() < 0.011, "counted once: {goods}");
        // what the article costs later changes nothing about the sale
        db.set_product_calc(vase, &ItemCalc::default()).unwrap();
        assert_eq!(cost(&month(), "arbeitszeit"), cost(&v, "arbeitszeit"));
    }

    #[test]
    fn value_of_the_stock() {
        use crate::db::SpoolInput;
        use crate::orders::ProductInput;
        use crate::packaging::MaterialInput;
        let db = Db::open_memory();
        assert_eq!(stock(&db).unwrap()["total"], 0.0);
        db.create_spools(&SpoolInput { price: 20.0, ..Default::default() }).unwrap();
        let half = db.create_spools(&SpoolInput { price: 30.0, ..Default::default() }).unwrap()[0];
        db.c().execute("UPDATE spools SET used_g = 500, dry_cost_g = 0.01 WHERE id = ?1", params![half]).unwrap();
        db.create_spools(&SpoolInput::default()).unwrap();
        let old = db.create_spools(&SpoolInput { price: 99.0, ..Default::default() }).unwrap()[0];
        db.c().execute("UPDATE spools SET archived = 1 WHERE id = ?1", params![old]).unwrap();
        db.create_product(&ProductInput { name: "Vase".into(), price: 12.0, cost: 2.5, stock: Some(4), ..Default::default() }).unwrap();
        db.create_product(&ProductInput { name: "Ausverkauft".into(), price: 12.0, cost: 2.5, ..Default::default() }).unwrap();
        db.create_packaging(&MaterialInput { name: "Karton".into(), stock: 10.0, price: 0.6, ..Default::default() }).unwrap();
        db.create_packaging(&MaterialInput { name: "Klebeband".into(), stock: -3.0, price: 1.0, ..Default::default() }).unwrap();

        let v = stock(&db).unwrap();
        assert_eq!(v["filament"], json!({ "value": 35.0, "spools": 3, "grams": 2500.0, "no_price": 1 }));
        assert_eq!(v["parts"], json!({ "value": 10.0, "pieces": 4, "selling": 48.0, "labor": 0.0, "no_price": 0 }));
        assert_eq!(v["packaging"], json!({ "value": 6.0, "materials": 1, "no_price": 0 }));
        assert_eq!(v["total"], 51.0);
        // what is on stock is not a cost
        assert_eq!(summary(&db, "2027-01", d("2027-01-31")).unwrap()["costs"], 0.0);
    }

    #[test]
    fn listings_are_followed() {
        let db = Db::open_memory();
        let oid = order(&db, None);
        let mut l = Listing {
            order_id: oid,
            sku: "s".into(),
            offer_id: "o".into(),
            listing_id: "111".into(),
            url: String::new(),
            price: 20.0,
            status: "aktiv".into(),
            error: String::new(),
            checked: now(),
            created: now(),
        };
        db.save_listing(&l).unwrap();
        db.c().execute("UPDATE ebay_listing_times SET started = '2027-01-10T10:00:00Z'", []).unwrap();
        let v = summary(&db, "2027", d("2027-03-20")).unwrap();
        assert_eq!((cost(&v, "angebot"), &v["listings"]["running"]), (1.26, &json!(1)), "10 January, February and March");
        assert_eq!(v["listings"]["next"][0]["date"], "2027-04-10");
        assert_eq!(cost(&summary(&db, "2027-02", d("2027-03-20")).unwrap(), "angebot"), 0.42);

        // without VAT on top, and nothing for private sellers
        let mut s = db.ebay_settings();
        assert_eq!((s.listing_fee(), s.estimate_fee(20.0)), (0.42, 3.87));
        s.fee_vat = 0.0;
        assert_eq!((s.listing_fee(), s.estimate_fee(20.0)), (0.35, 3.25));
        s.fee_seller = "privat".into();
        assert_eq!(s.listing_fee(), 0.0);

        l.status = "verkauft".into();
        db.save_listing(&l).unwrap();
        assert_eq!(summary(&db, "2027", d("2027-03-20")).unwrap()["listings"]["running"], 0);
        // put online again as a new listing
        l.status = "aktiv".into();
        l.listing_id = "222".into();
        db.save_listing(&l).unwrap();
        let ids: Vec<_> = db.listing_times(false).unwrap().into_iter().map(|t| (t.id, t.ended.is_none())).collect();
        assert_eq!(ids, [("111".to_string(), false), ("222".to_string(), true)].into_iter().rev().collect::<Vec<_>>());
        // what ran in the sandbox costs nothing on the real eBay
        db.c().execute("UPDATE ebay_listing_times SET sandbox = 1", []).unwrap();
        assert_eq!(cost(&summary(&db, "2027", d("2027-12-31")).unwrap(), "angebot"), 0.0);
    }

    #[test]
    fn failed_prints_cost_too() {
        let db = Db::open_memory();
        let job = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.c().execute("UPDATE jobs SET print_duration = 36000, started = '2027-01-10T10:00:00Z', status = 'cancelled' WHERE id = ?1", params![job]).unwrap();
        let v = summary(&db, "2027-01", d("2027-01-31")).unwrap();
        assert!(cost(&v, "fehldruck") > 0.0);
        crate::article_prints::set_private(&db, &[job], true).unwrap();
        assert_eq!(cost(&summary(&db, "2027-01", d("2027-01-31")).unwrap(), "fehldruck"), 0.0);
        crate::article_prints::set_private(&db, &[job], false).unwrap();
        assert!(cost(&summary(&db, "2027-01", d("2027-01-31")).unwrap(), "fehldruck") > 0.0);
        // linked to an order: once the good print is there, the position has the cost of both
        let oid = db.create_order(&OrderInput::default()).unwrap();
        let item = db.add_item(oid, &ItemInput { description: "a".into(), ..Default::default() }).unwrap();
        crate::workflow::link_print(&db, job, Some(oid)).unwrap();
        assert!(cost(&summary(&db, "2027-01", d("2027-01-31")).unwrap(), "fehldruck") > 0.0);
        let good = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.c().execute("UPDATE jobs SET print_duration = 36000, status = 'finished' WHERE id = ?1", params![good]).unwrap();
        crate::workflow::link_print(&db, good, Some(oid)).unwrap();
        assert_eq!(cost(&summary(&db, "2027-01", d("2027-01-31")).unwrap(), "fehldruck"), 0.0);
        db.delete_item(item).unwrap();
        crate::workflow::link_print(&db, job, None).unwrap();
        db.add_item(oid, &ItemInput { job_id: Some(job), description: "a".into(), ..Default::default() }).unwrap();
        assert_eq!(cost(&summary(&db, "2027-01", d("2027-01-31")).unwrap(), "fehldruck"), 0.0);
    }

    #[test]
    fn expenses_are_checked() {
        let db = Db::open_memory();
        for bad in [
            expense("", 1.0, "einmalig", "2027-01-01", ""),
            expense("x", 0.0, "einmalig", "2027-01-01", ""),
            expense("x", 1.0, "täglich", "2027-01-01", ""),
            expense("x", 1.0, "monatlich", "", ""),
            expense("x", 1.0, "monatlich", "2027-01-02", "2027-01-01"),
        ] {
            assert!(db.create_expense(&bad).is_err(), "{bad:?}");
        }
        let id = db.create_expense(&expense("Domain", 12.0, "jaehrlich", "2027-01-01", "")).unwrap();
        db.update_expense(id, &expense("Domain", 14.0, "jaehrlich", "2027-01-01", "")).unwrap();
        assert_eq!(db.expenses().unwrap()[0].amount, 14.0);
        db.delete_expense(id).unwrap();
        assert!(db.expenses().unwrap().is_empty() && db.update_expense(id, &expense("a", 1.0, "einmalig", "2027-01-01", "")).is_err());
    }
}
