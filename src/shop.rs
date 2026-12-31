//! Shop connection: options and non-binding price estimates for custom 3D prints, and
//! requests from the shop that become orders with the status "anfrage".

use crate::calc::{self, CalcFilament, CalcRequest};
use crate::db::{Db, Material, Spool};
use crate::orders::round2;
use crate::shop_colors::ShopColor;
use serde::{Deserialize, Serialize};

/// A print quality offered in the shop.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Quality {
    pub key: String,
    pub name: String,
    pub name_en: String,
    pub layer_mm: f64,
    pub infill_pct: f64,
    /// Throughput of the printer at this quality in grams per hour (for the print time).
    pub speed_g_h: f64,
    /// Follow the throughput learned from finished prints (see `throughput`); off = `speed_g_h` as set.
    pub learn: bool,
    /// Percent on top of the price, a discount if negative. None in settings from before 2.98.0,
    /// see `default_surcharge`.
    pub surcharge_pct: Option<f64>,
}

impl Default for Quality {
    fn default() -> Self {
        Self {
            key: String::new(),
            name: String::new(),
            name_en: String::new(),
            layer_mm: 0.2,
            infill_pct: 15.0,
            speed_g_h: 14.0,
            learn: true,
            surcharge_pct: None,
        }
    }
}

/// Material, power and wear hardly tell a fine print from a rough one, but it blocks the printer
/// two to three times as long.
fn default_surcharge(key: &str) -> f64 {
    match key {
        "draft" => -10.0,
        "fine" => 25.0,
        _ => 0.0,
    }
}

fn q(key: &str, name: &str, name_en: &str, layer_mm: f64, infill_pct: f64, speed_g_h: f64) -> Quality {
    let surcharge_pct = Some(default_surcharge(key));
    Quality { key: key.into(), name: name.into(), name_en: name_en.into(), layer_mm, infill_pct, speed_g_h, learn: true, surcharge_pct }
}

/// Settings of the shop connection (Einstellungen → Shop-Anbindung).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShopSettings {
    /// Bearer token of the shop; empty = shop API off.
    pub token: String,
    /// Address under which Layra reaches the shop, may be an internal one. For the status display Layra asks its health.php.
    pub url: String,
    /// Address the customers open (https), for the link in their mails; empty = `url`.
    pub public_url: String,
    /// A color is in stock with a spool that has at least this much left. Without a list of
    /// colors only those are offered.
    pub min_stock_g: f64,
    /// Work per request (preparing, slicing, packing) in minutes, the first piece and plate included.
    pub labor_minutes: f64,
    /// Work for the second piece (taking it off, cleaning, checking) in minutes; every further one
    /// goes faster, see `piece_work`.
    pub piece_minutes: f64,
    /// Work for every further print plate (clearing the bed, starting the next print) in minutes.
    pub plate_minutes: f64,
    /// Most pieces a customer can ask for in one request.
    pub max_quantity: u32,
    /// Lowest price of a request.
    pub min_price: f64,
    /// Surcharge per request for every color after the first (purge waste and time of the color changes).
    pub color_fee: f64,
    /// Price range shown to the customer: ± this percentage.
    pub spread_pct: f64,
    /// Largest part that fits the printers (x, y, z in mm).
    pub max_size_mm: [f64; 3],
    /// Wall thickness (perimeters, top and bottom) for the weight estimate.
    pub wall_mm: f64,
    /// Price per kg if no spool of the material has a price.
    pub fallback_price_kg: f64,
    pub qualities: Vec<Quality>,
}

impl ShopSettings {
    /// Page of the shop where the customer sees how far a request is, None without an address that customers can open.
    pub fn status_url(&self, number: &str) -> Option<String> {
        self.public_page(&format!("/status.php?nr={number}"))
    }

    /// A page of the shop under the address that everybody can open.
    pub fn public_page(&self, path: &str) -> Option<String> {
        let url = if self.public_url.is_empty() { &self.url } else { &self.public_url };
        let url = url.trim().trim_end_matches('/');
        url.starts_with("https://").then(|| format!("{url}{path}"))
    }
}

impl Default for ShopSettings {
    fn default() -> Self {
        Self {
            token: String::new(),
            url: String::new(),
            public_url: String::new(),
            min_stock_g: 100.0,
            labor_minutes: 15.0,
            piece_minutes: 15.0,
            plate_minutes: 5.0,
            max_quantity: 500,
            min_price: 5.0,
            color_fee: 0.5,
            spread_pct: 15.0,
            max_size_mm: [270.0, 270.0, 270.0],
            wall_mm: 1.2,
            fallback_price_kg: 25.0,
            qualities: vec![
                q("draft", "Entwurf", "Draft", 0.28, 10.0, 20.0),
                q("standard", "Standard", "Standard", 0.2, 15.0, 14.0),
                q("fine", "Fein", "Fine", 0.12, 15.0, 8.0),
                q("strong", "Stabil", "Strong", 0.2, 40.0, 12.0),
            ],
        }
    }
}

impl Db {
    pub fn shop_settings(&self) -> ShopSettings {
        let mut s: ShopSettings = self.setting_json("shop").unwrap_or_default();
        for q in &mut s.qualities {
            q.surcharge_pct.get_or_insert(default_surcharge(&q.key));
        }
        s
    }

    pub fn save_shop_settings(&self, s: &ShopSettings) -> Result<(), String> {
        if s.qualities.is_empty() || s.qualities.iter().any(|q| q.key.trim().is_empty() || q.speed_g_h <= 0.0) {
            return Err("Jede Qualität braucht einen Schlüssel und einen Durchsatz über 0 g/h".into());
        }
        if s.max_size_mm.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            return Err("Ungültige maximale Größe".into());
        }
        if !(1..=MAX_QUANTITY).contains(&s.max_quantity) {
            return Err(format!("Die höchste Stückzahl muss zwischen 1 und {MAX_QUANTITY} liegen"));
        }
        let public = s.public_url.trim();
        let public_url = if public.is_empty() || public.contains("://") { public.to_string() } else { format!("https://{public}") };
        if !public_url.is_empty() && !public_url.starts_with("https://") {
            return Err("Die öffentliche Shop-Adresse muss mit https:// anfangen, sonst warnt der Browser den Kunden".into());
        }
        let s = ShopSettings { public_url, ..s.clone() };
        self.set_setting("shop", &serde_json::to_string(&s).map_err(|e| e.to_string())?)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ColorOption {
    pub name: String,
    pub hex: String,
    pub available_g: f64,
    /// False: has to be bought first, the print can take longer.
    pub in_stock: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct MaterialOption {
    pub name: String,
    pub density: f64,
    pub colors: Vec<ColorOption>,
}

/// Materials and colors for the shop: the `list` of the owner, or without one everything that is
/// in stock (at least `min_stock_g` on one spool).
pub fn options(spools: &[Spool], materials: &[Material], s: &ShopSettings, list: &[ShopColor]) -> Vec<MaterialOption> {
    let mut out: Vec<MaterialOption> = Vec::new();
    for c in crate::shop_colors::stock(list, spools, s) {
        let Some(m) = materials.iter().find(|m| m.name.eq_ignore_ascii_case(&c.color.material)) else { continue };
        let color = ColorOption { name: c.color.name, hex: c.color.hex, available_g: c.available_g, in_stock: c.in_stock };
        match out.iter_mut().find(|o| o.name == m.name) {
            Some(o) => o.colors.push(color),
            None => out.push(MaterialOption { name: m.name.clone(), density: m.density, colors: vec![color] }),
        }
    }
    if !list.is_empty() {
        // the form preselects the first one
        out.iter_mut().for_each(|m| m.colors.sort_by_key(|c| !c.in_stock));
        return out;
    }
    for sp in spools.iter().filter(|sp| !sp.archived && sp.remaining_g() >= s.min_stock_g) {
        let density = materials
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(&sp.material))
            .map_or(crate::db::DEFAULT_DENSITY, |m| m.density);
        let idx = match out.iter().position(|m| m.name.eq_ignore_ascii_case(&sp.material)) {
            Some(i) => i,
            None => {
                out.push(MaterialOption { name: sp.material.clone(), density, colors: Vec::new() });
                out.len() - 1
            }
        };
        let color = if sp.color_name.trim().is_empty() { "Standard".to_string() } else { sp.color_name.trim().to_string() };
        let colors = &mut out[idx].colors;
        match colors.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&color)) {
            Some(c) => c.available_g += sp.remaining_g(),
            None => colors.push(ColorOption { name: color, hex: sp.color_hex.clone(), available_g: sp.remaining_g(), in_stock: true }),
        }
    }
    for m in &mut out {
        m.colors.sort_by_key(|c| c.name.to_lowercase());
        for c in &mut m.colors {
            c.available_g = c.available_g.round();
        }
    }
    out.sort_by_key(|m| m.name.to_lowercase());
    out
}

/// Text of a form field that anyone can fill in: without control characters and characters that
/// turn the reading direction around (to disguise a file name), at most `max` characters.
pub fn clean_text(s: &str, max: usize) -> String {
    let odd = |c: &char| (c.is_control() && !"\n\t".contains(*c)) || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.trim().chars().filter(|c| !odd(c)).take(max).collect::<String>().trim().to_string()
}

/// `clean_text` in one line.
pub fn clean_line(s: &str, max: usize) -> String {
    clean_text(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Color of a request without a certain color.
pub const COLOR_OPEN: &str = "nach Absprache";

/// Most colors of a part in one request.
pub const MAX_COLORS: usize = 16;

/// Most different filaments in one print (Snapmaker U1: four toolheads); the shop has the same limit.
pub const MAX_FILAMENTS: usize = 4;

/// Most pieces of a part in one request.
pub const MAX_QUANTITY: u32 = 10_000;

/// Most files in one request.
pub const MAX_ITEMS: usize = 10;

/// Geometry and choice of a part.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EstimateRequest {
    pub volume_mm3: f64,
    pub area_mm2: f64,
    pub size_mm: [f64; 3],
    pub material: String,
    pub color: String,
    /// Colors of a multicolor print, "" = not decided yet. Empty for one color; else `color` is only a text.
    pub colors: Vec<String>,
    pub quality: String,
    pub quantity: u32,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Estimate {
    /// Per piece.
    pub grams: f64,
    /// Per piece.
    pub hours: f64,
    pub price_per_piece: f64,
    /// Total for the quantity.
    pub price: f64,
    /// Range shown to the customer (total).
    pub low: f64,
    pub high: f64,
    /// What the buyer pays for shipping on top (total), None if no shipping method takes the parcel.
    pub shipping: Option<f64>,
    /// Production cost per piece (for the order position).
    pub cost_per_piece: f64,
    /// The part fits the build volume.
    pub fits: bool,
    /// Enough filament of this material and color is in stock.
    pub available: bool,
    /// Always false: the price is an estimate.
    pub binding: bool,
    /// eBay fees in the price (every sale runs through an eBay listing), for the whole request.
    /// Internal: not sent to the shop.
    #[serde(skip)]
    pub fee: f64,
    /// How the price came about, stored with the order position (internal, never sent to the shop).
    #[serde(skip)]
    pub calc: Option<crate::item_calc::ItemCalc>,
}

/// eBay fees for the shop estimate: the request is sold as one eBay listing, its shipping
/// (the buyer pays it on eBay, eBay charges its fees on it) is `shipping`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SaleFees {
    pub fees: calc::ChannelFees,
    pub shipping: f64,
}

/// Where a file stands in a request with several. The work per request, the lowest price, the fixed
/// fee and the fee on the shipping count once, with the first one.
#[derive(Clone, Copy, Debug)]
struct Place {
    first: bool,
    min_price: f64,
    /// What the files before it and the shipping cost.
    before: f64,
}

/// Everything in one request.
#[derive(Clone, Debug, Default)]
pub struct Estimates {
    /// One for each file, in their order.
    pub items: Vec<Estimate>,
    /// The whole request: `price`, `low`, `high`, `shipping`, `fits`, `available` and `fee`. The other
    /// values are only those of a piece if there is a single file.
    pub total: Estimate,
}

fn floor_half(v: f64) -> f64 {
    (v * 2.0).floor() / 2.0
}
fn ceil_half(v: f64) -> f64 {
    (v * 2.0).ceil() / 2.0
}

/// Space between two pieces on the bed in mm.
const PIECE_GAP_MM: f64 = 5.0;

/// Heating up and preparing a plate in hours.
const PLATE_HOURS: f64 = 0.1;

/// The slicer slows down until a layer takes this long, so that it can cool down: a small part takes
/// longer than its weight says, above all with thin layers.
const LAYER_SECONDS: f64 = 8.0;
const MIN_LAYER_MM: f64 = 0.04;

/// How many plates `quantity` pieces take, lying next to each other as they do in the file.
pub(crate) fn plates(size: [f64; 3], bed: [f64; 3], quantity: u32) -> u32 {
    let fit = |bed: f64, piece: f64| ((bed + PIECE_GAP_MM) / (piece.max(1.0) + PIECE_GAP_MM)).floor();
    let per_plate = (fit(bed[0], size[0]) * fit(bed[1], size[1])).max(fit(bed[0], size[1]) * fit(bed[1], size[0]));
    quantity.max(1).div_ceil(per_plate.max(1.0) as u32)
}

/// Minutes for the pieces after the first: the second takes `minutes`, the more there are the
/// quicker the routine (the 10th a third, the 101st a tenth of it).
fn piece_work(minutes: f64, quantity: u32) -> f64 {
    (1..quantity).map(|n| minutes.max(0.0) / (n as f64).sqrt()).sum::<f64>().round()
}

/// Low and high end of the price shown to the customer.
fn price_range(price: f64, shop: &ShopSettings) -> (f64, f64) {
    let spread = shop.spread_pct.clamp(0.0, 90.0) / 100.0;
    let low = floor_half(price * (1.0 - spread)).max(shop.min_price.min(price));
    (low, ceil_half(price * (1.0 + spread)).max(low))
}

/// What the estimate of one file needs: the shop settings with the speed of its material and what
/// its material takes.
pub struct Basis {
    pub shop: ShopSettings,
    pub learned: crate::power_stats::Guess,
}

/// Several files in one request and one parcel. `basis` has one entry for each file.
pub fn estimate_all(
    items: &[EstimateRequest],
    basis: &[Basis],
    spools: &[Spool],
    materials: &[Material],
    settings: &calc::Settings,
    fees: Option<SaleFees>,
) -> Result<Estimates, String> {
    let (Some(first), false) = (basis.first(), items.is_empty() || items.len() != basis.len()) else {
        return Err("Keine Datei in der Anfrage".into());
    };
    let get = |i: usize, fees, place| {
        let b = &basis[i];
        let e = estimate_at(&items[i], spools, materials, &b.shop, settings, &b.learned, fees, place);
        e.map_err(|e| if items.len() > 1 { format!("Datei {}: {e}", i + 1) } else { e })
    };
    // the others count for the lowest price, too
    let mut others = 0.0;
    for i in 1..items.len() {
        others += get(i, None, Place { first: false, min_price: 0.0, before: 0.0 })?.price;
    }
    let min_price = (first.shop.min_price - others).max(0.0);
    let mut all = Estimates::default();
    let mut before = 0.0;
    for i in 0..items.len() {
        let place = if i == 0 { Place { first: true, min_price, before } } else { Place { first: false, min_price: 0.0, before } };
        let e = get(i, fees, place)?;
        if i == 0 {
            before = fees.map_or(0.0, |f| f.shipping);
        }
        before += e.price;
        all.items.push(e);
    }
    all.total = all.items[0].clone();
    if items.len() > 1 {
        let sum = |f: fn(&Estimate) -> f64| round2(all.items.iter().map(f).sum());
        let price = sum(|e| e.price);
        let (low, high) = price_range(price, &first.shop);
        all.total = Estimate {
            price,
            price_per_piece: price,
            low,
            high,
            fee: sum(|e| e.fee),
            fits: all.items.iter().all(|e| e.fits),
            available: all.items.iter().all(|e| e.available),
            ..Default::default()
        };
    }
    Ok(all)
}

#[cfg(test)]
pub fn estimate(
    r: &EstimateRequest,
    spools: &[Spool],
    materials: &[Material],
    shop: &ShopSettings,
    settings: &calc::Settings,
    learned: &crate::power_stats::Guess,
    fees: Option<SaleFees>,
) -> Result<Estimate, String> {
    let place = Place { first: true, min_price: shop.min_price, before: 0.0 };
    estimate_at(r, spools, materials, shop, settings, learned, fees, place)
}

#[allow(clippy::too_many_arguments)]
fn estimate_at(
    r: &EstimateRequest,
    spools: &[Spool],
    materials: &[Material],
    shop: &ShopSettings,
    settings: &calc::Settings,
    learned: &crate::power_stats::Guess,
    fees: Option<SaleFees>,
    place: Place,
) -> Result<Estimate, String> {
    if !(r.volume_mm3.is_finite() && r.volume_mm3 > 0.0) {
        return Err("Das Modell hat kein Volumen".into());
    }
    if r.quantity > MAX_QUANTITY {
        return Err(format!("Höchstens {MAX_QUANTITY} Stück"));
    }
    let material = materials
        .iter()
        .find(|m| m.name.eq_ignore_ascii_case(r.material.trim()))
        .ok_or_else(|| format!("Unbekanntes Material: {}", r.material))?;
    let quality = shop
        .qualities
        .iter()
        .find(|q| q.key.eq_ignore_ascii_case(r.quality.trim()))
        .or_else(|| if r.quality.trim().is_empty() { shop.qualities.first() } else { None })
        .ok_or_else(|| format!("Unbekannte Qualität: {}", r.quality))?;
    let qty = r.quantity.max(1);

    // shell (walls, top, bottom) solid, the inside with the infill percentage
    let area = if r.area_mm2.is_finite() && r.area_mm2 > 0.0 { r.area_mm2 } else { 6.0 * r.volume_mm3.powf(2.0 / 3.0) };
    let shell = (area * shop.wall_mm).min(r.volume_mm3);
    let filled = shell + (r.volume_mm3 - shell) * quality.infill_pct.clamp(0.0, 100.0) / 100.0;
    let grams = filled / 1000.0 * material.density;
    let plates = plates(r.size_mm, shop.max_size_mm, qty);
    let layers = r.size_mm[2].max(0.0) / quality.layer_mm.max(MIN_LAYER_MM);
    let printing = (grams * qty as f64 / quality.speed_g_h).max(plates as f64 * layers * LAYER_SECONDS / 3600.0);
    let total_hours = printing + plates as f64 * PLATE_HOURS;

    let same = |s: &&Spool| !s.archived && s.material.eq_ignore_ascii_case(&material.name);
    let all = if r.colors.is_empty() { std::slice::from_ref(&r.color) } else { &r.colors[..] };
    let wanted: Vec<&str> = all.iter().map(|c| c.trim()).filter(|c| !c.is_empty()).collect();
    let is_color = |s: &Spool, c: &str| s.color_name.trim().eq_ignore_ascii_case(c);
    let color_match = |s: &&Spool| wanted.is_empty() || wanted.iter().any(|c| is_color(s, c));
    let avg_price = |list: Vec<&Spool>| {
        let priced: Vec<f64> = list.iter().filter(|s| s.price > 0.0).map(|s| s.price_per_g() * 1000.0).collect();
        (!priced.is_empty()).then(|| priced.iter().sum::<f64>() / priced.len() as f64)
    };
    let price_per_kg = avg_price(spools.iter().filter(same).filter(color_match).collect())
        .or_else(|| avg_price(spools.iter().filter(same).collect()))
        .unwrap_or(shop.fallback_price_kg);
    let in_stock: f64 = spools.iter().filter(same).filter(color_match).map(|s| s.remaining_g()).sum();

    // how much of each color a multicolor print needs is not known, but every color must be there
    let every_color = wanted.iter().all(|c| spools.iter().filter(same).any(|s| is_color(s, c) && s.remaining_g() > 0.0));

    // the first piece of a further file takes as long as the second one of the same
    let start = if place.first { shop.labor_minutes } else { shop.piece_minutes.max(0.0) };
    let labor_minutes = start + piece_work(shop.piece_minutes, qty) + shop.plate_minutes.max(0.0) * (plates - 1) as f64;
    let calc = calc::calculate(
        &CalcRequest {
            hours: total_hours.floor(),
            minutes: (total_hours - total_hours.floor()) * 60.0,
            filaments: vec![CalcFilament { grams: grams * qty as f64, price_per_kg }],
            labor_minutes,
            extras: 0.0,
            quantity: qty,
            // learned from measured prints of this material, else the settings (the heater: its
            // rated power if the material needs it)
            power_w: learned.printer_w,
            heater_w: None,
            learned_heater_w: learned.heater_w,
            ..CalcRequest::default()
        },
        settings,
    );
    // two parts in the same color need one filament; every open color counts
    let mut used: Vec<String> = r.colors.iter().map(|c| c.trim().to_lowercase()).collect();
    used.sort();
    used.dedup_by(|a, b| !a.is_empty() && a == b);
    let color_fee = shop.color_fee.max(0.0) * used.len().min(MAX_FILAMENTS).saturating_sub(1) as f64;
    let quality_pct = quality.surcharge_pct.unwrap_or(0.0);
    let net = crate::item_calc::with_quality(calc.price, quality_pct, place.min_price) + color_fee;
    // the eBay fees go on top, so the margin stays (the listing later takes this price as it is)
    let price = match fees {
        Some(f) if place.first => f.fees.gross_up(net, f.shipping),
        Some(f) => f.fees.add_up(net, place.before),
        None => net,
    };
    let (low, high) = price_range(price, shop);

    let mut size = r.size_mm;
    let mut max = shop.max_size_mm;
    size.sort_by(f64::total_cmp);
    max.sort_by(f64::total_cmp);
    let fits = size.iter().zip(max.iter()).all(|(s, m)| *s <= *m);

    Ok(Estimate {
        grams: round2(grams),
        // the shop multiplies it by the quantity
        hours: (total_hours / qty as f64 * 10_000.0).round() / 10_000.0,
        price_per_piece: round2(price / qty as f64),
        price: round2(price),
        low,
        high,
        shipping: None,
        cost_per_piece: round2(calc.cost_per_piece),
        fits,
        available: every_color && in_stock > 0.0 && in_stock >= grams * qty as f64,
        binding: false,
        fee: round2(match fees {
            Some(f) if place.first => f.fees.fee(price + f.shipping),
            Some(f) => f.fees.fee(place.before + price) - f.fees.fee(place.before),
            None => 0.0,
        }),
        calc: Some(crate::item_calc::ItemCalc {
            source: "shop".into(),
            hours: total_hours,
            quantity: qty,
            filaments: vec![crate::item_calc::Filament {
                label: format!("{} {}", material.name, wanted.join(", ")).trim().to_string(),
                grams: grams * qty as f64,
                price_per_kg,
                material: material.name.clone(),
                color: match wanted[..] {
                    [_] => spools.iter().filter(same).find(color_match).map(|s| s.color_hex.clone()).unwrap_or_default(),
                    _ => String::new(),
                },
            }],
            labor_minutes,
            extras: 0.0,
            material: material.name.clone(),
            color_fee,
            quality_pct,
            min_price: place.min_price,
            channel: if fees.is_some() { "ebay".into() } else { "direkt".into() },
            shipping: fees.filter(|_| place.first).map(|f| f.shipping).unwrap_or(0.0),
            before: place.before,
            per_piece_sale: false,
            size_mm: r.size_mm,
            note: format!(
                "Geschätzt aus dem Modell: Qualität {} ({} mm), {} g/h Durchsatz, {:.0} % Füllung, {plates} {}{}",
                quality.name,
                format!("{:.2}", quality.layer_mm).replace('.', ","),
                format!("{:.1}", quality.speed_g_h).replace('.', ","),
                quality.infill_pct,
                if plates == 1 { "Druckplatte" } else { "Druckplatten" },
                if place.first { "" } else { ". Arbeitszeit je Anfrage, feste Gebühr und Versand stehen bei der ersten Position" }
            ),
            ..Default::default()
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SpoolInput;

    #[test]
    fn customers_get_the_public_address() {
        let db = Db::open_memory();
        let link = |url: &str, public_url: &str| {
            db.save_shop_settings(&ShopSettings { url: url.into(), public_url: public_url.into(), ..Default::default() }).unwrap();
            db.shop_settings().status_url("A-7")
        };
        let page = Some("https://www.shop.example/status.php?nr=A-7".to_string());
        assert_eq!(link("http://10.0.0.8:8080/", "https://www.shop.example/"), page);
        assert_eq!(link("http://10.0.0.8:8080/", " www.shop.example "), page);
        assert_eq!(link("https://www.shop.example", ""), page, "one address is enough if it is public");
        assert_eq!(link("http://10.0.0.8:8080/", ""), None);
        assert!(db.save_shop_settings(&ShopSettings { public_url: "http://www.shop.example".into(), ..Default::default() }).is_err());
    }

    #[test]
    fn options_and_estimate() {
        let db = Db::open_memory();
        db.create_spools(&SpoolInput { material: "PLA".into(), color_name: "Rot".into(), initial_g: 1000.0, price: 20.0, ..SpoolInput::default() }).unwrap();
        let empty = db.create_spools(&SpoolInput { material: "PETG".into(), color_name: "Blau".into(), initial_g: 1000.0, price: 25.0, ..SpoolInput::default() }).unwrap()[0];
        db.set_remaining(empty, 50.0).unwrap();
        let spools = db.spools(false).unwrap();
        let mats = db.materials().unwrap();
        let shop = ShopSettings::default();
        let opts = options(&spools, &mats, &shop, &[]);
        assert_eq!(opts.len(), 1, "PETG has only 50 g left");
        assert_eq!(opts[0].name, "PLA");
        assert_eq!(opts[0].colors[0].name, "Rot");

        // a 20 mm cube
        let req = EstimateRequest {
            volume_mm3: 8000.0,
            area_mm2: 2400.0,
            size_mm: [20.0, 20.0, 20.0],
            material: "pla".into(),
            color: "rot".into(),
            colors: Vec::new(),
            quality: "standard".into(),
            quantity: 2,
        };
        let e = estimate(&req, &spools, &mats, &shop, &db.settings(), &Default::default(), None).unwrap();
        // shell 2880 mm³ + 15 % of 5120 → 3648 mm³ → 4.52 g
        assert!((e.grams - 4.52).abs() < 0.01, "{e:?}");
        assert!(e.fits && e.available && !e.binding);
        assert!(e.low <= e.price && e.price <= e.high);
        assert!(e.price >= shop.min_price);
        assert!((e.price_per_piece * 2.0 - e.price).abs() < 0.02);

        // several colors: average price of their spools, available only if there is filament of each of them
        db.create_spools(&SpoolInput { material: "PLA".into(), color_name: "Weiß".into(), initial_g: 1000.0, price: 40.0, ..SpoolInput::default() }).unwrap();
        let spools = db.spools(false).unwrap();
        let multi = |colors: &[&str]| {
            let r = EstimateRequest { color: "Rot (1), …".into(), colors: colors.iter().map(|c| c.to_string()).collect(), quantity: 100, ..req.clone() };
            estimate(&r, &spools, &mats, &shop, &db.settings(), &Default::default(), None).unwrap()
        };
        let (red, both, white) = (multi(&["Rot"]), multi(&["rot", "Weiß"]), multi(&["Weiß"]));
        assert!(red.price < both.price && both.price < white.price, "{red:?} {both:?} {white:?}");
        let (same, open) = (multi(&["Rot", "rot"]), multi(&["Rot", "", ""]));
        assert!(same.price == red.price && (open.price - red.price - 1.0).abs() < 0.011, "{same:?} {open:?}");
        assert_eq!(multi(&[""; 7]).price, multi(&[""; 4]).price);
        assert!(both.available && multi(&["Rot", ""]).available && !multi(&["Rot", "Grün"]).available);

        let big = EstimateRequest { size_mm: [300.0, 10.0, 10.0], ..req.clone() };
        assert!(!estimate(&big, &spools, &mats, &shop, &db.settings(), &Default::default(), None).unwrap().fits);
        assert!(estimate(&EstimateRequest { material: "Holz".into(), ..req.clone() }, &spools, &mats, &shop, &db.settings(), &Default::default(), None).is_err());
        assert!(estimate(&EstimateRequest { quantity: MAX_QUANTITY + 1, ..req.clone() }, &spools, &mats, &shop, &db.settings(), &Default::default(), None).is_err());
        assert!(estimate(&EstimateRequest { quality: "ultra".into(), ..req.clone() }, &spools, &mats, &shop, &db.settings(), &Default::default(), None).is_err());
        // eBay fees go on top of the price, the margin stays
        let plain = estimate(&req, &spools, &mats, &shop, &db.settings(), &Default::default(), None).unwrap();
        let f = SaleFees { fees: db.ebay_settings().channel_fees(), shipping: 4.5 };
        let e = estimate(&req, &spools, &mats, &shop, &db.settings(), &Default::default(), Some(f)).unwrap();
        assert!(e.price > plain.price && e.fee > 0.0);
        assert!(e.price + 4.5 - e.fee >= plain.price + 4.5 - 0.005, "{} {} {}", e.price, e.fee, plain.price);
        assert_eq!(e.cost_per_piece, plain.cost_per_piece, "fees are not production cost");
    }

    #[test]
    fn many_pieces_cost_work() {
        let db = Db::open_memory();
        let (mats, shop) = (db.materials().unwrap(), ShopSettings::default());
        let get = |quantity, shop: &ShopSettings| {
            let r = EstimateRequest { volume_mm3: 1100.0, area_mm2: 1800.0, size_mm: [30.9, 14.6, 20.5], material: "ABS".into(), quality: "standard".into(), quantity, ..Default::default() };
            let f = SaleFees { fees: db.ebay_settings().channel_fees(), shipping: 6.19 };
            estimate(&r, &[], &mats, shop, &db.settings(), &Default::default(), Some(f)).unwrap()
        };
        let labor = |quantity| get(quantity, &shop).calc.unwrap().labor_minutes;
        // 98 pieces fit on a plate
        assert_eq!((labor(1), labor(2), labor(10), labor(98), labor(99), labor(500)), (15.0, 30.0, 86.0, 289.0, 296.0, 689.0));
        let old = ShopSettings { piece_minutes: 0.0, plate_minutes: 0.0, ..shop.clone() };
        assert_eq!(get(1, &shop).price, get(1, &old).price, "a single piece costs the same as before");
        let (one, two) = (get(1, &shop).price, get(2, &shop).price);
        assert!(two > 1.7 * one && two < 2.0 * one, "a second piece nearly doubles it: {one} {two}");
        assert!(get(500, &shop).price > get(500, &old).price + 200.0);
        assert_eq!(plates([300.0, 300.0, 5.0], shop.max_size_mm, 3), 3, "too big: one per plate");
        assert!(db.save_shop_settings(&ShopSettings { max_quantity: 0, ..shop.clone() }).is_err());
    }

    #[test]
    fn several_files_make_one_sale() {
        let db = Db::open_memory();
        let (mats, shop, settings) = (db.materials().unwrap(), db.shop_settings(), db.settings());
        let part = |volume, quantity| EstimateRequest { volume_mm3: volume, area_mm2: volume, size_mm: [30.0, 15.0, 20.0], material: "PLA".into(), quality: "standard".into(), quantity, ..Default::default() };
        let fees = SaleFees { fees: db.ebay_settings().channel_fees(), shipping: 5.19 };
        let of = |shop: &ShopSettings, items: &[EstimateRequest]| {
            let basis: Vec<_> = items.iter().map(|_| Basis { shop: shop.clone(), learned: Default::default() }).collect();
            estimate_all(items, &basis, &[], &mats, &settings, Some(fees)).unwrap()
        };
        let get = |items: &[EstimateRequest]| of(&shop, items);
        let (one, two) = (get(&[part(2000.0, 1)]), get(&[part(2000.0, 1), part(2000.0, 1)]));
        assert_eq!(one.total.price, one.items[0].price);
        // a second file costs about as much as a second piece, less than a request of its own
        let same = get(&[part(2000.0, 2)]).total.price;
        assert!((two.total.price - same).abs() < 1.0 && two.total.price < 2.0 * one.total.price, "{} {same}", two.total.price);
        // the fees are those of the whole sale
        let all = get(&[part(30_000.0, 1), part(2000.0, 3), part(9000.0, 5)]);
        assert!((all.total.fee - fees.fees.fee(all.total.price + 5.19)).abs() < 0.03, "{} {}", all.total.fee, all.total.price);
        assert!(all.total.low < all.total.price && all.total.price < all.total.high);
        // the order calculates the same
        for e in &all.items {
            assert!((crate::item_calc::compute(&db, e.calc.as_ref().unwrap()).price - e.price).abs() < 0.06);
        }
        // the lowest price counts for the request, not for each file
        let cheap = ShopSettings { min_price: 30.0, labor_minutes: 0.0, piece_minutes: 0.0, ..shop.clone() };
        let (a, b) = (of(&cheap, &[part(2000.0, 1)]).total.price, of(&cheap, &[part(2000.0, 1), part(2000.0, 1)]).total.price);
        assert!((a - b).abs() < 0.15, "{a} {b}");
        assert!(estimate_all(&[], &[], &[], &mats, &settings, None).is_err());
    }

    #[test]
    fn quality_counts_in_time_and_price() {
        let db = Db::open_memory();
        let (mats, shop) = (db.materials().unwrap(), db.shop_settings());
        let get = |quality: &str, quantity, shop: &ShopSettings| {
            let r = EstimateRequest { volume_mm3: 1100.0, area_mm2: 1800.0, size_mm: [30.9, 14.6, 20.5], material: "PLA".into(), quality: quality.into(), quantity, ..Default::default() };
            estimate(&r, &[], &mats, shop, &db.settings(), &Default::default(), None).unwrap()
        };
        let price = |quality, quantity| get(quality, quantity, &shop).price;
        for n in [1, 10] {
            assert!(price("draft", n) < price("standard", n) && price("fine", n) > 1.24 * price("standard", n), "{n} pieces");
        }
        // never below the lowest price
        let dear = ShopSettings { min_price: 20.0, ..shop.clone() };
        assert_eq!((get("draft", 1, &dear).price, get("standard", 1, &dear).price, get("fine", 1, &dear).price), (20.0, 20.0, 25.0));
        // the order calculates the same
        for quality in ["draft", "fine"] {
            let e = get(quality, 10, &shop);
            let r = crate::item_calc::compute(&db, &e.calc.unwrap());
            assert!((r.price - e.price).abs() < 0.06 && (r.quality_fee > 0.0) == (quality == "fine"), "{quality}: {r:?}");
        }
        // heating up counts once per plate, and a layer takes its time: 20.5 mm are 103 layers
        let hours = |quality, quantity| get(quality, quantity, &shop).hours * quantity as f64;
        assert!((hours("standard", 1) - (102.5 * 8.0 / 3600.0 + 0.1)).abs() < 0.001);
        let grams = get("standard", 10, &shop).grams * 10.0;
        assert!((hours("standard", 10) - (grams / 14.0 + 0.1)).abs() < 0.01, "{}", hours("standard", 10));
        // settings from before know no surcharge, a chosen one stays
        let old = r#"{"qualities":[{"key":"draft"},{"key":"fine","surcharge_pct":0},{"key":"eigene"}]}"#;
        db.set_setting("shop", old).unwrap();
        let pct: Vec<_> = db.shop_settings().qualities.iter().map(|q| q.surcharge_pct).collect();
        assert_eq!(pct, [Some(-10.0), Some(0.0), Some(0.0)]);
    }

    #[test]
    fn form_fields_are_cleaned() {
        assert_eq!(clean_line("  Max\r\nBcc: x@y.de\0 \u{202e}Muster ", 100), "Max Bcc: x@y.de Muster");
        assert_eq!(clean_line(&"ä".repeat(500), 120).chars().count(), 120);
        assert_eq!(clean_text(" Hallo\r\n\n\tText\u{7} ", 100), "Hallo\n\n\tText");
    }
}
