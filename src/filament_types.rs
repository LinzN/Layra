//! Filament types: templates such as "Elegoo PLA+ Schwarz" (vendor, material, variant, color,
//! net weight, price). New spools are created from a type with one click, and the stock view
//! shows how much of each type is left. A spool belongs to a type when vendor, material,
//! variant and color are the same, so spools created before the type existed count too.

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

#[derive(Debug, Clone, Serialize)]
pub struct FilamentType {
    pub id: i64,
    pub label: String,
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

impl FilamentType {
    /// Whether a spool is of this type (vendor, material, variant and color are the same).
    pub fn matches(&self, s: &Spool) -> bool {
        same(&self.material, &s.material)
            && same(&self.subtype, &s.subtype)
            && same(&self.vendor, &s.vendor)
            && same(&self.color_hex, &s.color_hex)
            && same(&self.color_name, &s.color_name)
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
        color_name,
        color_hex: r.get(5)?,
        diameter: r.get(6)?,
        initial_g: r.get(7)?,
        price: r.get(8)?,
        empty_spool_g: r.get(9)?,
        note: r.get(10)?,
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
        for t in &mut list {
            let mine: Vec<&Spool> = spools.iter().filter(|s| t.matches(s)).collect();
            t.spools = mine.len() as i64;
            t.sealed = mine.iter().filter(|s| s.sealed).count() as i64;
            t.remaining_g = mine.iter().map(|s| s.remaining_g()).sum();
        }
        Ok(list)
    }

    pub fn create_filament_type(&self, t: &FilamentTypeInput) -> DbResult<i64> {
        let hex = check(t)?;
        let c = self.c();
        let dup: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM filament_types WHERE material = ?1 COLLATE NOCASE AND subtype = ?2 COLLATE NOCASE
                 AND vendor = ?3 COLLATE NOCASE AND color_name = ?4 COLLATE NOCASE AND color_hex = ?5",
                params![t.material.trim(), t.subtype.trim(), t.vendor.trim(), t.color_name.trim(), hex],
                |r| r.get(0),
            )
            .map_err(err)?;
        if dup > 0 {
            return Err(format!("{} gibt es schon", label(&t.vendor, &t.material, &t.subtype, &t.color_name)));
        }
        c.execute(
            "INSERT INTO filament_types (material, subtype, vendor, color_name, color_hex, diameter, initial_g, price, empty_spool_g, note, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![t.material.trim(), t.subtype.trim(), t.vendor.trim(), t.color_name.trim(), hex, t.diameter, t.initial_g, t.price, t.empty_spool_g, t.note.trim(), now()],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_filament_type(&self, id: i64, t: &FilamentTypeInput) -> DbResult<()> {
        let hex = check(t)?;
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
        assert_eq!((list[0].spools, list[0].sealed), (2, 2));
        assert!((list[0].remaining_g - 2000.0).abs() < 1e-6);
        db.update_filament_type(id, &FilamentTypeInput { price: 21.0, ..t }).unwrap();
        assert_eq!(db.filament_types().unwrap()[0].price, 21.0);
        db.delete_filament_type(id).unwrap();
        assert!(db.filament_types().unwrap().is_empty());
        assert_eq!(db.spools(false).unwrap().len(), 3);
    }
}
