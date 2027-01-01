//! Internal calculation of an order position: how its price came about (print time, grams,
//! filament, power, wear, labor, margin, eBay fee). Only for the owner: it is stored in its own
//! column of order_items and never goes into quotes, invoices, mails, eBay or the shop API.
//! The values can be replaced with the real ones from the slicer and calculated again.

use crate::calc::{CalcFilament, CalcRequest, CalcResult};
use crate::db::{Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::orders::round2;
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("order_items", "calc", "TEXT NOT NULL DEFAULT ''"),
    // working time in the cost of one piece of an article
    ("order_items", "labor", "REAL NOT NULL DEFAULT 0"),
];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Filament {
    /// "PLA Schwarz", only for the display.
    pub label: String,
    /// For all pieces together.
    pub grams: f64,
    pub price_per_kg: f64,
    /// From the slicer ("PLA", "#1A1A1A"), to compare it with the spools. Empty if not known.
    pub material: String,
    pub color: String,
}

/// The inputs of a position's calculation, as the shop or the calculator used them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ItemCalc {
    /// "shop" (estimate of a shop request), "kalkulator", "druck" or "modell" (estimate from a 3D model).
    pub source: String,
    /// Print quality an estimate from a 3D model is for (key as in `ShopSettings`).
    pub quality: String,
    /// Print time for all pieces, in hours.
    pub hours: f64,
    pub quantity: u32,
    pub filaments: Vec<Filament>,
    pub labor_minutes: f64,
    pub extras: f64,
    /// Printer and material for the learned power (empty = any).
    pub printer: String,
    pub material: String,
    pub cover: Option<bool>,
    /// Chamber heater (None = learned).
    pub heater_w: Option<f64>,
    /// Surcharge for further colors (shop), on the whole position.
    pub color_fee: f64,
    /// Surcharge for the quality in percent (shop), a discount if negative.
    pub quality_pct: f64,
    /// Lowest price of the whole position (shop).
    pub min_price: f64,
    /// "ebay", "etsy" or "direkt": the channel's fees go on top of the price.
    pub channel: String,
    /// Shipping the buyer pays, the fees are charged on it, too.
    pub shipping: f64,
    /// true: every piece is one sale (calculator), false: the position is one sale (shop request).
    pub per_piece_sale: bool,
    /// Sold together with other positions: what those before it and the shipping cost. They already
    /// carry the fixed fee and the fee on the shipping. 0 = sold alone or the first one.
    pub before: f64,
    /// What the values are based on, e.g. "Qualität Standard, 14 g/h geschätzt".
    pub note: String,
    /// The values were replaced by hand or from a sliced file.
    pub edited: bool,
    /// Sliced files the values come from.
    pub files: Vec<String>,
    /// How many prints it takes (plates, repeated for more pieces), 0 = not known.
    pub prints: u32,
    /// Size of one piece in mm, 0 = not known.
    pub size_mm: [f64; 3],
    /// Real cost of the prints for this position, once they are done. Without working time and
    /// extras, see [`ItemCalc::work_per_piece`].
    pub printed: Option<f64>,
    /// Result when it was last calculated.
    pub result: Option<ItemCalcResult>,
}

impl Default for ItemCalc {
    fn default() -> Self {
        Self {
            source: "kalkulator".into(),
            quality: String::new(),
            hours: 0.0,
            quantity: 1,
            filaments: Vec::new(),
            labor_minutes: 0.0,
            extras: 0.0,
            printer: String::new(),
            material: String::new(),
            cover: None,
            heater_w: None,
            color_fee: 0.0,
            quality_pct: 0.0,
            min_price: 0.0,
            channel: "ebay".into(),
            shipping: 0.0,
            per_piece_sale: true,
            before: 0.0,
            note: String::new(),
            edited: false,
            files: Vec::new(),
            prints: 0,
            size_mm: [0.0; 3],
            printed: None,
            result: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ItemCalcResult {
    pub filament_grams: f64,
    pub filament: f64,
    pub energy_kwh: f64,
    pub electricity: f64,
    pub printer_w: f64,
    pub heater_w: f64,
    pub printer_basis: String,
    pub heater_basis: String,
    /// The material needs the chamber heater, but its power is not known.
    pub heater_missing: bool,
    pub wear: f64,
    pub failure: f64,
    pub labor: f64,
    pub extras: f64,
    pub total_cost: f64,
    pub margin: f64,
    /// Raised to the minimum price (shop).
    pub min_price_added: f64,
    /// Surcharge for the quality, negative for a discount.
    pub quality_fee: f64,
    pub color_fee: f64,
    /// Price without the channel's fees.
    pub net: f64,
    /// The channel's fees for the whole position (estimated).
    pub fee: f64,
    /// Price of the whole position, rounded to cents.
    pub price: f64,
    pub price_per_piece: f64,
    pub cost_per_piece: f64,
    /// When it was calculated (RFC 3339).
    pub at: String,
}

impl ItemCalc {
    /// Only guessed from the 3D model, nobody put in other values.
    pub fn is_estimate(&self) -> bool {
        self.source == "modell" && !self.edited
    }

    /// Working time and extras in the cost of one piece. No print shows them, so they stay as
    /// calculated when the real cost of the prints is known.
    pub fn work_per_piece(&self) -> f64 {
        self.result.as_ref().map_or(0.0, |r| r.labor + r.extras) / self.quantity.max(1) as f64
    }

    /// Working time in a piece that costs `cost`, 0 if the owner put in a cost without it.
    pub fn labor_in(&self, cost: f64) -> f64 {
        let labor = self.result.as_ref().map_or(0.0, |r| r.labor) / self.quantity.max(1) as f64;
        if labor <= cost + 0.006 { labor.min(cost) } else { 0.0 }
    }

    /// The same print for `quantity` pieces: as many whole prints as it takes.
    pub fn for_pieces(&self, quantity: u32) -> Self {
        let runs = quantity.max(1).div_ceil(self.quantity.max(1));
        let mut c = self.clone();
        c.quantity = quantity.max(1);
        c.hours *= runs as f64;
        for f in &mut c.filaments {
            f.grams *= runs as f64;
        }
        c.prints = self.prints.max(1) * runs;
        c.result = None;
        c
    }
}

/// Material with the most grams.
fn main_material(filaments: &[Filament]) -> Option<String> {
    filaments.iter().filter(|f| !f.material.is_empty()).max_by(|a, b| a.grams.total_cmp(&b.grams)).map(|f| f.material.clone())
}

/// Says which print a calculation is from.
pub fn job_note(job: &crate::db::Job) -> String {
    format!("Aus dem erfassten Druck „{}“ vom {}.", job.filename, crate::invoice::date_de(job.started.get(..10).unwrap_or("")))
}

/// Calculation of a tracked print from its real data.
pub fn from_job(db: &Db, job: &crate::db::Job, quantity: u32) -> DbResult<ItemCalc> {
    let mut filaments = Vec::new();
    for u in db.usages(job.id)?.iter().filter(|u| u.grams > 0.0) {
        let spool = u.spool_id.map(|s| db.spool(s)).transpose()?.flatten();
        filaments.push(Filament {
            label: spool.as_ref().map_or_else(|| format!("Kopf {}", u.toolhead + 1), |s| s.label()),
            grams: u.grams,
            price_per_kg: u.cost / u.grams * 1000.0,
            material: spool.as_ref().map(|s| s.material.clone()).unwrap_or_default(),
            color: spool.map(|s| s.color_hex).unwrap_or_default(),
        });
    }
    // without a spool: what the printer reported, else the file name
    let material = match (main_material(&filaments), db.job_material(job.id)?) {
        (Some(m), _) => m,
        (None, m) if !m.is_empty() => m,
        _ => {
            let known: Vec<String> = db.materials()?.into_iter().map(|m| m.name.to_uppercase()).collect();
            crate::power_stats::material_from_name(&job.filename, &known).unwrap_or_default()
        }
    };
    let channel = if db.ebay_settings().fee_all_orders { "ebay" } else { "direkt" };
    Ok(ItemCalc {
        source: "druck".into(),
        hours: job.print_duration / 3600.0,
        quantity,
        filaments,
        printer: job.printer.clone(),
        material,
        cover: Some(job.cover),
        channel: channel.into(),
        shipping: if channel == "ebay" { db.cheapest_shipping() } else { 0.0 },
        note: job_note(job),
        ..Default::default()
    })
}

/// A price with the surcharge for the quality, never below the lowest price.
pub fn with_quality(price: f64, quality_pct: f64, min_price: f64) -> f64 {
    (price.max(min_price) * (1.0 + quality_pct.clamp(-90.0, 1000.0) / 100.0)).max(min_price)
}

/// Calculates the position again, with today's settings (power, prices, fee rates).
pub fn compute(db: &Db, c: &ItemCalc) -> ItemCalcResult {
    let qty = c.quantity.max(1);
    let req = CalcRequest {
        hours: c.hours.max(0.0),
        minutes: 0.0,
        filaments: c.filaments.iter().map(|f| CalcFilament { grams: f.grams.max(0.0), price_per_kg: f.price_per_kg.max(0.0) }).collect(),
        labor_minutes: c.labor_minutes.max(0.0),
        extras: c.extras.max(0.0),
        quantity: qty,
        power_w: None,
        heater_w: c.heater_w,
        printer: Some(c.printer.clone()).filter(|p| !p.is_empty()),
        material: Some(c.material.clone()).filter(|m| !m.is_empty()).or_else(|| main_material(&c.filaments)),
        cover: c.cover,
        ..CalcRequest::default()
    };
    let r: CalcResult = crate::power_stats::calculate(db, &req, &db.settings());
    let min_price = c.min_price.max(0.0);
    let base = r.price.max(min_price);
    let quality_fee = with_quality(r.price, c.quality_pct, min_price) - base;
    let color_fee = c.color_fee.max(0.0);
    let net = base + quality_fee + color_fee;
    let fees = match c.channel.as_str() {
        "ebay" => Some(db.ebay_settings().channel_fees()),
        "etsy" => Some(db.etsy_settings().channel_fees()),
        _ => None,
    };
    let shipping = c.shipping.max(0.0);
    let (price, fee) = match fees {
        Some(f) if net > 0.0 && c.per_piece_sale => {
            let p = f.gross_up(net / qty as f64, shipping);
            (p * qty as f64, f.fee(p + shipping) * qty as f64)
        }
        Some(f) if net > 0.0 && c.before > 0.0 => {
            let p = f.add_up(net, c.before);
            (p, f.fee(c.before + p) - f.fee(c.before))
        }
        Some(f) if net > 0.0 => {
            let p = f.gross_up(net, shipping);
            (p, f.fee(p + shipping))
        }
        _ => (net, 0.0),
    };
    let per_piece = round2(price / qty as f64);
    ItemCalcResult {
        filament_grams: r.filament_grams,
        filament: r.filament,
        energy_kwh: r.energy_kwh,
        electricity: r.electricity,
        printer_w: r.printer_w,
        heater_w: r.heater_w,
        printer_basis: r.printer_basis,
        heater_basis: r.heater_basis,
        heater_missing: r.heater_missing,
        wear: r.wear,
        failure: r.failure,
        labor: r.labor,
        extras: r.extras,
        total_cost: r.total_cost,
        margin: r.margin,
        min_price_added: base - r.price,
        quality_fee,
        color_fee,
        net,
        fee: round2(fee),
        price: round2(per_piece * qty as f64),
        price_per_piece: per_piece,
        cost_per_piece: r.cost_per_piece,
        at: crate::db::now(),
    }
}

impl Db {
    pub fn item_calc(&self, item_id: i64) -> DbResult<Option<ItemCalc>> {
        let raw: Option<String> = self
            .c()
            .query_row("SELECT calc FROM order_items WHERE id = ?1", params![item_id], |r| r.get(0))
            .optional()
            .map_err(err)?;
        Ok(raw.filter(|s| !s.is_empty()).and_then(|s| serde_json::from_str(&s).ok()))
    }

    pub fn set_item_calc(&self, item_id: i64, c: &ItemCalc) -> DbResult<()> {
        let json = serde_json::to_string(c).map_err(err)?;
        self.c().execute("UPDATE order_items SET calc = ?2 WHERE id = ?1", params![item_id, json]).map_err(err)?;
        Ok(())
    }

    /// Working time in the cost of the positions of an order, for all pieces: (position, €).
    pub fn order_labor(&self, order_id: i64) -> DbResult<Vec<(i64, f64)>> {
        let sql = format!("SELECT id, calc, labor, cost, quantity, order_id FROM order_items WHERE order_id {IN_LIST}");
        self.select_of(Of::Order, "order_labor", order_id, &sql, |r| {
            let (calc, labor, cost): (String, f64, f64) = (r.get(1)?, r.get(2)?, r.get(3)?);
            let labor = serde_json::from_str::<ItemCalc>(&calc).map_or(labor.min(cost), |c| c.labor_in(cost));
            Ok((r.get(0)?, labor * r.get::<_, f64>(4)?))
        })
    }

    /// Remembers how much of the cost of a position is working time, as its article has it now.
    pub fn set_item_labor(&self, item_id: i64, a: crate::article_prints::Ware) -> DbResult<()> {
        let Some(c) = self.ware_calc(a)? else { return Ok(()) };
        let (cost, pieces): (f64, i64) = self.c().query_row("SELECT cost, pieces FROM order_items WHERE id = ?1", params![item_id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        let n = pieces.max(1) as f64;
        self.c().execute("UPDATE order_items SET labor = ?2 WHERE id = ?1", params![item_id, c.labor_in(cost / n) * n]).map_err(err)?;
        Ok(())
    }

    /// Stores the calculation with a fresh result.
    pub fn save_item_calc(&self, item_id: i64, mut c: ItemCalc) -> DbResult<ItemCalc> {
        c.quantity = c.quantity.max(1);
        c.result = Some(compute(self, &c));
        self.set_item_calc(item_id, &c)?;
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput};

    #[test]
    fn stored_apart_and_recalculated() {
        let db = Db::open_memory();
        let o = db.create_order(&OrderInput { title: "Test".into(), ..Default::default() }).unwrap();
        let id = db.add_item(o, &ItemInput { description: "Druck".into(), quantity: Some(2.0), unit_price: 9.0, cost: 3.0, ..Default::default() }).unwrap();
        assert!(db.item_calc(id).unwrap().is_none());
        let c = ItemCalc {
            hours: 3.0,
            quantity: 2,
            filaments: vec![Filament { label: "PLA Schwarz".into(), grams: 80.0, price_per_kg: 20.0, ..Default::default() }],
            labor_minutes: 15.0,
            channel: "direkt".into(),
            ..Default::default()
        };
        let saved = db.save_item_calc(id, c.clone()).unwrap();
        let r = saved.result.clone().unwrap();
        assert!((r.filament - 1.6).abs() < 1e-9 && r.fee == 0.0);
        assert_eq!(r.price, round2(r.price_per_piece * 2.0));
        let back = db.item_calc(id).unwrap().unwrap();
        assert_eq!((back.hours, back.filaments.clone(), back.result.map(|r| r.price)), (saved.hours, saved.filaments.clone(), Some(r.price)));
        // on eBay the fee goes on top, the cost stays
        let e = compute(&db, &ItemCalc { channel: "ebay".into(), shipping: 4.0, ..c.clone() });
        assert!(e.price > r.price && e.fee > 0.0);
        assert!((e.cost_per_piece - r.cost_per_piece).abs() < 1e-9);
        // the position the quote and invoice show knows nothing of it
        let item = db.items(o).unwrap().remove(0);
        assert!(!serde_json::to_string(&item).unwrap().contains("filament"));
    }
}
