//! Filament types: templates such as "Elegoo PLA+ Schwarz" (vendor, material, variant, color,
//! net weight, price). New spools are created from a type with one click, and the stock view
//! shows how much of each type is left. A spool belongs to a type when vendor, material,
//! variant and color are the same, so spools created before the type existed count too. A type
//! without a color name stands for all colors, the color is chosen for each spool. The price
//! is optional as well (0 = entered for each spool).

use crate::db::{normalize_color, now, Db, DbResult, Spool};
use crate::sql::{params, Row};
use serde::{Deserialize, Serialize};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS filament_types (
    id            INTEGER PRIMARY KEY,
    material      TEXT NOT NULL,
    subtype       TEXT NOT NULL DEFAULT '',
    vendor        TEXT NOT NULL DEFAULT '',
    color_name    TEXT NOT NULL DEFAULT '',
    color_hex     TEXT NOT NULL DEFAULT '#888888',
    diameter      REAL NOT NULL DEFAULT 1.75,
    initial_g     REAL NOT NULL DEFAULT 1000,
    price         REAL NOT NULL DEFAULT 0,
    empty_spool_g REAL NOT NULL DEFAULT 0,
    note          TEXT NOT NULL DEFAULT '',
    created       TEXT NOT NULL
);
"#;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct FilamentTypeInput {
    pub material: String,
    pub subtype: String,
    pub vendor: String,
    pub color_name: String,
    pub color_hex: String,
    pub diameter: f64,
    pub initial_g: f64,
    pub price: f64,
    pub empty_spool_g: f64,
    pub note: String,
}

impl Default for FilamentTypeInput {
    fn default() -> Self {
        Self {
            material: "PLA".into(),
            subtype: String::new(),
            vendor: String::new(),
            color_name: String::new(),
            color_hex: "#888888".into(),
            diameter: 1.75,
            initial_g: 1000.0,
            price: 0.0,
            empty_spool_g: 0.0,
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct StockColor {
    pub name: String,
    pub hex: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FilamentType {
    pub id: i64,
    pub label: String,
    pub material: String,
    pub subtype: String,
    pub vendor: String,
    pub color_name: String,
    /// Empty for a type of all colors.
    pub color_hex: String,
    pub diameter: f64,
    pub initial_g: f64,
    pub price: f64,
    pub empty_spool_g: f64,
    pub note: String,
    /// Colors of its spools in stock.
    pub colors: Vec<StockColor>,
    /// Active spools of this type in stock and their remaining filament.
    pub spools: i64,
    /// How many of them are still sealed.
    pub sealed: i64,
    pub remaining_g: f64,
}

fn label(vendor: &str, material: &str, subtype: &str, color: &str) -> String {
    [vendor, material, subtype, color].iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

fn same(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// The type a spool belongs to: the one with its color, else the one for all colors, else the
/// only one of its kind (the color of a type is a suggestion that can be changed for a spool).
pub fn type_of<'a>(types: &'a [FilamentType], s: &Spool) -> Option<&'a FilamentType> {
    let kind: Vec<_> = types.iter().filter(|t| t.same_kind(s)).collect();
    let find = |f: &dyn Fn(&FilamentType) -> bool| kind.iter().find(|t| f(t)).copied();
    find(&|t| !t.any_color() && t.same_color(s)).or_else(|| find(&|t| t.any_color())).or(if kind.len() == 1 { Some(kind[0]) } else { None })
}

impl FilamentType {
    pub fn any_color(&self) -> bool {
        self.color_name.is_empty()
    }

    /// Whether vendor, material and variant are the same.
    fn same_kind(&self, s: &Spool) -> bool {
        same(&self.material, &s.material)
            && same(&self.subtype, &s.subtype)
            && same(&self.vendor, &s.vendor)
    }

    fn same_color(&self, s: &Spool) -> bool {
        same(&self.color_hex, &s.color_hex) && same(&self.color_name, &s.color_name)
    }
}

const COLS: &str = "id, material, subtype, vendor, color_name, color_hex, diameter, initial_g, price, empty_spool_g, note";

fn row(r: &Row) -> crate::sql::Result<FilamentType> {
    let (material, subtype, vendor, color_name): (String, String, String, String) = (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
    Ok(FilamentType {
        id: r.get(0)?,
        label: label(&vendor, &material, &subtype, &color_name),
        material,
        subtype,
        vendor,
        // up to 2.84 types without a color name had one from the color field
        color_hex: if color_name.is_empty() { String::new() } else { r.get(5)? },
        color_name,
        diameter: r.get(6)?,
        initial_g: r.get(7)?,
        price: r.get(8)?,
        empty_spool_g: r.get(9)?,
        note: r.get(10)?,
        colors: Vec::new(),
        spools: 0,
        sealed: 0,
        remaining_g: 0.0,
    })
}

fn check(t: &FilamentTypeInput) -> DbResult<String> {
    if t.material.trim().is_empty() {
        return Err("Material fehlt".into());
    }
    if t.initial_g <= 0.0 || t.price < 0.0 || t.diameter <= 0.0 || t.empty_spool_g < 0.0 {
        return Err("Ungültige Werte".into());
    }
    if t.color_name.trim().is_empty() {
        return Ok(String::new());
    }
    normalize_color(&t.color_hex).ok_or_else(|| "Ungültige Farbe".to_string())
}

impl Db {
    pub fn filament_types(&self) -> DbResult<Vec<FilamentType>> {
        let mut list: Vec<FilamentType> = {
            let c = self.c();
            let mut st = c
                .prepare(&format!("SELECT {COLS} FROM filament_types ORDER BY vendor COLLATE NOCASE, material COLLATE NOCASE, subtype COLLATE NOCASE, color_name COLLATE NOCASE"))
                .map_err(err)?;
            let rows = st.query_map([], row).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let spools = self.spools(false)?;
        let owner: Vec<Option<i64>> = spools.iter().map(|s| type_of(&list, s).map(|t| t.id)).collect();
        for t in &mut list {
            let mine: Vec<&Spool> = spools.iter().zip(&owner).filter(|(_, o)| **o == Some(t.id)).map(|(s, _)| s).collect();
            for s in &mine {
                match t.colors.iter_mut().find(|c| same(&c.name, &s.color_name) && same(&c.hex, &s.color_hex)) {
                    Some(c) => c.count += 1,
                    None => t.colors.push(StockColor { name: s.color_name.clone(), hex: s.color_hex.clone(), count: 1 }),
                }
            }
            t.spools = mine.len() as i64;
            t.sealed = mine.iter().filter(|s| s.sealed).count() as i64;
            t.remaining_g = mine.iter().map(|s| s.remaining_g()).sum();
        }
        Ok(list)
    }

    pub fn create_filament_type(&self, t: &FilamentTypeInput) -> DbResult<i64> {
        let hex = check(t)?;
        self.no_second_type(0, t, &hex)?;
        let c = self.c();
        c.execute(
            "INSERT INTO filament_types (material, subtype, vendor, color_name, color_hex, diameter, initial_g, price, empty_spool_g, note, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![t.material.trim(), t.subtype.trim(), t.vendor.trim(), t.color_name.trim(), hex, t.diameter, t.initial_g, t.price, t.empty_spool_g, t.note.trim(), now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    /// `id`: the type that is changed. Two that were the same before may stay it.
    fn no_second_type(&self, id: i64, t: &FilamentTypeInput, hex: &str) -> DbResult<()> {
        let same = self
            .c()
            .query_all(
                "SELECT id FROM filament_types WHERE material = ?1 COLLATE NOCASE AND subtype = ?2 COLLATE NOCASE
                 AND vendor = ?3 COLLATE NOCASE AND color_name = ?4 COLLATE NOCASE AND (color_name = '' OR color_hex = ?5)",
                params![t.material.trim(), t.subtype.trim(), t.vendor.trim(), t.color_name.trim(), hex],
            )
            .map_err(err)?;
        if !same.is_empty() && !same.iter().any(|r| r.get::<_, i64>(0) == Ok(id)) { Err(format!("{} gibt es schon", label(&t.vendor, &t.material, &t.subtype, &t.color_name))) } else { Ok(()) }
    }

    pub fn update_filament_type(&self, id: i64, t: &FilamentTypeInput) -> DbResult<()> {
        let hex = check(t)?;
        self.no_second_type(id, t, &hex)?;
        let n = self
            .c()
            .execute(
                "UPDATE filament_types SET material = ?2, subtype = ?3, vendor = ?4, color_name = ?5, color_hex = ?6,
                 diameter = ?7, initial_g = ?8, price = ?9, empty_spool_g = ?10, note = ?11 WHERE id = ?1",
                params![id, t.material.trim(), t.subtype.trim(), t.vendor.trim(), t.color_name.trim(), hex, t.diameter, t.initial_g, t.price, t.empty_spool_g, t.note.trim()],
            )
            .map_err(err)?;
        if n == 0 {
            return Err("Filamenttyp nicht gefunden".into());
        }
        Ok(())
    }

    /// Deleting a type keeps its spools.
    pub fn delete_filament_type(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM filament_types WHERE id = ?1", params![id]).map_err(err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SpoolInput;

    #[test]
    fn types_count_their_spools() {
        let db = Db::open_memory();
        let t = FilamentTypeInput {
            material: "PLA+".into(),
            vendor: "Elegoo".into(),
            color_name: "Schwarz".into(),
            color_hex: "#000000".into(),
            price: 18.99,
            ..Default::default()
        };
        let id = db.create_filament_type(&t).unwrap();
        assert!(db.create_filament_type(&t).is_err(), "no duplicates");
        let spool = SpoolInput {
            material: "PLA+".into(),
            vendor: "elegoo".into(),
            color_name: "Schwarz".into(),
            color_hex: "#000000".into(),
            initial_g: 1000.0,
            price: 18.99,
            count: 2,
            ..Default::default()
        };
        db.create_spools(&spool).unwrap();
        db.create_spools(&SpoolInput { color_name: "Weiß".into(), color_hex: "#FFFFFF".into(), count: 1, ..spool }).unwrap();
        let list = db.filament_types().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].label, "Elegoo PLA+ Schwarz");
        assert_eq!((list[0].spools, list[0].sealed), (3, 3), "a white one as well, there is no other type");
        assert!((list[0].remaining_g - 3000.0).abs() < 1e-6);
        let other = db.create_filament_type(&FilamentTypeInput { vendor: "Andere".into(), ..t.clone() }).unwrap();
        assert!(db.update_filament_type(other, &t).unwrap_err().contains("gibt es schon"), "no second one by renaming");
        db.delete_filament_type(other).unwrap();
        db.update_filament_type(id, &FilamentTypeInput { price: 21.0, ..t }).unwrap();
        assert_eq!(db.filament_types().unwrap()[0].price, 21.0);
        db.delete_filament_type(id).unwrap();
        assert!(db.filament_types().unwrap().is_empty());
        assert_eq!(db.spools(false).unwrap().len(), 3);
    }

    #[test]
    fn color_and_price_of_a_type_are_suggestions() {
        let db = Db::open_memory();
        let t = FilamentTypeInput { vendor: "Elegoo".into(), color_name: "Schwarz".into(), color_hex: "#000000".into(), ..Default::default() };
        db.create_filament_type(&t).unwrap();
        let red = SpoolInput { vendor: "Elegoo".into(), color_name: "Rot".into(), color_hex: "#E02020".into(), price: 15.0, ..Default::default() };
        db.create_spools(&red).unwrap();
        assert_eq!(db.filament_types().unwrap()[0].spools, 1, "the only type of its kind");
        // with a second one it is not clear which
        db.create_filament_type(&FilamentTypeInput { color_name: "Weiß".into(), color_hex: "#FFFFFF".into(), ..t }).unwrap();
        assert!(db.filament_types().unwrap().iter().all(|t| t.spools == 0));
    }

    #[test]
    fn type_without_color_takes_all_colors() {
        let db = Db::open_memory();
        let t = FilamentTypeInput { vendor: "Elegoo".into(), subtype: "Plus".into(), color_hex: "#000000".into(), price: 13.0, ..Default::default() };
        let any = db.create_filament_type(&t).unwrap();
        // saved by an older version, with the color of the empty field
        db.c().execute("UPDATE filament_types SET color_hex = '#000000' WHERE id = ?1", params![any]).unwrap();
        assert!(db.create_filament_type(&FilamentTypeInput { color_hex: "#FFFFFF".into(), ..t.clone() }).is_err(), "no duplicates");
        let spool = |name: &str, hex: &str, count| SpoolInput {
            vendor: "Elegoo".into(),
            subtype: "Plus".into(),
            color_name: name.into(),
            color_hex: hex.into(),
            count,
            ..Default::default()
        };
        db.create_spools(&spool("Schwarz", "#000000", 2)).unwrap();
        db.create_spools(&spool("Weiß", "#FFFFFF", 1)).unwrap();
        db.create_spools(&SpoolInput { subtype: "Matte".into(), ..spool("Rot", "#FF0000", 1) }).unwrap();
        let list = db.filament_types().unwrap();
        assert_eq!((list[0].label.as_str(), list[0].color_hex.as_str(), list[0].spools), ("Elegoo PLA Plus", "", 3));
        let color = |name: &str, hex: &str, count| StockColor { name: name.into(), hex: hex.into(), count };
        assert_eq!(list[0].colors, [color("Schwarz", "#000000", 2), color("Weiß", "#FFFFFF", 1)]);
        // a type with the color comes first, no spool counts twice
        let white = db.create_filament_type(&FilamentTypeInput { color_name: "Weiß".into(), color_hex: "#FFFFFF".into(), ..t }).unwrap();
        let list = db.filament_types().unwrap();
        let count = |id: i64| list.iter().find(|t| t.id == id).unwrap().spools;
        assert_eq!((count(any), count(white)), (2, 1));
    }
}
