//! Model library: STL/3MF/OBJ/AMF files kept centrally in Layra (in the database, so every
//! backup holds them). Each model has a rendered preview. Prints (jobs) point to a model
//! (`jobs.model_id`, set by hand or automatically when the printed file has the model's name),
//! articles take a copy of it as their 3D model (`product_models.library_id`), and orders get
//! a copy as an order file.

use crate::db::{now, Db, DbResult};
use crate::sql::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Version of the preview drawing; stored previews of an older one are drawn again once.
/// 2: pure white background (eBay pictures). 3: colors of parts with the same number in several objects.
const PREVIEW_STYLE: &str = "3";

/// Draws the stored previews of library models and article models again after the look of
/// the previews changed. Runs once in the background, one model after the other.
pub async fn redraw_previews(db: std::sync::Arc<Db>) {
    if db.setting("preview_style").as_deref() == Some(PREVIEW_STYLE) {
        return;
    }
    let (mut models, mut articles) = (0, 0);
    for id in db.model_ids_with_preview().unwrap_or_default() {
        let Ok(Some((name, data))) = db.model_source(id) else { continue };
        if let Ok(png) = crate::preview::render_async(name, data).await {
            if db.set_model_preview(id, &png).is_ok() {
                models += 1;
            }
        }
    }
    for pid in db.product_model_ids().unwrap_or_default() {
        let Ok(Some((name, _, data))) = db.product_model_file(pid) else { continue };
        if let Ok(png) = crate::preview::render_async(name, data).await {
            if db.set_product_model_preview(pid, &png).is_ok() {
                articles += 1;
            }
        }
    }
    if models + articles > 0 {
        tracing::info!("Vorschaubilder neu gezeichnet: {models} Modelle, {articles} Artikel");
    }
    let _ = db.set_setting("preview_style", PREVIEW_STYLE);
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS models (
    id           INTEGER PRIMARY KEY,
    name         TEXT NOT NULL,
    category     TEXT NOT NULL DEFAULT '',
    note         TEXT NOT NULL DEFAULT '',
    file_name    TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size         INTEGER NOT NULL DEFAULT 0,
    data         BLOB NOT NULL,
    preview      BLOB NOT NULL,
    created      TEXT NOT NULL,
    updated      TEXT NOT NULL
);
"#;

/// Columns of other tables (table, column, definition).
pub const MIGRATIONS: &[(&str, &str, &str)] = &[
    ("jobs", "model_id", "INTEGER"),
    ("product_models", "library_id", "INTEGER"),
    // the preview is also a picture next to the article's own photos (eBay, Etsy)
    ("product_models", "with_photos", "INTEGER NOT NULL DEFAULT 0"),
];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Model {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub note: String,
    pub file_name: String,
    pub content_type: String,
    pub size: i64,
    /// A preview picture could be drawn.
    pub has_preview: bool,
    pub created: String,
    pub updated: String,
}

/// What the user edits of a model.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ModelInput {
    pub name: String,
    pub category: String,
    pub note: String,
}

const COLS: &str = "id, name, category, note, file_name, content_type, size, length(preview), created, updated";

fn row(r: &crate::sql::Row) -> crate::sql::Result<Model> {
    Ok(Model {
        id: r.get(0)?,
        name: r.get(1)?,
        category: r.get(2)?,
        note: r.get(3)?,
        file_name: r.get(4)?,
        content_type: r.get(5)?,
        size: r.get(6)?,
        has_preview: r.get::<_, Option<i64>>(7)?.unwrap_or(0) > 0,
        created: r.get(8)?,
        updated: r.get(9)?,
    })
}

/// "Halter_V2_PLA_0.2mm.gcode.3mf" → "halter_v2_pla_0.2mm": file name without folders and
/// without the model/print extensions, lower case.
pub fn stem(name: &str) -> String {
    let mut s = name.rsplit(['/', '\\']).next().unwrap_or(name).trim().to_lowercase();
    loop {
        let before = s.len();
        for ext in [".gcode", ".bgcode", ".gco", ".g", ".3mf", ".stl", ".obj", ".amf", ".step", ".stp"] {
            if s.ends_with(ext) && s.len() > ext.len() {
                s.truncate(s.len() - ext.len());
            }
        }
        if s.len() == before {
            return s;
        }
    }
}

/// Name for a new model from its file name: without extension, "_" as spaces.
pub fn name_from_file(file: &str) -> String {
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    let lower = base.to_lowercase();
    let mut end = base.len();
    for ext in [".gcode.3mf", ".3mf", ".stl", ".obj", ".amf"] {
        if lower.ends_with(ext) {
            end = base.len() - ext.len();
            break;
        }
    }
    let n = base[..end].replace('_', " ").trim().to_string();
    if n.is_empty() {
        base.to_string()
    } else {
        n
    }
}

/// Accepted files: 3D models Layra can draw.
pub fn check_file(name: &str) -> DbResult<()> {
    if crate::preview::is_model(name) {
        Ok(())
    } else {
        Err(format!("{name} ist kein 3D-Modell (STL, 3MF, OBJ, AMF)"))
    }
}

impl Db {
    pub fn models(&self) -> DbResult<Vec<Model>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM models ORDER BY name COLLATE NOCASE, id")).map_err(err)?;
        let rows = st.query_map([], row).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn model(&self, id: i64) -> DbResult<Option<Model>> {
        self.c().query_row(&format!("SELECT {COLS} FROM models WHERE id = ?1"), params![id], row).optional().map_err(err)
    }

    /// Adds a model; `preview` may be empty when no picture could be drawn.
    pub fn add_model(&self, m: &ModelInput, file_name: &str, content_type: &str, data: &[u8], preview: &[u8]) -> DbResult<i64> {
        check_file(file_name)?;
        let name = if m.name.trim().is_empty() { name_from_file(file_name) } else { m.name.trim().to_string() };
        let c = self.c();
        let ts = now();
        c.execute(
            "INSERT INTO models (name, category, note, file_name, content_type, size, data, preview, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![name, m.category.trim(), m.note.trim(), file_name, content_type, data.len() as i64, data, preview, ts],
        )
        .map_err(err)?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_model(&self, id: i64, m: &ModelInput) -> DbResult<()> {
        if m.name.trim().is_empty() {
            return Err("Bitte einen Namen angeben".into());
        }
        let n = self
            .c()
            .execute(
                "UPDATE models SET name = ?2, category = ?3, note = ?4, updated = ?5 WHERE id = ?1",
                params![id, m.name.trim(), m.category.trim(), m.note.trim(), now()],
            )
            .map_err(err)?;
        if n == 0 {
            return Err("Modell nicht gefunden".into());
        }
        Ok(())
    }

    /// New version of the file. Articles that use the model get it too.
    /// Returns the articles changed.
    pub fn replace_model_file(&self, id: i64, file_name: &str, content_type: &str, data: &[u8], preview: &[u8]) -> DbResult<Vec<i64>> {
        check_file(file_name)?;
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let n = tx
            .execute(
                "UPDATE models SET file_name = ?2, content_type = ?3, size = ?4, data = ?5, preview = ?6, updated = ?7 WHERE id = ?1",
                params![id, file_name, content_type, data.len() as i64, data, preview, now()],
            )
            .map_err(err)?;
        if n == 0 {
            return Err("Modell nicht gefunden".into());
        }
        let products: Vec<i64> = tx
            .query_all("SELECT product_id FROM product_models WHERE library_id = ?1", params![id])
            .map_err(err)?
            .iter()
            .map(|r| r.get::<_, i64>(0))
            .collect::<Result<_, _>>()
            .map_err(err)?;
        if !preview.is_empty() {
            tx.execute(
                "UPDATE product_models SET name = ?2, content_type = ?3, data = ?4, preview = ?5, eps_url = '', parts = '', created = ?6 WHERE library_id = ?1",
                params![id, file_name, content_type, data, preview, now()],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        crate::parcel::MODEL_CHANGED.notify_one();
        Ok(if preview.is_empty() { Vec::new() } else { products })
    }

    /// Deletes the model. Prints lose the link, articles and orders keep their copy. Variants have
    /// none, so it stays as long as one of them is printed from it.
    pub fn delete_model(&self, id: i64) -> DbResult<()> {
        let used = self.variants_of_model(id)?;
        if !used.is_empty() {
            return Err(format!("Aus diesem Modell entsteht noch {}. Nimm es dort zuerst heraus.", used.join(", ")));
        }
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute("UPDATE jobs SET model_id = NULL WHERE model_id = ?1", params![id]).map_err(err)?;
        tx.execute("UPDATE product_models SET library_id = NULL WHERE library_id = ?1", params![id]).map_err(err)?;
        tx.execute("DELETE FROM models WHERE id = ?1", params![id]).map_err(err)?;
        tx.commit().map_err(err)
    }

    /// (file name, content type, file)
    pub fn model_file(&self, id: i64) -> DbResult<Option<(String, String, Vec<u8>)>> {
        self.c()
            .query_row("SELECT file_name, content_type, data FROM models WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(err)
    }

    fn model_ids_with_preview(&self) -> DbResult<Vec<i64>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id FROM models WHERE length(preview) > 0 ORDER BY id").map_err(err)?;
        let rows = st.query_map(params![], |r| r.get(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// (file name, file) of a library model.
    fn model_source(&self, id: i64) -> DbResult<Option<(String, Vec<u8>)>> {
        self.c()
            .query_row("SELECT file_name, data FROM models WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(err)
    }

    fn set_model_preview(&self, id: i64, preview: &[u8]) -> DbResult<()> {
        self.c().execute("UPDATE models SET preview = ?2 WHERE id = ?1", params![id, preview]).map_err(err)?;
        Ok(())
    }

    fn product_model_ids(&self) -> DbResult<Vec<i64>> {
        let c = self.c();
        let mut st = c.prepare("SELECT product_id FROM product_models ORDER BY product_id").map_err(err)?;
        let rows = st.query_map(params![], |r| r.get(0)).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    /// New preview of an article's model; eBay gets it with the next upload of the article.
    fn set_product_model_preview(&self, product_id: i64, preview: &[u8]) -> DbResult<()> {
        self.c()
            .execute("UPDATE product_models SET preview = ?2, eps_url = '' WHERE product_id = ?1", params![product_id, preview])
            .map_err(err)?;
        Ok(())
    }

    pub fn model_preview(&self, id: i64) -> DbResult<Option<Vec<u8>>> {
        Ok(self
            .c()
            .query_row("SELECT preview FROM models WHERE id = ?1", params![id], |r| r.get::<_, Vec<u8>>(0))
            .optional()
            .map_err(err)?
            .filter(|p| !p.is_empty()))
    }

    /// Links a print to a model (None removes the link).
    pub fn set_job_model(&self, job_id: i64, model_id: Option<i64>) -> DbResult<()> {
        if let Some(m) = model_id {
            if self.model(m)?.is_none() {
                return Err("Modell nicht gefunden".into());
            }
        }
        let n = self.c().execute("UPDATE jobs SET model_id = ?2 WHERE id = ?1", params![job_id, model_id]).map_err(err)?;
        if n == 0 {
            return Err("Druck nicht gefunden".into());
        }
        Ok(())
    }

    /// The model a print is linked to.
    pub fn job_model(&self, job_id: i64) -> DbResult<Option<i64>> {
        let model: Option<Option<i64>> = self.c().query_row("SELECT model_id FROM jobs WHERE id = ?1", params![job_id], |r| r.get(0)).optional().map_err(err)?;
        Ok(model.flatten())
    }

    /// job id → model id of all linked prints.
    pub fn job_models(&self) -> DbResult<BTreeMap<i64, i64>> {
        let rows = self.c().query_all("SELECT id, model_id FROM jobs WHERE model_id IS NOT NULL", []).map_err(err)?;
        rows.iter().map(|r| Ok((r.get::<_, i64>(0).map_err(err)?, r.get::<_, i64>(1).map_err(err)?))).collect()
    }

    /// Model whose name or file name is the name of the printed file, if exactly one fits.
    pub fn model_for_file(&self, filename: &str) -> DbResult<Option<i64>> {
        let s = stem(filename);
        if s.is_empty() {
            return Ok(None);
        }
        let rows = self.c().query_all("SELECT id, name, file_name FROM models", []).map_err(err)?;
        let mut hits = Vec::new();
        for r in &rows {
            let (id, name, file): (i64, String, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?, r.get(2).map_err(err)?);
            if stem(&file) == s || name.trim().to_lowercase() == s || stem(&name.replace(' ', "_")) == s {
                hits.push(id);
            }
        }
        hits.dedup();
        Ok(if hits.len() == 1 { Some(hits[0]) } else { None })
    }

    /// Links a new print to the model of its file, if there is one.
    pub fn auto_link_job(&self, job_id: i64, filename: &str) -> DbResult<Option<i64>> {
        let m = self.model_for_file(filename)?;
        if let Some(m) = m {
            self.c().execute("UPDATE jobs SET model_id = ?2 WHERE id = ?1 AND model_id IS NULL", params![job_id, m]).map_err(err)?;
        }
        Ok(m)
    }

    /// Gives the article a copy of the model as its 3D model.
    pub fn set_product_model_from_library(&self, product_id: i64, model_id: i64) -> DbResult<()> {
        let (name, ct, data) = self.model_file(model_id)?.ok_or_else(|| "Modell nicht gefunden".to_string())?;
        let preview = self.model_preview(model_id)?.ok_or_else(|| format!("Für {name} gibt es kein Vorschaubild"))?;
        self.set_product_model(product_id, &name, &ct, &data, &preview)?;
        self.c()
            .execute("UPDATE product_models SET library_id = ?2 WHERE product_id = ?1", params![product_id, model_id])
            .map_err(err)?;
        Ok(())
    }

    /// model id → articles (id, name) that use it, themselves or for a variant.
    pub fn model_products(&self) -> DbResult<BTreeMap<i64, Vec<(i64, String)>>> {
        let rows = self
            .c()
            .query_all(
                "SELECT m.library_id, p.id, p.name FROM product_models m JOIN products p ON p.id = m.product_id WHERE m.library_id IS NOT NULL
                 UNION SELECT v.model_id, p.id, p.name FROM product_variants v JOIN products p ON p.id = v.product_id WHERE v.model_id IS NOT NULL
                 ORDER BY 3",
                [],
            )
            .map_err(err)?;
        let mut out: BTreeMap<i64, Vec<(i64, String)>> = BTreeMap::new();
        for r in &rows {
            out.entry(r.get(0).map_err(err)?).or_default().push((r.get(1).map_err(err)?, r.get(2).map_err(err)?));
        }
        Ok(out)
    }

    /// Library id of the article's model, if it came from the library.
    pub fn product_model_library(&self, product_id: i64) -> DbResult<Option<i64>> {
        Ok(self
            .c()
            .query_row("SELECT library_id FROM product_models WHERE product_id = ?1", params![product_id], |r| r.get::<_, Option<i64>>(0))
            .optional()
            .map_err(err)?
            .flatten())
    }

    /// Copies the model into the order's files. Returns the file id.
    pub fn add_model_to_order(&self, model_id: i64, order_id: i64) -> DbResult<i64> {
        let (name, ct, data) = self.model_file(model_id)?.ok_or_else(|| "Modell nicht gefunden".to_string())?;
        self.order(order_id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
        self.add_file(order_id, &name, &ct, &data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems() {
        assert_eq!(stem("Halter_V2.gcode.3mf"), "halter_v2");
        assert_eq!(stem("/sd/gcodes/Benchy.gcode"), "benchy");
        assert_eq!(stem("Benchy.STL"), "benchy");
        assert_eq!(stem("plate.3mf"), "plate");
        assert_eq!(name_from_file("Halter_V2.gcode.3mf"), "Halter V2");
        assert_eq!(name_from_file("Vase.stl"), "Vase");
    }

    #[tokio::test]
    async fn old_previews_are_drawn_again_once() {
        let db = std::sync::Arc::new(Db::open_memory());
        let stl = b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
        let id = db.add_model(&ModelInput::default(), "Teil.stl", "model/stl", stl, b"OLD").unwrap();
        let pid = db.create_product(&crate::orders::ProductInput { name: "Teil".into(), ..Default::default() }).unwrap();
        db.set_product_model(pid, "teil.stl", "model/stl", stl, b"OLD").unwrap();
        db.set_model_url(pid, "https://i.ebayimg.com/alt", "").unwrap();
        redraw_previews(db.clone()).await;
        let png = db.model_preview(id).unwrap().unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(db.product_model_preview(pid).unwrap().unwrap(), (png, String::new()), "new picture, uploaded to eBay again");
        assert_eq!(db.setting("preview_style").as_deref(), Some(PREVIEW_STYLE));
        // only once
        db.set_product_model(pid, "teil.stl", "model/stl", stl, b"OLD").unwrap();
        redraw_previews(db.clone()).await;
        assert_eq!(db.product_model_preview(pid).unwrap().unwrap().0, b"OLD");
    }

    #[test]
    fn library_links() {
        let db = Db::open_memory();
        let stl = b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
        let id = db.add_model(&ModelInput::default(), "Benchy_Boot.stl", "model/stl", stl, b"PNG").unwrap();
        let m = db.model(id).unwrap().unwrap();
        assert_eq!(m.name, "Benchy Boot");
        assert!(m.has_preview);
        assert!(db.add_model(&ModelInput::default(), "notes.txt", "text/plain", b"x", b"").is_err());

        // a print of the same file is linked automatically
        let job = db.create_job("p1", "Benchy_Boot.gcode", None).unwrap();
        assert_eq!(db.auto_link_job(job, "Benchy_Boot.gcode").unwrap(), Some(id));
        assert_eq!(db.job_models().unwrap().get(&job), Some(&id));
        let other = db.create_job("p1", "Something.gcode", None).unwrap();
        assert_eq!(db.auto_link_job(other, "Something.gcode").unwrap(), None);
        db.set_job_model(other, Some(id)).unwrap();
        db.set_job_model(other, None).unwrap();
        assert!(db.set_job_model(other, Some(9999)).is_err());

        // article copy follows a new version of the file
        let pid = db.create_product(&crate::orders::ProductInput { name: "Boot".into(), ..Default::default() }).unwrap();
        db.set_product_model_from_library(pid, id).unwrap();
        assert_eq!(db.product_model_library(pid).unwrap(), Some(id));
        assert_eq!(db.model_products().unwrap().get(&id).unwrap()[0].1, "Boot");
        let changed = db.replace_model_file(id, "Benchy_Boot_v2.stl", "model/stl", stl, b"PNG2").unwrap();
        assert_eq!(changed, vec![pid]);
        assert_eq!(db.product_model_preview(pid).unwrap().unwrap().0, b"PNG2".to_vec());

        // copy into an order
        let o = db.create_order(&crate::orders::OrderInput::default()).unwrap();
        let f = db.add_model_to_order(id, o).unwrap();
        assert_eq!(db.file(f).unwrap().unwrap().0.name, "Benchy_Boot_v2.stl");

        // deleting keeps the copies, prints lose the link
        db.delete_model(id).unwrap();
        assert!(db.job_models().unwrap().is_empty());
        assert!(db.product_model_preview(pid).unwrap().is_some());
        assert_eq!(db.product_model_library(pid).unwrap(), None);
    }
}
