//! Colors for the shop: which colors of which material customers can choose for prints from
//! their own file (Lager → Farben im Shop). Without any entry the shop offers what is in stock.
//! With a list it offers exactly that list, also colors that have to be bought first.

use crate::colors::shade_of;
use crate::db::{color_distance, normalize_color, now, Db, DbResult, Spool};
use crate::shop::ShopSettings;
use crate::sql::{params, Row};
use serde::{Deserialize, Serialize};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS shop_colors (
    id       INTEGER PRIMARY KEY,
    material TEXT NOT NULL,
    name     TEXT NOT NULL,
    hex      TEXT NOT NULL,
    created  TEXT NOT NULL
);
"#;

/// Spools with another color name count for a color if their shade is nearly the same.
const SAME_SHADE: f64 = 30.0;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ShopColorInput {
    pub material: String,
    pub name: String,
    pub hex: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ShopColor {
    pub id: i64,
    pub material: String,
    pub name: String,
    pub hex: String,
}

/// A color of the list with its stock.
#[derive(Debug, Clone, Serialize)]
pub struct ColorStock {
    #[serde(flatten)]
    pub color: ShopColor,
    pub spools: usize,
    pub available_g: f64,
    /// One spool has enough left; else the shop says that the print can take longer.
    pub in_stock: bool,
}

/// A color in stock or of a filament type that is not in the list yet.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Suggestion {
    pub material: String,
    pub name: String,
    pub hex: String,
    pub in_stock: bool,
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// The color of the list a filament has: the one with its name, else the nearest shade.
fn find<'a>(list: &'a [ShopColor], material: &str, name: &str, hex: &str) -> Option<&'a ShopColor> {
    let of_material = || list.iter().filter(|c| same(&c.material, material));
    if let Some(c) = of_material().find(|c| same(&c.name, name)) {
        return Some(c);
    }
    let hex = normalize_color(hex)?;
    of_material()
        .filter_map(|c| match (shade_of(name), shade_of(&c.name)) {
            // two common names: "Black" is "Schwarz", but "Transparent" never "Weiß"
            (Some(a), Some(b)) => (a == b).then_some((0.0, c)),
            _ => Some((color_distance(&hex, &c.hex), c)).filter(|(d, _)| *d <= SAME_SHADE),
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, c)| c)
}

/// Spools with the color names of the list, so everything else can compare names.
fn as_listed(spools: Vec<Spool>, list: &[ShopColor]) -> Vec<Spool> {
    let rename = |mut s: Spool| {
        if let Some(c) = find(list, &s.material, &s.color_name, &s.color_hex) {
            s.color_name = c.name.clone();
        }
        s
    };
    spools.into_iter().map(rename).collect()
}

pub fn stock(list: &[ShopColor], spools: &[Spool], shop: &ShopSettings) -> Vec<ColorStock> {
    list.iter()
        .map(|c| {
            let mine: Vec<&Spool> = spools.iter().filter(|s| !s.archived && same(&s.material, &c.material) && same(&s.color_name, &c.name)).collect();
            ColorStock {
                color: c.clone(),
                spools: mine.len(),
                available_g: mine.iter().map(|s| s.remaining_g()).sum::<f64>().round(),
                in_stock: mine.iter().any(|s| s.remaining_g() > 0.0 && s.remaining_g() >= shop.min_stock_g),
            }
        })
        .collect()
}

fn row(r: &Row) -> crate::sql::Result<ShopColor> {
    Ok(ShopColor { id: r.get(0)?, material: r.get(1)?, name: r.get(2)?, hex: r.get(3)? })
}

impl Db {
    pub fn shop_colors(&self) -> DbResult<Vec<ShopColor>> {
        let mut list: Vec<ShopColor> = {
            let c = self.c();
            let mut st = c.prepare("SELECT id, material, name, hex FROM shop_colors").map_err(err)?;
            let rows = st.query_map([], row).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        list.sort_by_key(|c| (c.material.to_lowercase(), c.name.to_lowercase()));
        Ok(list)
    }

    /// Spools for the shop, named like the colors the shop offers.
    pub fn shop_spools(&self) -> DbResult<Vec<Spool>> {
        Ok(as_listed(self.spools(false)?, &self.shop_colors()?))
    }

    pub fn shop_color_stock(&self) -> DbResult<Vec<ColorStock>> {
        Ok(stock(&self.shop_colors()?, &self.shop_spools()?, &self.shop_settings()))
    }

    pub fn shop_color_suggestions(&self) -> DbResult<Vec<Suggestion>> {
        let (list, materials) = (self.shop_colors()?, self.materials()?);
        let mut out: Vec<Suggestion> = Vec::new();
        let spools = self.spools(false)?.into_iter().filter(|s| s.remaining_g() > 0.0).map(|s| (s.material, s.color_name, s.color_hex, true));
        let types = self.filament_types()?.into_iter().map(|t| (t.material, t.color_name, t.color_hex, false));
        for (material, name, hex, in_stock) in spools.chain(types) {
            let Some(m) = materials.iter().find(|m| same(&m.name, &material)) else { continue };
            let (name, Some(hex)) = (name.trim(), normalize_color(&hex)) else { continue };
            if name.is_empty() || find(&list, &material, name, &hex).is_some() || out.iter().any(|s| s.material == m.name && same(&s.name, name)) {
                continue;
            }
            out.push(Suggestion { material: m.name.clone(), name: name.to_string(), hex, in_stock });
        }
        out.sort_by_key(|s| (s.material.to_lowercase(), s.name.to_lowercase()));
        Ok(out)
    }

    /// Material as in the settings, cleaned name and shade.
    fn check_shop_color(&self, id: Option<i64>, i: &ShopColorInput) -> DbResult<(String, String, String)> {
        let name = crate::shop::clean_line(&i.name, 60);
        if name.is_empty() {
            return Err("Name der Farbe fehlt".into());
        }
        // values the form of the shop uses itself
        if ["other", "multi"].iter().any(|w| same(w, &name)) {
            return Err(format!("„{name}“ geht als Name nicht, bitte einen anderen nehmen"));
        }
        let hex = normalize_color(&i.hex).ok_or("Ungültige Farbe")?;
        let material = self.materials()?.into_iter().find(|m| same(&m.name, &i.material)).ok_or("Dieses Material gibt es unter Einstellungen → Materialien nicht")?.name;
        if self.shop_colors()?.iter().any(|c| Some(c.id) != id && same(&c.material, &material) && same(&c.name, &name)) {
            return Err(format!("{material} {name} gibt es schon"));
        }
        Ok((material, name, hex))
    }

    pub fn create_shop_color(&self, i: &ShopColorInput) -> DbResult<i64> {
        let (material, name, hex) = self.check_shop_color(None, i)?;
        let c = self.c();
        c.execute("INSERT INTO shop_colors (material, name, hex, created) VALUES (?1, ?2, ?3, ?4)", params![material, name, hex, now()]).map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_shop_color(&self, id: i64, i: &ShopColorInput) -> DbResult<()> {
        let (material, name, hex) = self.check_shop_color(Some(id), i)?;
        let n = self.c().execute("UPDATE shop_colors SET material = ?2, name = ?3, hex = ?4 WHERE id = ?1", params![id, material, name, hex]).map_err(err)?;
        if n == 0 {
            return Err("Farbe nicht gefunden".into());
        }
        Ok(())
    }

    pub fn delete_shop_color(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM shop_colors WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SpoolInput;
    use crate::shop::{estimate, options, EstimateRequest};

    fn color(material: &str, name: &str, hex: &str) -> ShopColorInput {
        ShopColorInput { material: material.into(), name: name.into(), hex: hex.into() }
    }

    fn spool(db: &Db, material: &str, name: &str, hex: &str, g: f64) {
        db.create_spools(&SpoolInput { material: material.into(), color_name: name.into(), color_hex: hex.into(), initial_g: g, price: 20.0, ..Default::default() }).unwrap();
    }

    #[test]
    fn the_shop_offers_only_the_list() {
        let db = Db::open_memory();
        spool(&db, "PLA", "Black", "#101010", 1000.0);
        spool(&db, "PLA", "Jade White", "#FFFFFF", 1000.0);
        spool(&db, "PLA", "Transparent", "#FFFFFF", 1000.0);
        spool(&db, "PLA", "Rot", "#E02020", 50.0);
        spool(&db, "PETG", "Blau", "#1E5BD8", 1000.0);
        let opts = || options(&db.shop_spools().unwrap(), &db.materials().unwrap(), &db.shop_settings(), &db.shop_colors().unwrap());
        assert_eq!(opts().len(), 2, "without a list: the stock");
        assert!(opts().iter().flat_map(|m| &m.colors).all(|c| c.in_stock));

        db.create_shop_color(&color("pla", "Schwarz", "#000000")).unwrap();
        let white = db.create_shop_color(&color("PLA", "Weiß", "#ffffff")).unwrap();
        db.create_shop_color(&color("PLA", "Rot", "#E02020")).unwrap();
        db.create_shop_color(&color("PLA", "Grün", "#1FA84A")).unwrap();
        let list = opts();
        assert_eq!((list.len(), list[0].name.as_str()), (1, "PLA"));
        let got: Vec<_> = list[0].colors.iter().map(|c| (c.name.as_str(), c.available_g, c.in_stock)).collect();
        assert_eq!(got, [("Schwarz", 1000.0, true), ("Weiß", 1000.0, true), ("Grün", 0.0, false), ("Rot", 50.0, false)]);

        let price = |c: &str| {
            let r = EstimateRequest { volume_mm3: 10_000.0, material: "PLA".into(), color: c.into(), ..Default::default() };
            estimate(&r, &db.shop_spools().unwrap(), &db.materials().unwrap(), &db.shop_settings(), &db.settings(), &Default::default(), None).unwrap()
        };
        assert!(price("Schwarz").available && price("Weiß").available);
        assert!(!price("Grün").available && price("Grün").price > 0.0, "a price also without a spool");

        let left: Vec<_> = db.shop_color_suggestions().unwrap().into_iter().map(|s| s.material + " " + &s.name).collect();
        assert_eq!(left, ["PETG Blau", "PLA Transparent"]);

        assert!(db.create_shop_color(&color("PLA", "GRÜN", "#1FA84A")).is_err(), "no duplicates");
        assert!(db.create_shop_color(&color("Holz", "Braun", "#7A4A21")).is_err(), "unknown material");
        assert!(db.create_shop_color(&color("PLA", "other", "#7A4A21")).is_err());
        db.update_shop_color(white, &color("PETG", "Weiß", "#FFFFFF")).unwrap();
        assert_eq!(opts().len(), 2);
        assert!(db.delete_material("PETG").is_err(), "still offered in the shop");
        db.delete_shop_color(white).unwrap();
        db.delete_material("PETG").unwrap();
        assert_eq!(opts().len(), 1);
    }
}
