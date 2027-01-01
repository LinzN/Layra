//! Resetting the data (Einstellungen → Daten zurücksetzen), e.g. after trying Layra out.
//!
//! The user picks areas (orders, prints, spools …). Everything that was set up stays:
//! settings, company, logins, tokens, printers, dryers, materials, shipping methods. What is
//! kept is not changed either: a kept spool keeps its weight, a kept article its stock.
//!
//! Order: end the running eBay/Etsy offers of the chosen areas, make a backup, delete.

use crate::db::{Db, DbResult};
use crate::sql::{params, Conn};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The word the user has to type (compared without case).
pub const CONFIRM: &str = "zurücksetzen";

pub struct Area {
    pub key: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// Preselected in the dialog.
    pub on: bool,
    /// Table whose rows are counted for the dialog.
    main: &'static str,
    /// Emptied in this order (children first).
    tables: &'static [&'static str],
}

pub const AREAS: &[Area] = &[
    Area {
        key: "orders",
        label: "Aufträge, Anfragen und Rechnungen",
        hint: "auch hochgeladene Dateien, Versandlabels, eBay- und Etsy-Bestellungen, das Mail-Protokoll und die E-Mails unter Postfach (im Postfach selbst bleiben sie)",
        on: true,
        main: "orders",
        tables: &["order_steps", "order_jobs", "order_items", "order_packaging", "order_files", "ship_labels", "ebay_listings", "ebay_orders", "etsy_orders", "mail_log", "inbox_files", "inbox", "order_notices", "invoice_mails", "customer_mails", "invoices", "ebay_listing_times", "article_requests", "orders"],
    },
    Area {
        key: "jobs",
        label: "Drucke",
        hint: "Druckverlauf mit Verbrauch und Kosten. Ein gerade laufender Druck bleibt.",
        on: true,
        main: "jobs",
        tables: &["spool_notices", "print_notices", "job_usage", "jobs"],
    },
    Area {
        key: "spools",
        label: "Filamentlager",
        hint: "alle Spulen und ihre Zuordnung zu den Druckköpfen",
        on: true,
        main: "spools",
        tables: &["assignments", "dryer_run_spools", "spools"],
    },
    Area {
        key: "packaging",
        label: "Verpackungsmaterial",
        hint: "Kartons, Polster und Klebeband im Lager. Aufträge behalten, womit sie verpackt wurden.",
        on: true,
        main: "packaging",
        tables: &["product_packaging", "packaging"],
    },
    Area {
        key: "dryer_runs",
        label: "Trocknungen",
        hint: "Verlauf der Trockner. Eine gerade laufende Trocknung bleibt.",
        on: true,
        main: "dryer_runs",
        tables: &["dryer_run_spools", "dryer_runs"],
    },
    Area {
        key: "products",
        label: "Artikel und Inventar",
        hint: "mit Bildern, Varianten, Beständen und Lagerbewegungen",
        on: true,
        main: "products",
        tables: &[
            "stock_move_jobs", "stock_moves", "product_packaging", "piece_packaging", "product_images", "text_images", "product_models", "product_variants", "ebay_products", "etsy_products", "products",
        ],
    },
    Area { key: "models", label: "Modell-Bibliothek", hint: "gespeicherte STL- und 3MF-Dateien", on: true, main: "models", tables: &["models"] },
    Area { key: "discounts", label: "Rabattcodes", hint: "", on: true, main: "discount_codes", tables: &["discount_codes"] },
    Area {
        key: "expenses",
        label: "Eigene Kosten",
        hint: "was du in der Übersicht eingetragen hast, z. B. die Verpackungslizenz",
        on: false,
        main: "expenses",
        tables: &["expenses"],
    },
    Area {
        key: "filament_types",
        label: "Filamenttypen",
        hint: "deine Vorlagen für neue Spulen",
        on: false,
        main: "filament_types",
        tables: &["filament_types"],
    },
    Area {
        key: "shop_colors",
        label: "Farben im Shop",
        hint: "welche Farben Kunden je Material wählen können",
        on: false,
        main: "shop_colors",
        tables: &["shop_colors"],
    },
];

/// Tables that a reset never empties. A new table belongs here or into [`AREAS`] (a test checks it).
#[cfg(test)]
const KEPT: &[&str] =
    &["settings", "materials", "printers", "users", "recovery_codes", "sessions", "api_tokens", "shipping_methods", "dryers", "dryer_slots"];

/// Ids that go on after a reset: they are in the SKUs of eBay and Etsy (`LAYRA-P7-V3`), and an
/// offer that is still known there must not match a new article. (SQLite reuses free ids anyway.)
const KEEP_COUNTING: &[&str] = &["products", "product_variants"];

/// A running offer outside of Layra that belongs to an area.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Offer {
    pub area: &'static str,
    /// "ebay" (article), "etsy" (article), "ebay_order" (custom listing) or "coupon".
    pub kind: &'static str,
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ResetInput {
    pub areas: Vec<String>,
    pub confirm: String,
    /// Go on although an offer could not be ended (it then stays online).
    pub force: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResetResult {
    /// Name of the backup made before.
    pub backup: String,
    /// Offers that could not be ended (only with `force`).
    pub left: Vec<String>,
}

fn chosen(keys: &[String]) -> DbResult<Vec<&'static Area>> {
    if let Some(k) = keys.iter().find(|k| !AREAS.iter().any(|a| a.key == k.as_str())) {
        return Err(format!("Unbekannter Bereich: {k}"));
    }
    let list: Vec<&Area> = AREAS.iter().filter(|a| keys.iter().any(|k| k == a.key)).collect();
    if list.is_empty() {
        return Err("Bitte mindestens einen Bereich auswählen".into());
    }
    Ok(list)
}

impl Db {
    pub fn reset_count(&self, a: &Area) -> DbResult<i64> {
        self.c().query_row(&format!("SELECT COUNT(*) FROM {}", a.main), [], |r| r.get(0)).map_err(err)
    }

    pub fn running_offers(&self) -> DbResult<Vec<Offer>> {
        let c = self.c();
        let mut out = Vec::new();
        for (area, kind, sql) in [
            ("products", "ebay", "SELECT e.product_id, COALESCE(p.name, '') FROM ebay_products e LEFT JOIN products p ON p.id = e.product_id WHERE e.status IN ('aktiv', 'entwurf') ORDER BY 1"),
            ("products", "etsy", "SELECT e.product_id, COALESCE(p.name, '') FROM etsy_products e LEFT JOIN products p ON p.id = e.product_id WHERE e.status = 'aktiv' ORDER BY 1"),
            ("orders", "ebay_order", "SELECT l.order_id, COALESCE(o.title, '') FROM ebay_listings l LEFT JOIN orders o ON o.id = l.order_id WHERE l.status = 'aktiv' ORDER BY 1"),
            ("discounts", "coupon", "SELECT id, code FROM discount_codes WHERE ebay_promotion_id != '' ORDER BY 1"),
        ] {
            for r in c.query_all(sql, []).map_err(err)? {
                let (id, name): (i64, String) = (r.get(0usize).map_err(err)?, r.get(1usize).map_err(err)?);
                let name = match kind {
                    "ebay" => format!("eBay-Angebot „{name}“"),
                    "etsy" => format!("Etsy-Angebot „{name}“"),
                    "ebay_order" => format!("eBay-Angebot zu Auftrag {} „{name}“", crate::orders::order_number(id)),
                    _ => format!("eBay-Gutschein {name}"),
                };
                out.push(Offer { area, kind, id, name });
            }
        }
        Ok(out)
    }

    /// Empties the areas in one transaction and clears references to what is gone.
    fn reset_areas(&self, areas: &[&Area]) -> DbResult<()> {
        let has = |k: &str| areas.iter().any(|a| a.key == k);
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        let run = |sql: &str| tx.execute(sql, []).map(|_| ()).map_err(err);
        for a in areas {
            for t in a.tables {
                match (a.key, *t) {
                    // running prints and drying runs go on
                    ("jobs", "job_usage") => run("DELETE FROM job_usage WHERE job_id NOT IN (SELECT id FROM jobs WHERE status = 'running')")?,
                    ("jobs", "spool_notices") => run("DELETE FROM spool_notices WHERE job_id NOT IN (SELECT id FROM jobs WHERE status = 'running')")?,
                    ("jobs", "print_notices") => run("DELETE FROM print_notices WHERE job_id NOT IN (SELECT id FROM jobs WHERE status = 'running')")?,
                    ("jobs", "jobs") => run("DELETE FROM jobs WHERE status != 'running'")?,
                    ("dryer_runs", "dryer_run_spools") => run("DELETE FROM dryer_run_spools WHERE run_id NOT IN (SELECT id FROM dryer_runs WHERE ended IS NULL)")?,
                    ("dryer_runs", "dryer_runs") => run("DELETE FROM dryer_runs WHERE ended IS NOT NULL")?,
                    // orders keep what it cost
                    ("products", "piece_packaging") if !has("orders") => {
                        run("DELETE FROM piece_packaging WHERE order_id IS NULL")?;
                        run("UPDATE piece_packaging SET product_id = 0, variant_id = 0")?;
                    }
                    _ => run(&format!("DELETE FROM {t}"))?,
                }
            }
        }
        if has("orders") {
            run("UPDATE stock_moves SET order_id = NULL")?;
            run("DELETE FROM piece_packaging WHERE product_id = 0")?;
            run("UPDATE piece_packaging SET order_id = NULL")?;
            // old orders must not come back with the next sync
            let now = chrono::Utc::now();
            for (k, v) in [("ebay_orders_since", now.format("%Y-%m-%dT%H:%M:%S.000Z").to_string()), ("etsy_orders_since", now.timestamp().to_string())] {
                tx.execute("INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![k, v]).map_err(err)?;
            }
        }
        if has("jobs") {
            run("UPDATE order_items SET job_id = NULL WHERE job_id NOT IN (SELECT id FROM jobs)")?;
            run("DELETE FROM order_jobs WHERE job_id NOT IN (SELECT id FROM jobs)")?;
            run("UPDATE stock_moves SET job_id = NULL WHERE job_id NOT IN (SELECT id FROM jobs)")?;
            run("DELETE FROM stock_move_jobs WHERE job_id NOT IN (SELECT id FROM jobs)")?;
            run("UPDATE piece_packaging SET job_id = NULL WHERE job_id NOT IN (SELECT id FROM jobs)")?;
        }
        if has("spools") {
            run("UPDATE job_usage SET spool_id = NULL")?;
        }
        if has("packaging") {
            run("UPDATE order_packaging SET packaging_id = NULL")?;
            run("UPDATE piece_packaging SET packaging_id = NULL")?;
        }
        if has("models") {
            run("UPDATE jobs SET model_id = NULL")?;
            run("UPDATE product_models SET library_id = NULL")?;
            run("UPDATE product_variants SET model_id = NULL, cost = 0, calc = ''")?;
        }
        for t in areas.iter().flat_map(|a| a.tables).filter(|t| !KEEP_COUNTING.contains(t)) {
            restart_ids(&tx, t)?;
        }
        tx.commit().map_err(err)?;
        if !c.is_postgres() {
            let _ = c.execute_batch("VACUUM"); // give the space of files and pictures back
        }
        drop(c);
        let emptied: Vec<&str> = areas.iter().flat_map(|a| a.tables).copied().collect();
        crate::ebay_switch::forget(self, &emptied)
    }

    fn set_offer_enabled(&self, o: &Offer, on: bool) -> DbResult<()> {
        let t = if o.kind == "etsy" { "etsy_products" } else { "ebay_products" };
        self.c().execute(&format!("UPDATE {t} SET enabled = ?2 WHERE product_id = ?1"), params![o.id, on as i64]).map_err(err)?;
        Ok(())
    }
}

/// PostgreSQL: the next id follows the highest one left (SQLite does that by itself).
fn restart_ids(c: &Conn, table: &str) -> DbResult<()> {
    if c.is_postgres() && c.has_column(table, "id").map_err(err)? {
        c.query_all(
            &format!("SELECT setval(pg_get_serial_sequence('{table}', 'id'), COALESCE((SELECT MAX(id) FROM {table}), 0) + 1, false)"),
            [],
        )
        .map_err(err)?;
    }
    Ok(())
}

async fn end_offer(db: &Db, o: &Offer) -> DbResult<()> {
    match o.kind {
        "ebay" | "etsy" => {
            db.set_offer_enabled(o, false)?;
            let r = if o.kind == "etsy" {
                crate::etsy_products::sync(db, o.id).await.map(|_| ())
            } else {
                crate::ebay_products::sync(db, o.id).await.map(|_| ())
            };
            if r.is_err() {
                db.set_offer_enabled(o, true)?; // still online, so the article stays as it was
            }
            r
        }
        "ebay_order" => crate::ebay::end_listing(db, o.id).await.map(|_| ()),
        _ => match db.discount_code_by_id(o.id)? {
            Some(d) => crate::ebay_coupons::remove(db, &d).await,
            None => Ok(()),
        },
    }
}

pub async fn run(db: Arc<Db>, input: ResetInput) -> Result<ResetResult, String> {
    if input.confirm.trim().to_lowercase() != CONFIRM {
        return Err(format!("Bitte zur Bestätigung „{CONFIRM}“ eintippen"));
    }
    let areas = chosen(&input.areas)?;
    let mut left = Vec::new();
    for o in db.running_offers()?.into_iter().filter(|o| areas.iter().any(|a| a.key == o.area)) {
        if let Err(e) = end_offer(&db, &o).await {
            if !input.force {
                return Err(format!("{} ließ sich nicht beenden, es wurden keine Daten gelöscht: {e}", o.name));
            }
            tracing::warn!("Zurücksetzen: {} ließ sich nicht beenden: {e}", o.name);
            left.push(o.name);
        }
    }
    let backup = crate::backup::before(db, "vor-zuruecksetzen", move |db| db.reset_areas(&areas)).await?;
    tracing::warn!("Daten zurückgesetzt ({}), vorheriger Stand gesichert als {backup}", input.areas.join(", "));
    Ok(ResetResult { backup, left })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput, ProductInput};

    fn all() -> Vec<String> {
        AREAS.iter().map(|a| a.key.to_string()).collect()
    }

    fn count(db: &Db, table: &str) -> i64 {
        db.c().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    /// Database with something in (nearly) every area and its own backup folder.
    fn filled(name: &str) -> (Arc<Db>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("layra-reset-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Arc::new(Db::open_memory());
        db.save_backup_settings(&crate::backup::BackupSettings { dir: dir.to_string_lossy().into(), ..Default::default() }).unwrap();
        db.create_user("niklas", "ein-langes-passwort").unwrap();
        let spool = db.create_spools(&Default::default()).unwrap()[0];
        let done = db.create_job("u1", "a.gcode", Some(0)).unwrap();
        db.add_usage(done, 0, Some(spool), 1000.0).unwrap();
        db.finish_job(done, "finished").unwrap();
        let running = db.create_job("u1", "b.gcode", Some(0)).unwrap();
        db.add_usage(running, 0, Some(spool), 1000.0).unwrap();
        let pid = db.create_product(&ProductInput { name: "Vase".into(), price: 10.0, stock: Some(3), ..Default::default() }).unwrap();
        db.add_product_image(pid, "a.png", "image/png", b"\x89PNG\r\n\x1a\n\0").unwrap();
        let oid = db.create_order(&OrderInput { customer_name: "Erika Muster".into(), ..Default::default() }).unwrap();
        db.add_item(oid, &ItemInput { job_id: Some(done), description: "Vase".into(), unit_price: 10.0, ..Default::default() }).unwrap();
        db.create_invoice(oid, &Default::default()).unwrap();
        (db, dir)
    }

    fn input(areas: Vec<String>) -> ResetInput {
        ResetInput { areas, confirm: "Zurücksetzen".into(), force: false }
    }

    /// Every table is either emptied by an area or on the list of kept ones.
    #[test]
    fn every_table_is_decided() {
        let db = Db::open_memory();
        for t in db.c().tables().unwrap() {
            let in_area = AREAS.iter().any(|a| a.tables.contains(&t.as_str()));
            assert!(in_area != KEPT.contains(&t.as_str()), "Tabelle {t}: in reset.rs unter AREAS oder KEPT eintragen");
        }
    }

    #[tokio::test]
    async fn everything_but_the_setup_goes() {
        let (db, dir) = filled("all");
        let printers = count(&db, "printers");
        let r = run(db.clone(), input(all())).await.unwrap();
        assert!(r.backup.contains("vor-zuruecksetzen") && r.left.is_empty());
        for t in AREAS.iter().flat_map(|a| a.tables) {
            let want = i64::from(matches!(*t, "jobs" | "job_usage")); // the running print
            assert_eq!(count(&db, t), want, "{t}");
        }
        assert_eq!(db.running_job("u1").unwrap().unwrap().filename, "b.gcode");
        assert_eq!((count(&db, "users"), count(&db, "printers")), (1, printers));
        assert!(count(&db, "materials") > 0);
        assert!(!db.backup_settings().dir.is_empty());
        assert!(db.setting("ebay_orders_since").unwrap().ends_with(".000Z"));

        // new invoices get the usual number
        let oid = db.create_order(&OrderInput { customer_name: "Neu".into(), ..Default::default() }).unwrap();
        db.add_item(oid, &ItemInput { description: "Vase".into(), unit_price: 10.0, ..Default::default() }).unwrap();
        let inv = db.create_invoice(oid, &Default::default()).unwrap();
        assert_eq!(db.invoice(inv).unwrap().unwrap().number.len(), "RE-20261225-48213".len());

        // and the backup brings everything back
        let zip = std::fs::File::open(dir.join(&r.backup)).unwrap();
        crate::backup::restore(db.clone(), zip).await.unwrap();
        assert_eq!((count(&db, "jobs"), count(&db, "spools"), count(&db, "products")), (2, 1, 1));
        assert_eq!(db.orders().unwrap()[0].customer_name, "Erika Muster");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn what_is_kept_stays_as_it_is() {
        let (db, dir) = filled("some");
        let spool = db.spools(true).unwrap()[0].clone();
        run(db.clone(), input(vec!["jobs".into()])).await.unwrap();
        assert_eq!(db.spools(true).unwrap()[0], spool);
        assert_eq!(count(&db, "jobs"), 1);
        assert_eq!(count(&db, "invoices"), 1);
        let oid = db.orders().unwrap()[0].id;
        let items = db.items(oid).unwrap();
        assert_eq!((items.len(), items[0].job_id), (1, None));
        assert!(db.setting("ebay_orders_since").is_none());

        run(db.clone(), input(vec!["spools".into(), "orders".into()])).await.unwrap();
        assert_eq!((count(&db, "spools"), count(&db, "orders"), count(&db, "order_items"), count(&db, "products")), (0, 0, 0, 1));
        assert_eq!(db.products().unwrap()[0].stock, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn nothing_goes_without_confirmation_or_with_running_offers() {
        let (db, dir) = filled("no");
        assert!(run(db.clone(), ResetInput { confirm: "ja".into(), ..input(all()) }).await.is_err());
        assert!(run(db.clone(), input(vec![])).await.is_err());
        assert!(run(db.clone(), input(vec!["users".into()])).await.is_err());
        // offer online, but eBay is not connected
        let pid = db.products().unwrap()[0].id;
        db.c()
            .execute("INSERT INTO ebay_products (product_id, enabled, title, offer_id, listing_id, status) VALUES (?1, 1, 'Vase rot', 'o1', '111', 'aktiv')", params![pid])
            .unwrap();
        let e = run(db.clone(), input(all())).await.unwrap_err();
        assert!(e.contains("eBay-Angebot „Vase“"), "{e}");
        assert_eq!((count(&db, "orders"), count(&db, "products")), (1, 1));
        let ep = db.ebay_product(pid).unwrap().unwrap();
        assert!(ep.enabled && ep.status == "aktiv" && ep.title == "Vase rot");
        assert!(!dir.exists(), "no backup either");
        // other areas are not affected by it
        run(db.clone(), input(vec!["models".into()])).await.unwrap();
        let r = run(db.clone(), ResetInput { force: true, ..input(all()) }).await.unwrap();
        assert_eq!((r.left.len(), count(&db, "products"), count(&db, "ebay_products")), (1, 0, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
