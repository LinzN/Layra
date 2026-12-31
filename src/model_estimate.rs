//! Price of an article before it is sliced: print time and filament guessed from the 3D model, the
//! same way as for a request in the shop, then calculated like a sliced file (cost, margin, fees).

use crate::db::{Db, DbResult};
use crate::item_calc::{compute, ItemCalc};
use crate::shop::{estimate_all, plates, Basis, EstimateRequest};
use serde::{Deserialize, Serialize};

/// What can be chosen for an estimate.
#[derive(Serialize)]
pub struct Choices {
    pub materials: Vec<String>,
    /// The one most spools on stock are of.
    pub material: String,
    pub qualities: Vec<Quality>,
    pub quality: String,
}

#[derive(Serialize)]
pub struct Quality {
    pub key: String,
    pub name: String,
}

pub fn choices(db: &Db) -> DbResult<Choices> {
    let materials: Vec<String> = db.materials()?.into_iter().map(|m| m.name).collect();
    let spools = db.spools(false)?;
    let on_stock = |m: &String| spools.iter().filter(|s| !s.archived && s.material.eq_ignore_ascii_case(m)).count();
    let most = materials.iter().rev().max_by_key(|m| (on_stock(m), m.as_str() == "PLA")).cloned();
    let qualities: Vec<Quality> = db.shop_settings().qualities.into_iter().map(|q| Quality { key: q.key, name: q.name }).collect();
    let quality = qualities.iter().find(|q| q.key == "standard").or(qualities.first()).map(|q| q.key.clone());
    Ok(Choices { materials, material: most.unwrap_or_default(), qualities, quality: quality.unwrap_or_default() })
}

/// A measured model and how it is printed.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Input {
    pub volume_mm3: f64,
    pub area_mm2: f64,
    pub size_mm: [f64; 3],
    pub material: String,
    pub color: String,
    pub quality: String,
    /// Pieces of one print.
    pub quantity: u32,
    /// Where it is sold (as in `ItemCalc`) and the shipping the buyer pays, left out = eBay with the cheapest method.
    pub channel: Option<String>,
    pub shipping: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Answer {
    pub calc: ItemCalc,
    /// The part fits the build volume.
    pub fits: bool,
}

pub fn estimate(db: &Db, r: &Input) -> DbResult<Answer> {
    let quantity = r.quantity.max(1);
    let item = EstimateRequest {
        volume_mm3: r.volume_mm3,
        area_mm2: r.area_mm2,
        size_mm: r.size_mm,
        material: r.material.clone(),
        color: r.color.trim().to_string(),
        quality: r.quality.clone(),
        quantity,
        ..Default::default()
    };
    let shop = db.shop_settings();
    let plates = plates(r.size_mm, shop.max_size_mm, quantity);
    let basis = Basis {
        shop: crate::throughput::apply(&shop, &crate::throughput::prints(db), &r.material),
        learned: crate::power_stats::guess(db, None, Some(&r.material), None),
    };
    let e = estimate_all(&[item], &[basis], &db.shop_spools()?, &db.materials()?, &db.settings(), None)?.total;
    // the shop adds its own work, surcharges and lowest price, an article is calculated like a sliced file
    let guessed = e.calc.ok_or("Für dieses Modell geht keine Schätzung")?;
    let mut calc = ItemCalc {
        source: "modell".into(),
        quality: r.quality.clone(),
        labor_minutes: db.usual_labor()?,
        color_fee: 0.0,
        quality_pct: 0.0,
        min_price: 0.0,
        channel: r.channel.clone().unwrap_or_else(|| "ebay".into()),
        shipping: r.shipping.unwrap_or_else(|| db.cheapest_shipping()),
        per_piece_sale: true,
        prints: plates,
        ..guessed
    };
    calc.result = Some(compute(db, &calc));
    Ok(Answer { calc, fits: e.fits })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_has_a_price_before_it_is_sliced() {
        let db = Db::open_memory();
        for (material, price) in [("PLA", 20.0), ("PLA", 20.0), ("PETG", 40.0)] {
            db.create_spools(&crate::db::SpoolInput { material: material.into(), color_name: "Rot".into(), color_hex: "#FF0000".into(), price, initial_g: 1000.0, count: 1, ..Default::default() }).unwrap();
        }
        let c = choices(&db).unwrap();
        assert_eq!((c.material.as_str(), c.quality.as_str()), ("PLA", "standard"));
        // a cube of 40 mm
        let cube = Input { volume_mm3: 64_000.0, area_mm2: 9_600.0, size_mm: [40.0; 3], material: "PLA".into(), quality: "standard".into(), quantity: 1, ..Default::default() };
        let get = |i: &Input| estimate(&db, i).unwrap();
        let one = get(&cube);
        let r = one.calc.result.clone().unwrap();
        assert!(one.fits && one.calc.is_estimate() && one.calc.per_piece_sale);
        assert!(r.filament_grams > 15.0 && r.filament_grams < 40.0 && one.calc.hours > 0.5, "{r:?}");
        assert!(r.price_per_piece > r.cost_per_piece && r.fee > 0.0, "{r:?}");
        assert_eq!((one.calc.quantity, one.calc.prints, one.calc.size_mm), (1, 1, [40.0; 3]));
        // the work is shared by the pieces of a print
        let four = get(&Input { quantity: 4, ..cube.clone() });
        assert_eq!(four.calc.quantity, 4);
        assert!(four.calc.result.unwrap().cost_per_piece < r.cost_per_piece);
        assert!(get(&Input { material: "PETG".into(), ..cube.clone() }).calc.result.unwrap().filament > r.filament);
        assert!(!get(&Input { size_mm: [400.0, 40.0, 40.0], ..cube.clone() }).fits);
        assert_eq!(get(&Input { channel: Some("direkt".into()), ..cube.clone() }).calc.result.unwrap().fee, 0.0);
        assert!(estimate(&db, &Input { material: "Holz".into(), ..cube.clone() }).is_err());
        assert!(estimate(&db, &Input { volume_mm3: 0.0, ..cube }).is_err());
    }
}
