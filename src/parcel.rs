//! How big and heavy the parcel of an order gets, to choose a shipping method it fits. The pieces
//! come from the estimate, the slicer and the 3D model. The box around them is guessed, so what
//! Layra says about a parcel is a hint for the owner and nothing more.

use crate::db::{Db, DbResult};
use crate::item_calc::ItemCalc;
use crate::shipping::ShippingMethod;
use crate::sql::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use tokio::sync::Notify;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    // sizes of the parts in the file, "" = not measured yet
    ("product_models", "parts", "TEXT NOT NULL DEFAULT ''"),
    // limits of a shipping method, 0 = as known for its name
    ("shipping_methods", "max_g", "REAL NOT NULL DEFAULT 0"),
    ("shipping_methods", "max_l", "REAL NOT NULL DEFAULT 0"),
    ("shipping_methods", "max_w", "REAL NOT NULL DEFAULT 0"),
    ("shipping_methods", "max_h", "REAL NOT NULL DEFAULT 0"),
];

/// In cm, the longest side first.
type Size = [f64; 3];

/// What a shipping method takes. None = not known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Limits {
    pub grams: Option<f64>,
    pub size: Option<Size>,
}

/// Postage of DHL.
#[derive(Debug, PartialEq, Serialize)]
pub struct Postage {
    pub name: &'static str,
    /// eBay shipping service.
    pub service: &'static str,
    /// Bought online.
    pub price: f64,
    pub grams: f64,
    pub size: Size,
}

const fn dhl(name: &'static str, service: &'static str, price: f64, grams: f64, size: Size) -> Postage {
    Postage { name, service, price, grams, size }
}

/// From January 2027 (deutschepost.de/de/a/aenderungen2027.html). A Päckchen M then takes 1 kg
/// instead of 2. The cheapest goes first.
pub const DHL: &[Postage] = &[
    dhl("DHL Päckchen S", "DE_DHLPackchen", 4.49, 1000.0, [35.0, 25.0, 5.0]),
    dhl("DHL Päckchen M", "DE_DHLPackchen", 5.19, 1000.0, [60.0, 30.0, 15.0]),
    dhl("DHL Paket 2 kg", "DE_DHLPaket", 6.19, 2000.0, [60.0, 30.0, 15.0]),
    dhl("DHL Paket 5 kg", "DE_DHLPaket", 7.69, 5000.0, [120.0, 60.0, 60.0]),
    dhl("DHL Paket 10 kg", "DE_DHLPaket", 11.49, 10_000.0, [120.0, 60.0, 60.0]),
    dhl("DHL Paket 20 kg", "DE_DHLPaket", 19.99, 20_000.0, [120.0, 60.0, 60.0]),
    dhl("DHL Paket 31,5 kg", "DE_DHLPaket", 24.99, 31_500.0, [120.0, 60.0, 60.0]),
];

/// Limits a method has by its name ("DHL Päckchen M", "Paket bis 2 kg").
pub fn known(name: &str) -> Limits {
    let n = name.to_lowercase().replace("paeckchen", "päckchen").replace("packchen", "päckchen");
    if ["hermes", "dpd", "gls", "ups", "fedex", "abhol"].iter().any(|c| n.contains(c)) {
        return Limits::default();
    }
    let word = |w: &str| n.split(|c: char| !c.is_alphanumeric()).any(|x| x == w);
    let product = if n.contains("päckchen") {
        DHL.iter().find(|p| p.name.ends_with(if word("s") { " S" } else { " M" }))
    } else if n.contains("paket") {
        let digits: String = n.split("kg").next().unwrap_or("").trim_end().chars().rev().take_while(|c| c.is_ascii_digit() || matches!(c, ',' | '.')).collect();
        let kg: Option<f64> = digits.chars().rev().collect::<String>().replace(',', ".").parse().ok().filter(|_| n.contains("kg"));
        let Some(kg) = kg else {
            // the price depends on the weight, so without one only the size is known
            return Limits { grams: None, size: DHL.last().map(|p| p.size) };
        };
        DHL.iter().find(|p| p.name.contains("Paket") && p.grams >= kg * 1000.0)
    } else {
        None
    };
    product.map_or_else(Limits::default, |p| Limits { grams: Some(p.grams), size: Some(p.size) })
}

fn sorted(mut s: Size) -> Size {
    s.sort_by(|a, b| b.total_cmp(a));
    s
}

/// Limits of a method: those the owner put in, else the ones known for its name.
pub fn limits(name: &str, max_g: f64, max_size: Size) -> Limits {
    let k = known(name);
    Limits {
        grams: if max_g > 0.0 { Some(max_g) } else { k.grams },
        size: if max_size.iter().all(|v| *v > 0.0) { Some(sorted(max_size)) } else { k.size },
    }
}

// ---------- packing ----------

/// Equal pieces of a parcel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Goods {
    pub mm: [f64; 3],
    pub count: u32,
}

/// What goes into a parcel, as far as it is known.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Load {
    pub grams: f64,
    pub goods: Vec<Goods>,
    /// The weight of everything is known.
    pub weighed: bool,
    /// The size of everything is known.
    pub measured: bool,
}

impl Load {
    fn nothing() -> Self {
        Self { weighed: true, measured: true, ..Default::default() }
    }

    fn add(&mut self, grams: Option<f64>, goods: Option<Vec<Goods>>) {
        match grams.filter(|g| *g > 0.0) {
            Some(g) => self.grams += g,
            None => self.weighed = false,
        }
        match goods.filter(|g| !g.is_empty()) {
            Some(g) => self.goods.extend(g),
            None => self.measured = false,
        }
    }

    /// One position whose weight and size are known.
    #[cfg(test)]
    pub fn of(grams: f64, mm: [f64; 3], count: u32) -> Self {
        Self::of_all([(grams, mm, count)])
    }

    /// Positions whose weight and size are known (shop request).
    pub fn of_all(positions: impl IntoIterator<Item = (f64, [f64; 3], u32)>) -> Self {
        let mut l = Self::nothing();
        for (grams, mm, count) in positions {
            l.add(Some(grams), whole(mm, count));
        }
        l
    }
}

fn whole(mm: [f64; 3], count: u32) -> Option<Vec<Goods>> {
    mm.iter().all(|v| v.is_finite() && *v > 0.0).then(|| vec![Goods { mm, count: count.max(1) }])
}

/// Padding and cardboard on both sides together (cm): along the longest, the middle and the
/// shortest side.
const AROUND: Size = [3.0, 3.0, 2.0];
/// Paper between two pieces (cm).
const BETWEEN: f64 = 0.4;
/// Packaging of goods whose size is not known (g).
const PACKAGING: f64 = 150.0;

fn surface(s: &Size) -> f64 {
    2.0 * (s[0] * s[1] + s[0] * s[2] + s[1] * s[2])
}

/// Box and paper: corrugated board has about 0.05 g/cm², a part of it is double (g).
fn packaging(outer: &Size) -> f64 {
    40.0 + 0.06 * surface(outer)
}

/// Every block the pieces make when all of them lie the same way.
fn blocks(g: &Goods) -> Vec<Size> {
    let n = g.count.clamp(1, 10_000) as usize;
    let side = |k: usize, mm: f64| k as f64 * (mm / 10.0 + BETWEEN) - BETWEEN;
    let mut out = Vec::new();
    for x in 1..=n {
        for y in 1..=n.div_ceil(x) {
            let z = n.div_ceil(x * y);
            out.push(sorted([side(x, g.mm[0]), side(y, g.mm[1]), side(z, g.mm[2])]));
        }
    }
    out
}

/// Shapes of a block that are kept while different pieces are put together.
const SHAPES: usize = 16;

/// The most compact and the flattest of the shapes, without those that are bigger than another one
/// on every side.
fn best_shapes(mut all: Vec<Size>) -> Vec<Size> {
    all.sort_by(|a, b| surface(a).total_cmp(&surface(b)));
    all.dedup();
    let mut out: Vec<Size> = Vec::new();
    for flat in [false, true] {
        if flat {
            all.sort_by(|a, b| a[2].total_cmp(&b[2]).then(surface(a).total_cmp(&surface(b))));
        }
        let mut left = SHAPES;
        for s in &all {
            if left == 0 {
                break;
            }
            if !out.iter().any(|o| (0..3).all(|i| o[i] <= s[i] + 1e-9)) {
                out.push(*s);
                left -= 1;
            }
        }
    }
    out
}

/// Every way to lay a block next to or on top of another one.
fn joined(a: &Size, b: &Size) -> impl Iterator<Item = Size> {
    let (a, b) = (*a, *b);
    const TURNS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    TURNS.into_iter().flat_map(move |t| {
        (0..3).map(move |side| {
            let b = t.map(|i| b[i]);
            sorted([0, 1, 2].map(|i| if i == side { a[i] + BETWEEN + b[i] } else { a[i].max(b[i]) }))
        })
    })
}

/// Different pieces next to and on top of each other: the two smallest blocks become one, until a
/// single one is left. None if it gets too big.
fn arrange(kinds: &[Vec<Size>], inside: impl Fn(&Size) -> bool) -> Option<Size> {
    let shapes = |all: Vec<Size>| Some(best_shapes(all.into_iter().filter(|b| inside(b)).collect())).filter(|l| !l.is_empty());
    let mut left: Vec<Vec<Size>> = kinds.iter().map(|k| shapes(k.clone())).collect::<Option<_>>()?;
    let volume = |k: &Vec<Size>| k.iter().map(|s| s.iter().product::<f64>()).fold(f64::MAX, f64::min);
    while left.len() > 1 {
        left.sort_by(|a, b| volume(b).total_cmp(&volume(a)));
        let (a, b) = (left.pop()?, left.pop()?);
        left.push(shapes(a.iter().flat_map(|a| b.iter().flat_map(move |b| joined(a, b))).collect())?);
    }
    left.pop()?.into_iter().min_by(|a, b| surface(a).total_cmp(&surface(b)))
}

/// Smallest parcel within `max`, None if the goods do not fit. Each kind of piece is a block of
/// its own.
fn pack(kinds: &[Vec<Size>], max: Option<Size>) -> Option<Size> {
    let inside = |b: &Size| max.is_none_or(|m| (0..3).all(|i| b[i] + AROUND[i] <= m[i]));
    let stacked = |flat: bool| {
        let mut all: Size = [0.0; 3];
        for blocks in kinds {
            let by = |b: &Size| if flat { b[2] } else { surface(b) };
            let b = blocks.iter().filter(|b| inside(b)).min_by(|a, b| by(a).total_cmp(&by(b)))?;
            all = [all[0].max(b[0]), all[1].max(b[1]), all[2] + b[2]];
        }
        let all = sorted(all);
        inside(&all).then_some(all)
    };
    // compact or flat blocks, all on top of each other or side by side, whatever makes the smaller parcel
    let mixed = if kinds.len() > 1 { arrange(kinds, inside) } else { None };
    let best = [stacked(false), stacked(true), mixed].into_iter().flatten().min_by(|a, b| surface(a).total_cmp(&surface(b)))?;
    Some([0, 1, 2].map(|i| best[i] + AROUND[i]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fit {
    Yes,
    Heavy,
    Large,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Parcel {
    grams: f64,
    size: Option<Size>,
}

/// The goods of a load, ready to be tried with several methods.
struct Packer<'a> {
    load: &'a Load,
    kinds: Vec<Vec<Size>>,
}

impl<'a> Packer<'a> {
    fn new(load: &'a Load) -> Self {
        Self { load, kinds: load.goods.iter().map(blocks).collect() }
    }

    /// The parcel within the limits, or the one it takes and why it does not fit.
    fn fit(&self, max: &Limits) -> (Fit, Parcel) {
        let within = pack(&self.kinds, max.size);
        let size = within.or_else(|| pack(&self.kinds, None)).filter(|_| !self.kinds.is_empty());
        let grams = self.load.grams + size.filter(|_| self.load.measured).map_or(PACKAGING, |s| packaging(&s));
        let fit = if within.is_none() {
            Fit::Large
        } else if self.load.grams > 0.0 && max.grams.is_some_and(|m| grams > m) {
            Fit::Heavy
        } else {
            Fit::Yes
        };
        (fit, Parcel { grams, size })
    }

    /// The cheapest of the methods that fit.
    fn cheapest<'m>(&self, methods: &'m [ShippingMethod]) -> Option<&'m ShippingMethod> {
        methods.iter().filter(|m| self.fit(&m.limits).0 == Fit::Yes).min_by(|a, b| a.price.total_cmp(&b.price))
    }
}

/// Which boxes (inner size in cm, however it is turned) take a load. None if nobody knows how
/// big the goods are.
pub fn fits_into(load: &Load, boxes: &[Size]) -> Vec<Option<bool>> {
    let p = Packer::new(load);
    let known = load.measured && !load.goods.is_empty();
    boxes.iter().map(|b| known.then(|| pack(&p.kinds, Some(sorted(*b))).is_some())).collect()
}

// ---------- what is in an order ----------

/// Sizes of the parts of one piece of an article, from the file of its model. A file with several
/// pieces on the plate shows each of them.
fn per_piece(parts: &[Goods], pieces: u32, quantity: u32) -> Option<Vec<Goods>> {
    let pieces = pieces.max(1);
    (!parts.is_empty()).then(|| parts.iter().map(|p| Goods { mm: p.mm, count: p.count.div_ceil(pieces).max(1) * quantity.max(1) }).collect())
}

/// Equal parts together, however they are turned. A file with thousands of parts is no article.
pub fn grouped(parts: &[[f64; 3]]) -> Vec<Goods> {
    let mut out: Vec<Goods> = Vec::new();
    if parts.len() > 2000 {
        return out;
    }
    for p in parts {
        let mm = sorted(*p);
        match out.iter_mut().find(|g| (0..3).all(|i| (g.mm[i] - mm[i]).abs() < 0.5)) {
            Some(g) => g.count += 1,
            None => out.push(Goods { mm, count: 1 }),
        }
    }
    out
}

/// `quantity` pieces of an article: what its print takes and the parts of its model.
pub fn article_load(calc: Option<&ItemCalc>, parts: &[Goods], quantity: u32) -> Load {
    let pieces = calc.map_or(1, |c| c.quantity.max(1));
    // more prints than parts: the model shows only some of them
    let complete = calc.is_none_or(|c| parts.iter().map(|p| p.count).sum::<u32>() >= c.prints);
    let parts = if complete { parts } else { &[] };
    let grams = calc.map(|c| c.filaments.iter().map(|f| f.grams).sum::<f64>() / pieces as f64 * quantity.max(1) as f64);
    let mut l = Load::nothing();
    l.add(grams, per_piece(parts, pieces, quantity));
    l
}

impl Db {
    pub fn product_parts(&self, product_id: i64) -> DbResult<Vec<Goods>> {
        let rows = self.c().query_all("SELECT parts FROM product_models WHERE product_id = ?1", params![product_id]).map_err(err)?;
        let raw: String = rows.first().map(|r| r.get(0)).transpose().map_err(err)?.unwrap_or_default();
        Ok(serde_json::from_str(&raw).unwrap_or_default())
    }

    /// Sizes of the parts of one piece. A variant with a model of its own knows them from its calculation.
    pub(crate) fn ware_parts(&self, a: crate::article_prints::Ware) -> DbResult<Vec<Goods>> {
        if self.printed_ware(a)?.1.is_none() {
            return self.product_parts(a.0);
        }
        let size = self.ware_calc(a)?.map_or([0.0; 3], |c| c.size_mm);
        Ok(if size.iter().all(|s| *s > 0.0) { grouped(&[size]) } else { Vec::new() })
    }

    fn set_product_parts(&self, product_id: i64, parts: &[Goods]) -> DbResult<()> {
        let json = serde_json::to_string(parts).map_err(err)?;
        self.c().execute("UPDATE product_models SET parts = ?2 WHERE product_id = ?1", params![product_id, json]).map_err(err)?;
        Ok(())
    }

    fn unmeasured_model(&self) -> DbResult<Option<i64>> {
        let rows = self.c().query_all("SELECT product_id FROM product_models WHERE parts = '' ORDER BY product_id LIMIT 1", []).map_err(err)?;
        rows.first().map(|r| r.get(0)).transpose().map_err(err)
    }

    /// Weight and size of everything an order sends.
    pub fn order_load(&self, order_id: i64) -> DbResult<Load> {
        let calcs = self.order_calcs(order_id)?;
        let mut l = Load::nothing();
        for i in self.items(order_id)?.iter().filter(|i| !i.discount && !crate::discounts::is_shipping(&i.description)) {
            let quantity = i.quantity.ceil().clamp(1.0, 10_000.0) as u32;
            let of = match i.product_id {
                Some(p) => article_load(self.ware_calc((p, i.variant_id))?.as_ref(), &self.ware_parts((p, i.variant_id))?, quantity),
                None => {
                    let c = calcs.iter().find(|(id, _)| *id == i.id).map(|(_, c)| c);
                    let mut l = article_load(c, &[], quantity);
                    if let Some(g) = c.and_then(|c| whole(c.size_mm, quantity)) {
                        (l.goods, l.measured) = (g, true);
                    }
                    l
                }
            };
            l.grams += of.grams;
            l.goods.extend(of.goods);
            l.weighed &= of.weighed;
            l.measured &= of.measured;
        }
        Ok(l)
    }

    /// Methods to choose from.
    fn open_methods(&self) -> DbResult<Vec<ShippingMethod>> {
        Ok(self.shipping_methods()?.into_iter().filter(|m| !m.archived && m.price > 0.0).collect())
    }

    /// The cheapest method the buyer pays that the load fits, else the one that takes the most.
    pub fn method_for(&self, load: &Load) -> Option<ShippingMethod> {
        let methods = self.open_methods().ok()?;
        let room = |m: &ShippingMethod| m.limits.grams.unwrap_or(f64::MAX).min(1e6) * m.limits.size.map_or(1e6, |s| s.iter().product());
        let p = Packer::new(load);
        p.cheapest(&methods).or_else(|| methods.iter().max_by(|a, b| room(a).total_cmp(&room(b)))).cloned()
    }

    /// What the buyer pays for shipping, None if the load fits no method.
    pub fn shipping_price(&self, load: &Load) -> Option<f64> {
        Packer::new(load).cheapest(&self.open_methods().ok()?).map(|m| m.price)
    }
}

// ---------- advice ----------

/// What Layra says about a parcel.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Advice {
    /// "etwa 640 g mit Verpackung, 24 × 16 × 9 cm", empty if the weight is not known.
    pub parcel: String,
    /// Weight and size of everything in it are known.
    pub known: bool,
    /// The cheapest method that fits.
    pub suggested: Option<i64>,
    /// Postage that takes the parcel, if no method does.
    pub postage: Option<&'static Postage>,
    /// Methods the parcel does not fit and why, by their id.
    pub unfit: BTreeMap<i64, String>,
}

/// "640 g", "1,24 kg"
fn weight(g: f64) -> String {
    let g = (g / 10.0).ceil() * 10.0;
    if g < 1000.0 {
        return format!("{g} g");
    }
    let kg = crate::mail::number(g / 1000.0, 2);
    format!("{} kg", kg.trim_end_matches('0').trim_end_matches(','))
}

fn size(s: &Size) -> String {
    let [l, w, h] = s.map(|v| crate::mail::number(v.ceil(), 0));
    format!("{l} × {w} × {h} cm")
}

/// Which shipping methods a load fits. `chosen`: also this one, if it is archived or free.
pub fn advise(db: &Db, load: &Load, chosen: Option<i64>) -> DbResult<Advice> {
    if load.grams <= 0.0 && load.goods.is_empty() {
        return Ok(Advice::default());
    }
    let open = db.open_methods()?;
    let p = Packer::new(load);
    let best = p.cheapest(&open);
    let takes = |d: &&Postage| p.fit(&Limits { grams: Some(d.grams), size: Some(d.size) }).0 == Fit::Yes;
    let postage = if best.is_none() { DHL.iter().find(takes) } else { None };
    let mut a = Advice { known: load.weighed && load.measured, suggested: best.map(|m| m.id), postage, ..Default::default() };
    for m in db.shipping_methods()?.iter().filter(|m| !m.archived || Some(m.id) == chosen) {
        let (fit, parcel) = p.fit(&m.limits);
        let why = match (fit, m.limits.grams, m.limits.size) {
            (Fit::Heavy, Some(max), _) => format!("Zu schwer für {}: Das Paket wiegt etwa {}, erlaubt sind {}.", m.name, weight(parcel.grams), weight(max)),
            (Fit::Large, _, Some(max)) => format!("Zu groß für {}: Das Paket braucht etwa {}, erlaubt sind {}.", m.name, size(&parcel.size.unwrap_or_default()), size(&max)),
            _ => continue,
        };
        a.unfit.insert(m.id, why);
    }
    let parcel = p.fit(&best.map(|m| m.limits).unwrap_or_default()).1;
    if load.weighed {
        a.parcel = format!("etwa {} mit Verpackung", weight(parcel.grams));
        if let Some(s) = parcel.size.filter(|_| load.measured) {
            a.parcel += &format!(", {}", size(&s));
        }
    }
    Ok(a)
}

/// A model of an article is new or changed.
pub static MODEL_CHANGED: LazyLock<Notify> = LazyLock::new(Notify::new);

/// Measures the models of articles, those from before this was needed, too.
pub async fn run(db: Arc<Db>) {
    loop {
        while let Ok(Some(id)) = db.unmeasured_model() {
            let parts = match db.product_model_file(id) {
                Ok(Some((name, _, data))) => crate::preview::parts_async(name, data).await.unwrap_or_default(),
                _ => Vec::new(),
            };
            if let Err(e) = db.set_product_parts(id, &grouped(&parts)) {
                tracing::warn!("Modell von Artikel {id} nicht vermessen: {e}");
                break;
            }
        }
        MODEL_CHANGED.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_calc::Filament;
    use crate::orders::{ItemInput, OrderInput, ProductInput};
    use crate::shipping::ShippingInput;

    fn method(db: &Db, name: &str, price: f64) -> i64 {
        db.create_shipping_method(&ShippingInput { name: name.into(), price, ..Default::default() }).unwrap()
    }

    fn calc(grams: f64, quantity: u32) -> ItemCalc {
        ItemCalc { quantity, filaments: vec![Filament { grams, ..Default::default() }], ..Default::default() }
    }

    #[test]
    fn limits_by_name() {
        let of = |n: &str| known(n).grams;
        assert_eq!(known("DHL Päckchen M"), Limits { grams: Some(1000.0), size: Some([60.0, 30.0, 15.0]) });
        assert_eq!(known("Paeckchen (S)").size, Some([35.0, 25.0, 5.0]));
        assert_eq!((of("DHL Päckchen"), of("DHL Paket 2 kg"), of("Paket bis 5kg"), of("DHL Paket 31,5 kg")), (Some(1000.0), Some(2000.0), Some(5000.0), Some(31_500.0)));
        assert_eq!(known("DHL Paket"), Limits { grams: None, size: Some([120.0, 60.0, 60.0]) }, "the weight depends on the price");
        assert_eq!((known("Hermes Päckchen"), known("Abholung"), known("Großbrief")), Default::default());
        // what the owner puts in goes first
        assert_eq!(limits("DHL Päckchen M", 800.0, [20.0, 40.0, 10.0]), Limits { grams: Some(800.0), size: Some([40.0, 20.0, 10.0]) });
        assert_eq!(limits("Großbrief", 0.0, [0.0; 3]), Limits::default());
    }

    #[test]
    fn packs_pieces() {
        let outer = |mm: [f64; 3], count: u32, max: Option<Size>| pack(&[blocks(&Goods { mm, count })], max);
        assert_eq!(outer([60.0, 80.0, 40.0], 1, None), Some([11.0, 9.0, 6.0]));
        // flat ones lie on top of each other
        let s = outer([100.0, 100.0, 5.0], 20, None).unwrap();
        assert!(s[2] > 11.0 && s[0] < 22.0, "{s:?}");
        // the same in a flat box
        let flat = outer([100.0, 100.0, 5.0], 20, Some([60.0, 30.0, 8.0])).unwrap();
        assert!(flat[2] <= 8.0 && flat[1] <= 30.0, "{flat:?}");
        assert_eq!(outer([610.0, 20.0, 20.0], 1, Some([60.0, 30.0, 15.0])), None);
        assert_eq!(outer([310.0, 160.0, 80.0], 2, Some([60.0, 30.0, 15.0])), None, "half of it is not enough");
        // different things in one parcel
        let two = [blocks(&Goods { mm: [200.0, 100.0, 50.0], count: 1 }), blocks(&Goods { mm: [50.0, 50.0, 30.0], count: 2 })];
        assert_eq!(pack(&two, None).map(|s| s.map(f64::round)), Some([26.0, 13.0, 7.0]), "side by side");
        // ten different flat things lie side by side: one over the other would be 21 cm high
        let ten: Vec<_> = (0..10).map(|i| blocks(&Goods { mm: [50.0 + i as f64, 40.0, 20.0], count: 1 })).collect();
        let s = pack(&ten, Some([35.0, 25.0, 5.0])).unwrap();
        assert!(s[2] <= 5.0, "{s:?}");
        assert_eq!(pack(&ten, Some([25.0, 15.0, 5.0])), None, "too small for all of them");
        // many small ones are quick
        assert!(outer([20.0, 20.0, 20.0], 10_000, Some([120.0, 60.0, 60.0])).is_some());
        assert!(outer([40.0, 40.0, 40.0], 10_000, Some([120.0, 60.0, 60.0])).is_none());
    }

    #[test]
    fn cheapest_method_that_fits() {
        let db = Db::open_memory();
        assert!(db.method_for(&Load::default()).is_none());
        let (paket, m, pick_up) = (method(&db, "DHL Paket 2 kg", 6.19), method(&db, "DHL Päckchen M", 5.19), method(&db, "Abholung", 0.0));
        let of = |l: &Load| db.method_for(l).unwrap().id;
        assert_eq!(of(&Load::default()), m, "nothing known: the cheapest that costs something");
        assert_eq!(of(&Load::of(700.0, [150.0, 100.0, 80.0], 1)), m);
        assert_eq!(of(&Load::of(950.0, [150.0, 100.0, 80.0], 1)), paket, "too heavy with its box");
        let huge = Load::of(400.0, [500.0, 300.0, 200.0], 1);
        assert_eq!(of(&huge), paket, "nothing fits: the biggest there is");
        assert_eq!((db.shipping_price(&huge), db.shipping_price(&Load::of(950.0, [150.0, 100.0, 80.0], 1))), (None, Some(6.19)));
        let a = advise(&db, &huge, None).unwrap();
        assert_eq!((a.suggested, a.unfit.len(), a.postage.map(|p| p.name)), (None, 2, Some("DHL Paket 5 kg")));
        assert_eq!(a.unfit[&m], "Zu groß für DHL Päckchen M: Das Paket braucht etwa 53 × 33 × 22 cm, erlaubt sind 60 × 30 × 15 cm.");
        let a = advise(&db, &Load::of(1300.0, [150.0, 100.0, 80.0], 1), Some(pick_up)).unwrap();
        assert_eq!((a.suggested, a.postage, a.unfit[&m].as_str()), (Some(paket), None, "Zu schwer für DHL Päckchen M: Das Paket wiegt etwa 1,41 kg, erlaubt sind 1 kg."));
        assert_eq!(a.parcel, "etwa 1,41 kg mit Verpackung, 18 × 13 × 10 cm");
    }

    #[test]
    fn load_of_an_order() {
        let db = Db::open_memory();
        let m = method(&db, "DHL Päckchen M", 5.19);
        let o = db.create_order(&OrderInput { title: "Test".into(), ..Default::default() }).unwrap();
        assert_eq!(advise(&db, &db.order_load(o).unwrap(), None).unwrap(), Advice::default(), "nothing in it");
        let lamp = db.create_product(&ProductInput { name: "Lampe".into(), price: 9.0, ..Default::default() }).unwrap();
        db.set_product_calc(lamp, &calc(800.0, 2)).unwrap();
        db.add_product_item(o, lamp, 2.0, None).unwrap();
        let part = db.add_item(o, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(2.0), ..Default::default() }).unwrap();
        db.set_order_shipping_item(o, m).unwrap();
        // the weight of the part is missing, but the lamps alone are not too heavy
        let l = db.order_load(o).unwrap();
        assert_eq!((l.grams, l.weighed, l.measured), (800.0, false, false));
        let a = advise(&db, &l, Some(m)).unwrap();
        assert_eq!((a.parcel.as_str(), a.known, a.unfit.len()), ("", false, 0));
        db.set_item_calc(part, &ItemCalc { size_mm: [80.0, 60.0, 40.0], ..calc(300.0, 2) }).unwrap();
        let l = db.order_load(o).unwrap();
        assert_eq!((l.grams, l.weighed, l.goods.len()), (1100.0, true, 1));
        assert!(advise(&db, &l, Some(m)).unwrap().unfit[&m].contains("1,25 kg"));
        // a plate with four equal parts gives two lamps
        db.set_product_model(lamp, "lampe.3mf", "model/3mf", b"PK", b"png").unwrap();
        assert_eq!(db.unmeasured_model().unwrap(), Some(lamp));
        db.set_product_parts(lamp, &grouped(&[[100.0, 100.0, 90.0], [90.0, 100.0, 100.0], [100.0, 100.0, 90.2], [100.0, 100.0, 90.0]])).unwrap();
        assert_eq!(db.unmeasured_model().unwrap(), None);
        let l = db.order_load(o).unwrap();
        assert_eq!((l.measured, l.goods[0].count, l.goods[1].count), (true, 4, 2));
    }

    #[test]
    fn single_model_of_a_print_with_several_pieces() {
        let parts = [Goods { mm: [50.0, 50.0, 10.0], count: 1 }];
        let l = article_load(Some(&calc(80.0, 4)), &parts, 3);
        assert_eq!((l.grams, l.goods[0].count), (60.0, 3));
        // two prints, but a model of one part only
        let l = article_load(Some(&ItemCalc { prints: 2, ..calc(80.0, 1) }), &parts, 1);
        assert_eq!((l.grams, l.weighed, l.measured), (80.0, true, false));
    }
}
