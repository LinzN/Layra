//! Switching between eBay's test site (sandbox) and the real eBay. Keys, connection, policies,
//! offers, categories and uploaded pictures belong to one of them and mean nothing on the other. Layra puts
//! them aside on a switch and starts clean. Switching back brings them out again.

use crate::db::{Db, DbResult};
use crate::ebay::EbaySettings;
use crate::sql::{params, Value as Cell};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Setting with what belongs to the site that is not in use.
const ASIDE: &str = "ebay_other";
const SINCE: &str = "ebay_orders_since";

/// Columns that belong to an eBay account. Without one they are empty or 0.
struct Place {
    table: &'static str,
    key: &'static str,
    text: &'static [&'static str],
    numbers: &'static [&'static str],
}

const PLACES: &[Place] = &[
    // not offered on the other site until somebody says so: a listing costs money there. The sandbox
    // finds categories at random, so each article gets a new one on the real eBay.
    Place {
        table: "ebay_products",
        key: "product_id",
        text: &["offer_id", "listing_id", "url", "status", "error", "synced", "group_key", "pushed", "ends", "category_id"],
        numbers: &["enabled", "draft", "sold", "price", "waiting"],
    },
    Place { table: "product_variants", key: "id", text: &["offer_id"], numbers: &["sold"] },
    Place { table: "product_images", key: "id", text: &["eps_url", "eps_until"], numbers: &[] },
    Place { table: "text_images", key: "id", text: &["eps_url", "eps_until"], numbers: &[] },
    Place { table: "product_models", key: "product_id", text: &["eps_url", "eps_until"], numbers: &[] },
    Place { table: "shipping_methods", key: "id", text: &["ebay_policy", "ebay_pushed", "ebay_error"], numbers: &[] },
    Place { table: "discount_codes", key: "id", text: &["ebay_promotion_id", "ebay_status", "ebay_error", "ebay_pushed"], numbers: &["ebay"] },
];

type Rows = BTreeMap<i64, Map<String, Value>>;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Aside {
    sandbox: bool,
    client_id: String,
    client_secret: String,
    ru_name: String,
    refresh_token: String,
    refresh_expires: String,
    payment_policy: String,
    return_policy: String,
    fulfillment_policy: String,
    category_id: String,
    orders_since: Option<String>,
    /// Table → row → columns.
    rows: BTreeMap<String, Rows>,
    /// Running listings of orders: order → offer.
    listings: BTreeMap<i64, String>,
}

impl Place {
    fn columns(&self) -> impl Iterator<Item = &'static str> {
        self.text.iter().chain(self.numbers).copied()
    }

    /// All rows that have something of eBay.
    fn read(&self, db: &Db) -> DbResult<Rows> {
        let used: Vec<String> = self.text.iter().map(|c| format!("{c} <> ''")).chain(self.numbers.iter().map(|c| format!("{c} <> 0"))).collect();
        let sql = format!("SELECT {}, {} FROM {} WHERE {}", self.key, self.columns().collect::<Vec<_>>().join(", "), self.table, used.join(" OR "));
        let mut out = Rows::new();
        for r in db.c().query_all(&sql, []).map_err(err)? {
            let mut row = Map::new();
            for (i, c) in self.columns().enumerate() {
                let v = match r.get::<_, Cell>(i + 1).map_err(err)? {
                    Cell::Int(n) => json!(n),
                    Cell::Real(n) => json!(n),
                    Cell::Text(t) => json!(t),
                    _ => continue,
                };
                row.insert(c.into(), v);
            }
            out.insert(r.get(0usize).map_err(err)?, row);
        }
        Ok(out)
    }

    fn clear(&self, db: &Db) -> DbResult<()> {
        let set: Vec<String> = self.text.iter().map(|c| format!("{c} = ''")).chain(self.numbers.iter().map(|c| format!("{c} = 0"))).collect();
        db.c().execute(&format!("UPDATE {} SET {}", self.table, set.join(", ")), []).map_err(err)?;
        Ok(())
    }

    fn write(&self, db: &Db, rows: &Rows) -> DbResult<()> {
        for (id, row) in rows {
            let known: Vec<(&str, Cell)> = self
                .columns()
                .filter_map(|c| {
                    let cell = match row.get(c)? {
                        Value::String(t) => Cell::Text(t.clone()),
                        Value::Number(n) => n.as_i64().map_or_else(|| Cell::Real(n.as_f64().unwrap_or(0.0)), Cell::Int),
                        _ => return None,
                    };
                    Some((c, cell))
                })
                .collect();
            if known.is_empty() {
                continue;
            }
            let set: Vec<String> = known.iter().enumerate().map(|(i, (c, _))| format!("{c} = ?{}", i + 2)).collect();
            let values: Vec<Cell> = std::iter::once(Cell::Int(*id)).chain(known.into_iter().map(|x| x.1)).collect();
            db.c().execute(&format!("UPDATE {} SET {} WHERE {} = ?1", self.table, set.join(", "), self.key), &values[..]).map_err(err)?;
        }
        Ok(())
    }
}

/// Saves the settings from the browser, after everything that is just talking to eBay is done.
pub async fn save(db: &Db, s: EbaySettings) -> DbResult<()> {
    if s.sandbox == db.ebay_settings().sandbox {
        return db.save_ebay_settings(s);
    }
    let _articles = crate::ebay_products::UPDATE.lock().await;
    let _orders = crate::ebay::LISTING.lock().await;
    let _policies = crate::policies::LOCK.lock().await;
    db.save_ebay_settings(s)
}

/// Changes the site: `s` are the new settings as they come from the form, `old` the stored ones.
/// Runs in the transaction that saves `s`.
pub fn switch(db: &Db, old: &EbaySettings, s: &mut EbaySettings) -> DbResult<()> {
    let back: Aside = db.setting_json(ASIDE).filter(|a: &Aside| a.sandbox == s.sandbox).unwrap_or_default();
    let mut aside = Aside {
        sandbox: old.sandbox,
        client_id: old.client_id.clone(),
        client_secret: old.client_secret.clone(),
        ru_name: old.ru_name.clone(),
        refresh_token: old.refresh_token.clone(),
        refresh_expires: old.refresh_expires.clone(),
        payment_policy: old.payment_policy.clone(),
        return_policy: old.return_policy.clone(),
        fulfillment_policy: old.fulfillment_policy.clone(),
        category_id: old.category_id.clone(),
        orders_since: db.setting(SINCE),
        ..Aside::default()
    };

    // the keys of this site, unless others were entered
    let typed = s.client_id.trim() != old.client_id.trim() || s.client_secret != old.client_secret;
    let same = s.client_id.trim() == back.client_id && [&old.client_secret, &back.client_secret].contains(&&s.client_secret);
    (s.refresh_token, s.refresh_expires) = Default::default();
    if !back.client_id.is_empty() && (!typed || same) {
        (s.client_id, s.client_secret, s.ru_name) = (back.client_id, back.client_secret, back.ru_name);
        (s.refresh_token, s.refresh_expires) = (back.refresh_token, back.refresh_expires);
    }
    for (new, was, other) in [
        (&mut s.payment_policy, &old.payment_policy, back.payment_policy),
        (&mut s.return_policy, &old.return_policy, back.return_policy),
        (&mut s.fulfillment_policy, &old.fulfillment_policy, back.fulfillment_policy),
        (&mut s.category_id, &old.category_id, back.category_id),
    ] {
        if new == was {
            *new = other;
        }
    }

    let none = Rows::new();
    for p in PLACES {
        aside.rows.insert(p.table.into(), p.read(db)?);
        p.clear(db)?;
        p.write(db, back.rows.get(p.table).unwrap_or(&none))?;
    }
    for l in db.active_listings()? {
        aside.listings.insert(l.order_id, l.offer_id);
    }
    // a quote with such a listing is not valid any more, it needs a new one
    db.c().execute("UPDATE ebay_listings SET status = 'beendet', checked = ?1 WHERE status = 'aktiv'", params![crate::db::now()]).map_err(err)?;
    for (order, offer) in &back.listings {
        db.c()
            .execute("UPDATE ebay_listings SET status = 'aktiv' WHERE order_id = ?1 AND offer_id = ?2 AND status = 'beendet'", params![order, offer])
            .map_err(err)?;
    }
    match back.orders_since {
        Some(t) => db.set_setting(SINCE, &t)?,
        None => db.drop_setting(SINCE)?,
    }
    db.set_setting(ASIDE, &serde_json::to_string(&aside).map_err(err)?)?;
    tracing::info!("eBay: umgestellt auf {}", if s.sandbox { "die Sandbox" } else { "das echte eBay" });
    Ok(())
}

/// Forgets what was put aside for tables that are emptied.
pub fn forget(db: &Db, tables: &[&str]) -> DbResult<()> {
    let Some(mut a) = db.setting_json::<Aside>(ASIDE) else { return Ok(()) };
    a.rows.retain(|t, _| !tables.contains(&t.as_str()));
    if tables.contains(&"ebay_listings") {
        a.listings.clear();
    }
    db.set_setting(ASIDE, &serde_json::to_string(&a).map_err(err)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discounts::DiscountInput;
    use crate::ebay::Listing;
    use crate::ebay_products::EbayProductInput;
    use crate::orders::{OrderInput, ProductInput};
    use crate::shipping::ShippingInput;
    use crate::variants::{VariantInput, VariantsInput};

    fn run(db: &Db, sql: &str) {
        db.c().execute(sql, []).unwrap();
    }

    #[test]
    fn each_site_keeps_its_own_offers() {
        let db = Db::open_memory();
        let test = EbaySettings {
            sandbox: true,
            client_id: "test-app".into(),
            client_secret: "test-geheim".into(),
            ru_name: "test-ru".into(),
            refresh_token: "test-token".into(),
            refresh_expires: "2028-01-01T00:00:00Z".into(),
            payment_policy: "P1".into(),
            return_policy: "R1".into(),
            fulfillment_policy: "F1".into(),
            category_id: "29511".into(),
            ..Default::default()
        };
        db.save_ebay_settings_raw(&test).unwrap();
        db.set_setting(SINCE, "2026-12-20T10:00:00.000Z").unwrap();
        let id = db.create_product(&ProductInput { name: "Hase".into(), price: 9.0, ..Default::default() }).unwrap();
        db.set_ebay_product(id, &EbayProductInput { enabled: true, quantity: Some(3), title: "Hase aus PLA".into(), category_id: "360".into(), ..Default::default() }).unwrap();
        db.set_variants(id, &VariantsInput { attrs: "Farbe".into(), variants: vec![VariantInput { values: vec!["Rot".into()], stock: Some(3), ..Default::default() }] }).unwrap();
        let img = db.add_product_image(id, "a.png", "", b"\x89PNG\r\n\x1a\n").unwrap();
        let ship = db.create_shipping_method(&ShippingInput { name: "DHL Paket".into(), price: 6.19, service: "DE_DHLPaket".into(), ..Default::default() }).unwrap();
        let code = db.create_discount_code(&DiscountInput { code: "SOMMER10".into(), kind: "prozent".into(), value: 10.0, ebay: Some(true), ..Default::default() }).unwrap();
        run(&db, "UPDATE ebay_products SET group_key = 'G1', listing_id = '110', url = 'https://sandbox/110', status = 'aktiv', price = 9, sold = 2, pushed = '{\"title\":\"x\"}'");
        run(&db, "UPDATE product_variants SET offer_id = 'V1', sold = 2");
        run(&db, "UPDATE product_images SET eps_url = 'https://i/1'");
        run(&db, "UPDATE shipping_methods SET ebay_policy = 'F9', ebay_pushed = '{}'");
        run(&db, "UPDATE discount_codes SET ebay_promotion_id = 'C1', ebay_status = 'RUNNING'");
        let order = db.create_order(&OrderInput { title: "Halter".into(), ..Default::default() }).unwrap();
        let sold = db.create_order(&OrderInput { title: "Verkauft".into(), ..Default::default() }).unwrap();
        let listing = |order_id, offer: &str, status: &str| Listing {
            order_id,
            sku: String::new(),
            offer_id: offer.into(),
            listing_id: format!("9{offer}"),
            url: String::new(),
            price: 10.0,
            status: status.into(),
            error: String::new(),
            checked: String::new(),
            created: crate::db::now(),
        };
        db.save_listing(&listing(order, "O1", "aktiv")).unwrap();
        db.save_listing(&listing(sold, "O2", "verkauft")).unwrap();
        db.log_mail(Some(order), "angebot", "a@example.org", "Angebot", None);
        let quoted = || crate::quotes::sent_at(&db.mail_log(order).unwrap(), db.ebay_listing(order).as_ref()).is_some();
        assert!(quoted());

        // the browser sends the settings without secrets and with the policies of the old site
        let from_browser = |sandbox| EbaySettings { sandbox, client_secret: String::new(), refresh_token: String::new(), ..db.ebay_settings() };
        let live = EbaySettings { client_id: "live-app".into(), client_secret: "live-geheim".into(), ru_name: "live-ru".into(), ..from_browser(false) };
        db.save_ebay_settings(live).unwrap();
        let s = db.ebay_settings();
        assert_eq!((s.client_id.as_str(), s.client_secret.as_str(), s.refresh_token.as_str(), s.payment_policy.as_str(), s.fulfillment_policy.as_str()), ("live-app", "live-geheim", "", "", ""));
        assert_eq!(s.category_id, "", "chosen in the sandbox");
        let e = db.ebay_product(id).unwrap().unwrap();
        assert_eq!((e.enabled, e.status.as_str(), e.listing_id.as_str(), e.group_key.as_str(), e.sold), (false, "", "", "", 0), "listed on the real eBay only after a click");
        assert_eq!((e.quantity, e.title.as_str(), e.category_id.as_str()), (3, "Hase aus PLA", ""));
        assert_eq!(db.variants(id).unwrap()[0].offer_id, "");
        assert_eq!(db.product_image(img).unwrap().unwrap().2, "");
        assert_eq!(db.shipping_method(ship).unwrap().unwrap().ebay_policy, "");
        let c = db.discount_code_by_id(code).unwrap().unwrap();
        assert_eq!((c.ebay, c.ebay_promotion_id.as_str()), (false, ""), "a test code must not turn up on the real eBay");
        assert_eq!((db.ebay_listing(order).unwrap().status, db.ebay_listing(sold).unwrap().status), ("beendet".into(), "verkauft".into()));
        assert!(!quoted(), "its link leads to the other site");
        assert!(db.setting(SINCE).is_none(), "orders of the other site are asked for from the beginning");
        assert!(!db.ebay_settings().public().to_string().contains("test-geheim"));

        // the real one gets its own state, then back to the sandbox with the form as it is
        db.save_ebay_settings_raw(&EbaySettings { refresh_token: "live-token".into(), payment_policy: "P2".into(), ..db.ebay_settings() }).unwrap();
        db.set_setting(SINCE, "2027-01-05T10:00:00.000Z").unwrap();
        run(&db, "UPDATE ebay_products SET enabled = 1, group_key = 'G2', listing_id = '220', status = 'aktiv'");
        db.save_ebay_settings(from_browser(true)).unwrap();
        let s = db.ebay_settings();
        assert_eq!((s.client_id.as_str(), s.client_secret.as_str(), s.ru_name.as_str(), s.refresh_token.as_str(), s.payment_policy.as_str()), ("test-app", "test-geheim", "test-ru", "test-token", "P1"));
        assert_eq!((s.refresh_expires.as_str(), s.category_id.as_str()), ("2028-01-01T00:00:00Z", "29511"));
        let e = db.ebay_product(id).unwrap().unwrap();
        assert_eq!((e.enabled, e.status.as_str(), e.listing_id.as_str(), e.group_key.as_str(), e.sold, e.price), (true, "aktiv", "110", "G1", 2, 9.0));
        assert_eq!(e.category_id, "360");
        assert_eq!((db.variants(id).unwrap()[0].offer_id.as_str(), db.variants(id).unwrap()[0].sold), ("V1", 2));
        assert_eq!(db.product_image(img).unwrap().unwrap().2, "https://i/1");
        assert_eq!(db.shipping_method(ship).unwrap().unwrap().ebay_policy, "F9");
        let c = db.discount_code_by_id(code).unwrap().unwrap();
        assert_eq!((c.ebay, c.ebay_promotion_id.as_str()), (true, "C1"));
        assert_eq!(db.ebay_listing(order).unwrap().status, "aktiv");
        assert_eq!(db.setting(SINCE).unwrap(), "2026-12-20T10:00:00.000Z");

        // and once more to the real one, which still knows its listing
        db.save_ebay_settings(from_browser(false)).unwrap();
        let (s, e) = (db.ebay_settings(), db.ebay_product(id).unwrap().unwrap());
        assert_eq!((s.client_id.as_str(), s.refresh_token.as_str(), s.payment_policy.as_str()), ("live-app", "live-token", "P2"));
        assert_eq!((e.enabled, e.listing_id.as_str()), (true, "220"));

        // saving without a switch changes nothing of this
        db.save_ebay_settings(from_browser(false)).unwrap();
        assert_eq!(db.ebay_settings().refresh_token, "live-token");
        assert_eq!(db.ebay_product(id).unwrap().unwrap().listing_id, "220");

        // emptied articles do not come back with old offers
        forget(&db, &["ebay_products", "product_variants"]).unwrap();
        db.save_ebay_settings(from_browser(true)).unwrap();
        assert_eq!(db.ebay_product(id).unwrap().unwrap().listing_id, "");
        assert_eq!(db.shipping_method(ship).unwrap().unwrap().ebay_policy, "F9");
    }
}
