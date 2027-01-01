//! Catalog articles (Artikel) on Etsy: an article marked "bei Etsy anbieten" becomes an Etsy
//! listing with its stock, pictures, text, tags and variants (Etsy's own variations 513/514).
//! Layra is the master: changes made in Layra go to Etsy. A sale on Etsy lowers Etsy's quantity
//! by itself; Layra lowers its stock when it imports the Etsy order (see etsy_orders.rs).

use crate::db::{now, Db, DbResult};
use crate::etsy::{id_of, Api};
use crate::orders::Product;
use crate::sql::{params, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS etsy_products (
    product_id          INTEGER PRIMARY KEY,
    enabled             INTEGER NOT NULL DEFAULT 0,
    title               TEXT NOT NULL DEFAULT '',
    description         TEXT NOT NULL DEFAULT '',
    tags                TEXT NOT NULL DEFAULT '',
    taxonomy_id         TEXT NOT NULL DEFAULT '',
    shipping_profile_id TEXT NOT NULL DEFAULT '',
    listing_id          TEXT NOT NULL DEFAULT '',
    url                 TEXT NOT NULL DEFAULT '',
    status              TEXT NOT NULL DEFAULT '',
    error               TEXT NOT NULL DEFAULT '',
    images              TEXT NOT NULL DEFAULT '[]',
    pushed              TEXT NOT NULL DEFAULT '',
    synced              TEXT NOT NULL DEFAULT ''
);
"#;

/// Etsy allows this many pictures per listing.
const MAX_IMAGES: usize = 10;
/// Etsy's property ids for the seller's own variations.
const CUSTOM_PROPERTIES: [i64; 2] = [513, 514];

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct EtsyProductInput {
    pub enabled: bool,
    /// Empty: the eBay title, else the article's name.
    pub title: String,
    /// Empty: the eBay description, else the details.
    pub description: String,
    /// Comma separated, added to the tags from the settings.
    pub tags: String,
    /// Empty: the category from the settings.
    pub taxonomy_id: String,
    /// Empty: the shipping profile from the settings.
    pub shipping_profile_id: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct EtsyProduct {
    pub product_id: i64,
    pub enabled: bool,
    pub title: String,
    pub description: String,
    pub tags: String,
    pub taxonomy_id: String,
    pub shipping_profile_id: String,
    pub listing_id: String,
    pub url: String,
    /// "", "aktiv", "beendet", "ausverkauft" or "fehler".
    pub status: String,
    pub error: String,
    pub synced: String,
    #[serde(skip)]
    images: Vec<(String, String)>,
    #[serde(skip)]
    pushed: String,
}

const COLS: &str = "product_id, enabled, title, description, tags, taxonomy_id, shipping_profile_id, listing_id, url, status, error, synced, images, pushed";

fn row(r: &Row) -> crate::sql::Result<EtsyProduct> {
    Ok(EtsyProduct {
        product_id: r.get(0)?,
        enabled: r.get::<_, i64>(1)? != 0,
        title: r.get(2)?,
        description: r.get(3)?,
        tags: r.get(4)?,
        taxonomy_id: r.get(5)?,
        shipping_profile_id: r.get(6)?,
        listing_id: r.get(7)?,
        url: r.get(8)?,
        status: r.get(9)?,
        error: r.get(10)?,
        synced: r.get(11)?,
        images: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or_default(),
        pushed: r.get(13)?,
    })
}

impl Db {
    pub fn etsy_products(&self) -> DbResult<Vec<EtsyProduct>> {
        let c = self.c();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM etsy_products")).map_err(err)?;
        let rows = st.query_map([], row).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    pub fn etsy_product(&self, product_id: i64) -> DbResult<Option<EtsyProduct>> {
        self.c().query_row(&format!("SELECT {COLS} FROM etsy_products WHERE product_id = ?1"), params![product_id], row).optional().map_err(err)
    }

    pub fn set_etsy_product(&self, product_id: i64, e: &EtsyProductInput) -> DbResult<()> {
        if e.title.chars().count() > 140 {
            return Err("Der Etsy-Titel darf höchstens 140 Zeichen haben".into());
        }
        if tags(&e.tags, "").len() > 13 {
            return Err("Etsy erlaubt höchstens 13 Tags".into());
        }
        self.c()
            .execute(
                "INSERT INTO etsy_products (product_id, enabled, title, description, tags, taxonomy_id, shipping_profile_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(product_id) DO UPDATE SET enabled = excluded.enabled, title = excluded.title, description = excluded.description,
                   tags = excluded.tags, taxonomy_id = excluded.taxonomy_id, shipping_profile_id = excluded.shipping_profile_id",
                params![product_id, e.enabled as i64, e.title.trim(), e.description.trim(), e.tags.trim(), e.taxonomy_id.trim(), e.shipping_profile_id.trim()],
            )
            .map_err(err)?;
        Ok(())
    }

    fn save_etsy_state(&self, e: &EtsyProduct) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE etsy_products SET listing_id = ?2, url = ?3, status = ?4, error = ?5, synced = ?6, images = ?7, pushed = ?8 WHERE product_id = ?1",
                params![e.product_id, e.listing_id, e.url, e.status, e.error, e.synced, json!(e.images).to_string(), e.pushed],
            )
            .map_err(err)?;
        Ok(())
    }

    pub fn delete_etsy_product(&self, product_id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM etsy_products WHERE product_id = ?1", params![product_id]).map_err(err)?;
        Ok(())
    }

    /// The article sold through an Etsy listing (for orders without a Layra SKU).
    pub fn product_by_etsy_listing(&self, listing_id: &str) -> Option<i64> {
        if listing_id.is_empty() {
            return None;
        }
        self.c().query_row("SELECT product_id FROM etsy_products WHERE listing_id = ?1", params![listing_id], |r| r.get(0)).optional().ok().flatten()
    }
}

fn product(db: &Db, id: i64) -> DbResult<Product> {
    db.product(id)?.ok_or_else(|| "Artikel nicht gefunden".to_string())
}

/// Tags of the article plus the general ones: Etsy allows 13, each up to 20 characters of
/// letters, digits, spaces, - and '.
pub fn tags(own: &str, general: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in own.split(',').chain(general.split(',')) {
        let clean: String = t.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\'' | '™' | '©' | '®')).collect();
        let clean: String = clean.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(20).collect::<String>().trim().to_string();
        if !clean.is_empty() && !out.iter().any(|o| o.to_lowercase() == clean.to_lowercase()) {
            out.push(clean);
        }
    }
    out
}

/// Description text (with "## " headings and "- " lists, as for eBay) → Etsy's plain text.
pub fn plain_text(text: &str) -> String {
    crate::description::without_pictures(text)
        .lines()
        .map(|l| {
            let t = l.trim_end();
            if let Some(h) = t.trim_start().strip_prefix("## ") {
                h.trim().to_string()
            } else if let Some(i) = t.trim_start().strip_prefix("- ") {
                format!("• {}", i.trim())
            } else if let Some(n) = t.strip_prefix("> ") {
                n.trim().to_string()
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Title and description of an article on Etsy as written in Layra (description with "## "
/// headings and "- " lists), before the additions for Etsy.
pub fn source_texts(db: &Db, p: &Product, e: &EtsyProduct) -> (String, String) {
    let ebay = db.ebay_product(p.id).ok().flatten();
    let pick = |own: &str, from_ebay: Option<&str>, fallback: &str| -> String {
        if !own.trim().is_empty() {
            own.trim().to_string()
        } else if let Some(x) = from_ebay.filter(|x| !x.trim().is_empty()) {
            x.trim().to_string()
        } else {
            fallback.trim().to_string()
        }
    };
    let title: String = pick(&e.title, ebay.as_ref().map(|x| x.title.as_str()), &p.name).chars().take(140).collect();
    (title, pick(&e.description, ebay.as_ref().map(|x| x.description.as_str()), &p.description))
}

/// Title, description and tags of an article on Etsy.
pub fn texts(db: &Db, p: &Product, e: &EtsyProduct) -> (String, String, Vec<String>) {
    let (title, source) = source_texts(db, p, e);
    let mut d = plain_text(&source);
    if d.trim().is_empty() {
        d = title.clone();
    }
    let c = db.company();
    if c.small_business {
        d += "\n\nGemäß § 19 UStG wird keine Umsatzsteuer berechnet.";
    }
    if !c.name.is_empty() {
        d += &format!("\n\n{}", c.name);
    }
    let s = db.etsy_settings();
    (title, d, tags(&e.tags, &s.tags).into_iter().take(13).collect())
}

/// For the shop website (shop token): the articles Layra keeps online on Etsy, with text, price,
/// variants and the keys of their pictures (load them with [`shop_image`]). Newest article first.
pub fn shop_catalog(db: &Db) -> DbResult<Value> {
    let s = db.etsy_settings();
    let products = db.products()?;
    let mut list: Vec<EtsyProduct> = db.etsy_products()?.into_iter().filter(|e| e.status == "aktiv" && !e.listing_id.is_empty()).collect();
    list.sort_by_key(|e| std::cmp::Reverse(e.product_id));
    let mut items = Vec::new();
    for e in list {
        let Some(p) = products.iter().find(|p| p.id == e.product_id && !p.archived) else { continue };
        let (title, description) = source_texts(db, p, &e);
        let images: Vec<String> = wanted_images(db, p.id)?.into_iter().map(|x| x.0).collect();
        let variants = db.variants(p.id)?;
        let options: Vec<Value> = variants
            .iter()
            .map(|v| {
                let image = v.image_id.map(|i| format!("i{i}")).filter(|k| images.contains(k));
                json!({ "values": v.values, "price": v.price_or(p.price), "stock": v.stock, "image": image })
            })
            .collect();
        let price = if variants.is_empty() { p.price } else { variants.iter().map(|v| v.price_or(p.price)).fold(f64::INFINITY, f64::min) };
        items.push(json!({
            "product_id": p.id, "listing_id": e.listing_id, "url": e.url, "title": title, "description": description,
            "price": price, "currency": "EUR", "stock": p.stock, "attrs": db.variant_attrs(p.id), "variants": options, "images": images,
            "favorite": p.favorite,
        }));
    }
    let shop_url = if s.shop_name.is_empty() { String::new() } else { format!("https://www.etsy.com/shop/{}", s.shop_name) };
    Ok(json!({ "connected": s.connected(), "shop_name": s.shop_name, "shop_url": shop_url, "items": items }))
}

/// A picture of an article online on Etsy, for the shop website: (data, content type). None when
/// the article is not on Etsy or the picture does not belong to it (any more).
pub async fn shop_image(db: &Db, product_id: i64, key: &str) -> DbResult<Option<(Vec<u8>, String)>> {
    let Some(e) = db.etsy_product(product_id)? else { return Ok(None) };
    if e.status != "aktiv" || e.listing_id.is_empty() {
        return Ok(None);
    }
    let in_text = || product(db, product_id).is_ok_and(|p| in_text(&source_texts(db, &p, &e).1, key));
    if !wanted_images(db, product_id)?.iter().any(|x| x.0 == key) && !in_text() {
        return Ok(None);
    }
    let data = image_data(db, product_id, key).await?;
    let ct = crate::ebay::picture_type(&data).unwrap_or("application/octet-stream");
    Ok(Some((data, ct.into())))
}

/// Pictures the listing should have: (key, name, content type) in order. The key changes when
/// the picture changes.
pub(crate) fn wanted_images(db: &Db, product_id: i64) -> DbResult<Vec<(String, String, String)>> {
    let mut own: Vec<_> = db.product_images(product_id)?.into_iter().take(MAX_IMAGES).map(|i| (format!("i{}", i.id), i.name, i.content_type)).collect();
    let model = db.product_model(product_id)?;
    let preview = |m: &crate::ebay_products::ProductModel| (format!("m{}", m.created), "vorschau.png".to_string(), "image/png".to_string());
    if !own.is_empty() {
        // the preview after the photos, if chosen and there is room
        if let Some(m) = model.filter(|m| m.with_photos && own.len() < MAX_IMAGES) {
            own.push(preview(&m));
        }
        return Ok(own);
    }
    if let Some(m) = model {
        return Ok(vec![preview(&m)]);
    }
    if let Some(logo) = db.logo() {
        return Ok(vec![(format!("logo-{:08x}", crate::zip::crc32(&logo)), "logo.png".into(), "image/png".into())]);
    }
    Ok(Vec::new())
}

/// `t{id}` is a picture of the description, the shop takes the key from the text.
pub(crate) fn in_text(text: &str, key: &str) -> bool {
    key.strip_prefix('t').and_then(|x| x.parse().ok()).is_some_and(|id| crate::description::pictures(text).contains(&id))
}

pub(crate) async fn image_data(db: &Db, product_id: i64, key: &str) -> DbResult<Vec<u8>> {
    if let Some(id) = key.strip_prefix('i').and_then(|x| x.parse::<i64>().ok()) {
        return db.product_image(id)?.map(|x| x.1).ok_or_else(|| "Bild nicht gefunden".into());
    }
    if let Some(id) = key.strip_prefix('t').and_then(|x| x.parse::<i64>().ok()) {
        return db.text_image(id)?.ok_or_else(|| "Bild nicht gefunden".into());
    }
    if key.starts_with('m') {
        return db.product_model_preview(product_id)?.map(|x| x.0).ok_or_else(|| "Vorschau nicht gefunden".into());
    }
    db.logo().ok_or_else(|| "Logo nicht gefunden".into())
}

/// Everything Layra sends to Etsy for an article; a change means the listing must be updated.
fn signature(db: &Db, p: &Product, e: &EtsyProduct) -> DbResult<String> {
    let variants: Vec<_> = db.variants(p.id)?.iter().map(|v| json!([v.values, v.price_or(p.price), v.stock])).collect();
    let images: Vec<String> = wanted_images(db, p.id)?.into_iter().map(|x| x.0).collect();
    let (title, description, tags) = texts(db, p, e);
    let st = db.etsy_settings();
    Ok(json!({
        "t": title, "d": description, "g": tags, "p": p.price, "s": p.stock, "a": p.archived, "e": e.enabled, "v": variants,
        "i": images, "x": e.taxonomy_id, "sh": e.shipping_profile_id, "attrs": db.variant_attrs(p.id),
        // settings every listing uses: a change there goes to all listings
        "set": [st.taxonomy_id, st.shipping_profile_id, st.return_policy_id, st.readiness_state_id, st.who_made, st.when_made],
    })
    .to_string())
}

/// Brings Etsy in line with the article. Errors are stored with the article and returned.
pub async fn sync(db: &Db, product_id: i64) -> DbResult<EtsyProduct> {
    static SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = SYNC.lock().await;
    let Some(mut e) = db.etsy_product(product_id)? else { return Err("Der Artikel ist nicht für Etsy eingerichtet".into()) };
    let r = sync_inner(db, product_id, &mut e).await;
    e.synced = now();
    match &r {
        Ok(()) => e.error.clear(),
        Err(msg) => {
            e.error = msg.clone();
            if e.status != "aktiv" {
                e.status = "fehler".into();
            }
        }
    }
    db.save_etsy_state(&e)?;
    r.map(|_| e)
}

/// Syncs an article that is (or was) on Etsy; the error, if any, stays with the article.
pub async fn sync_if_listed(db: &Db, product_id: i64) -> Option<String> {
    let e = db.etsy_product(product_id).ok().flatten()?;
    if !e.enabled && e.status != "aktiv" {
        return None;
    }
    if !db.etsy_settings().connected() {
        return None;
    }
    // nothing Etsy would see has changed
    if e.status == "aktiv" && e.error.is_empty() {
        let p = db.products().ok()?.into_iter().find(|p| p.id == product_id)?;
        if signature(db, &p, &e).ok().as_deref() == Some(e.pushed.as_str()) {
            return None;
        }
    }
    sync(db, product_id).await.err()
}

async fn set_state(api: &Api, listing_id: &str, state: &str) -> DbResult<()> {
    api.form(reqwest::Method::PATCH, &format!("{}/listings/{listing_id}", api.shop()), &[("state", state.to_string())]).await.map(|_| ())
}

async fn sync_inner(db: &Db, product_id: i64, e: &mut EtsyProduct) -> DbResult<()> {
    let p = product(db, product_id)?;
    let variants = db.variants(product_id)?;
    let attrs = db.variant_attrs(product_id);
    let want = e.enabled && !p.archived && p.stock > 0;
    if !want {
        if e.status == "aktiv" && !e.listing_id.is_empty() {
            let api = Api::new(db).await?;
            set_state(&api, &e.listing_id, "inactive").await?;
            tracing::info!("Etsy: Artikel {} deaktiviert", p.name);
        }
        if e.status == "aktiv" || e.status == "fehler" {
            e.status = if e.enabled && p.stock == 0 && !p.archived { "ausverkauft" } else { "beendet" }.into();
        }
        e.pushed = signature(db, &p, e)?;
        return Ok(());
    }
    let s = db.etsy_settings();
    let taxonomy = if e.taxonomy_id.trim().is_empty() { s.taxonomy_id.trim().to_string() } else { e.taxonomy_id.trim().to_string() };
    let shipping = if e.shipping_profile_id.trim().is_empty() { s.shipping_profile_id.clone() } else { e.shipping_profile_id.trim().to_string() };
    let mut missing: Vec<&str> = s
        .missing()
        .into_iter()
        .filter(|m| !(*m == "Kategorie" && !taxonomy.is_empty()))
        .filter(|m| !(*m == "Versandprofil" && !shipping.is_empty()))
        .collect();
    if variants.is_empty() && p.price <= 0.0 || variants.iter().any(|v| v.price_or(p.price) <= 0.0) {
        missing.push("Preis über 0 €");
    }
    if !missing.is_empty() {
        return Err(format!("Für Etsy fehlt noch: {}", missing.join(", ")));
    }
    if !variants.is_empty() && attrs.len() > CUSTOM_PROPERTIES.len() {
        return Err("Etsy erlaubt höchstens 2 Merkmale für Varianten (z. B. Farbe, Größe)".into());
    }
    let images = wanted_images(db, product_id)?;
    if images.is_empty() {
        return Err("Etsy braucht mindestens ein Bild: lade Fotos oder ein 3D-Modell beim Artikel hoch oder hinterlege ein Logo".into());
    }
    let (title, description, tags) = texts(db, &p, e);
    let api = Api::new(db).await?;
    let shop = api.shop();
    let mut fields = vec![
        ("title", title.clone()),
        ("description", description),
        ("who_made", s.who_made.clone()),
        ("when_made", s.when_made.clone()),
        ("taxonomy_id", taxonomy),
        ("shipping_profile_id", shipping),
        ("tags", tags.join(",")),
    ];
    if !s.return_policy_id.is_empty() {
        fields.push(("return_policy_id", s.return_policy_id.clone()));
    }

    let mut state = String::new();
    if !e.listing_id.is_empty() {
        match api.form(reqwest::Method::PATCH, &format!("{shop}/listings/{}", e.listing_id), &fields).await {
            Ok(v) => state = v.get("state").and_then(Value::as_str).unwrap_or("").to_string(),
            Err(msg) if msg.contains("(404)") => {
                // deleted on Etsy: list it anew
                tracing::warn!("Etsy: Angebot {} von Artikel {} gibt es nicht mehr, wird neu angelegt", e.listing_id, p.name);
                e.listing_id.clear();
                e.images.clear();
            }
            Err(msg) => return Err(msg),
        }
    }
    if e.listing_id.is_empty() {
        let price = variants.iter().map(|v| v.price_or(p.price)).fold(p.price, f64::min).max(0.2);
        let mut create = fields.clone();
        create.extend([
            ("quantity", p.stock.to_string()),
            ("price", format!("{price:.2}")),
            ("readiness_state_id", s.readiness_state_id.clone()),
            ("type", "physical".to_string()),
            ("is_supply", "false".to_string()),
            ("should_auto_renew", "true".to_string()),
        ]);
        let v = api.form(reqwest::Method::POST, &format!("{shop}/listings?legacy=false"), &create).await?;
        e.listing_id = id_of(&v, "listing_id").ok_or("Etsy hat keine Angebotsnummer geliefert")?;
        e.images.clear();
        state = "draft".into();
        tracing::info!("Etsy: Artikel {} als Entwurf {} angelegt", p.name, e.listing_id);
    }

    // pictures: upload new ones first (an active listing must keep one), then drop old ones
    let lid = e.listing_id.clone();
    let mut have = e.images.clone();
    for (i, (key, name, ct)) in images.iter().enumerate() {
        if have.iter().any(|(k, _)| k == key) {
            continue;
        }
        let data = image_data(db, product_id, key).await?;
        let ct = crate::ebay::picture_type(&data).unwrap_or(ct);
        let id = api.upload_image(&lid, name, ct, data, i + 1).await?;
        have.push((key.clone(), id));
        e.images = have.clone();
    }
    let mut kept = Vec::new();
    for (key, id) in have {
        if images.iter().any(|(k, _, _)| *k == key) {
            kept.push((key, id));
        } else if let Err(msg) = api.delete(&format!("{shop}/listings/{lid}/images/{id}")).await {
            tracing::warn!("Etsy: Bild {id} nicht gelöscht: {msg}");
        }
    }
    let order: Vec<&String> = images.iter().map(|x| &x.0).collect();
    kept.sort_by_key(|(k, _)| order.iter().position(|o| *o == k).unwrap_or(usize::MAX));
    if e.images.iter().map(|x| &x.0).collect::<Vec<_>>() != kept.iter().map(|x| &x.0).collect::<Vec<_>>() && kept.len() > 1 {
        for (i, (_, id)) in kept.iter().enumerate() {
            api.rank_image(&lid, id, i + 1).await?;
        }
    }
    e.images = kept;

    api.json(reqwest::Method::PUT, &format!("/listings/{lid}/inventory?legacy=false"), &inventory(&p, &attrs, &variants, &s.readiness_state_id)).await?;
    if state != "active" {
        set_state(&api, &lid, "active").await?;
        tracing::info!("Etsy: Artikel {} ist online ({lid})", p.name);
    }
    if let Ok(v) = api.get(&format!("/listings/{lid}")).await {
        if let Some(u) = v.get("url").and_then(Value::as_str) {
            e.url = u.split('?').next().unwrap_or(u).to_string();
        }
    }
    if e.url.is_empty() {
        e.url = format!("https://www.etsy.com/listing/{lid}");
    }
    e.status = "aktiv".into();
    e.pushed = signature(db, &p, e)?;
    Ok(())
}

/// Body of updateListingInventory: one product per combination of the values (Etsy wants the
/// full grid), combinations Layra doesn't have are switched off.
pub fn inventory(p: &Product, attrs: &[String], variants: &[crate::variants::Variant], readiness: &str) -> Value {
    let ready = readiness.parse::<i64>().map(Value::from).unwrap_or(json!(readiness));
    let offering = |price: f64, qty: i64, on: bool| {
        json!([{ "price": (price * 100.0).round() / 100.0, "quantity": qty.max(0), "is_enabled": on, "readiness_state_id": ready }])
    };
    if variants.is_empty() {
        return json!({
            "products": [{ "sku": format!("LAYRA-P{}", p.id), "property_values": [], "offerings": offering(p.price, p.stock, true) }],
            "price_on_property": [], "quantity_on_property": [], "sku_on_property": [], "readiness_state_on_property": [],
        });
    }
    let n = attrs.len().clamp(1, CUSTOM_PROPERTIES.len());
    let pids = &CUSTOM_PROPERTIES[..n];
    // the values of each property, in the order they first appear
    let mut values: Vec<Vec<String>> = vec![Vec::new(); n];
    for v in variants {
        for (i, list) in values.iter_mut().enumerate() {
            let x = v.values.get(i).cloned().unwrap_or_default();
            if !list.contains(&x) {
                list.push(x);
            }
        }
    }
    let mut combos: Vec<Vec<String>> = vec![Vec::new()];
    for list in &values {
        combos = combos.into_iter().flat_map(|c| list.iter().map(move |x| [c.clone(), vec![x.clone()]].concat())).collect();
    }
    let one_price = variants.iter().all(|v| (v.price_or(p.price) - variants[0].price_or(p.price)).abs() < 0.005);
    let products: Vec<Value> = combos
        .iter()
        .map(|c| {
            let v = variants.iter().find(|v| v.values.iter().take(n).collect::<Vec<_>>() == c.iter().collect::<Vec<_>>());
            let props: Vec<Value> = c
                .iter()
                .enumerate()
                .map(|(i, x)| json!({ "property_id": pids[i], "property_name": attrs.get(i).cloned().unwrap_or_default(), "value_ids": [], "values": [x] }))
                .collect();
            let price = v.map(|v| v.price_or(p.price)).unwrap_or(p.price);
            let price = if one_price { variants[0].price_or(p.price) } else { price };
            let qty = v.map(|v| v.stock).unwrap_or(0);
            json!({ "sku": v.map(|v| v.sku()).unwrap_or_default(), "property_values": props, "offerings": offering(price, qty, qty > 0) })
        })
        .collect();
    json!({
        "products": products,
        "price_on_property": if one_price { json!([]) } else { json!(pids) },
        "quantity_on_property": pids,
        "sku_on_property": pids,
        "readiness_state_on_property": [],
    })
}

/// Every 10 minutes: pushes articles whose last update failed or that changed since (stock
/// after an eBay sale, a change that did not reach Etsy), and takes over the state of the
/// listings (deactivated, sold out or expired on Etsy).
pub async fn refresh_all(db: &Db) -> DbResult<usize> {
    let products = db.products()?;
    let mut changed = 0;
    let mut first_error = None;
    for e in db.etsy_products()?.into_iter().filter(|e| e.enabled || e.status == "aktiv") {
        let Some(p) = products.iter().find(|p| p.id == e.product_id) else { continue };
        if !e.error.is_empty() || signature(db, p, &e)? != e.pushed {
            match sync(db, e.product_id).await {
                Ok(_) => changed += 1,
                Err(msg) => {
                    first_error.get_or_insert(msg);
                }
            }
        }
    }
    let active: Vec<EtsyProduct> = db.etsy_products()?.into_iter().filter(|e| e.status == "aktiv" && !e.listing_id.is_empty()).collect();
    if !active.is_empty() {
        let api = Api::new(db).await?;
        for mut e in active {
            let v = match api.get(&format!("/listings/{}", e.listing_id)).await {
                Ok(v) => v,
                Err(msg) => {
                    tracing::warn!("Etsy-Abgleich Artikel {}: {msg}", e.product_id);
                    continue;
                }
            };
            let status = match v.get("state").and_then(Value::as_str).unwrap_or("active") {
                "sold_out" => "ausverkauft",
                "inactive" | "expired" | "removed" => "beendet",
                _ => continue,
            };
            tracing::info!("Etsy: Angebot von Artikel {} ist bei Etsy {status}", e.product_id);
            e.status = status.into();
            e.synced = now();
            db.save_etsy_state(&e)?;
            changed += 1;
        }
    }
    match first_error {
        Some(e) if changed == 0 => Err(e),
        _ => Ok(changed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::ProductInput;

    #[test]
    fn tags_and_text() {
        assert_eq!(tags("Kabelhalter, 3D-Druck!, kabelhalter", "3D Druck, Geschenkidee für Bastler und Modellbauer"), vec!["Kabelhalter", "3D-Druck", "3D Druck", "Geschenkidee für Bas"]);
        assert_eq!(plain_text("## Maße\n- 5 cm\nText"), "Maße\n• 5 cm\nText");
    }

    #[test]
    fn preview_next_to_photos_only_when_chosen() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Vase".into(), price: 10.0, ..Default::default() }).unwrap();
        db.set_product_model(pid, "vase.stl", "model/stl", b"solid", b"png").unwrap();
        let keys = |db: &Db| wanted_images(db, pid).unwrap().into_iter().map(|x| x.0.chars().next().unwrap()).collect::<String>();
        assert_eq!(keys(&db), "m", "no photos: the preview");
        db.add_product_image(pid, "a.jpg", "image/jpeg", b"\xff\xd8\xffjpg").unwrap();
        assert_eq!(keys(&db), "i", "photos only");
        db.set_product_model_with_photos(pid, true).unwrap();
        assert_eq!(keys(&db), "im", "photos, then the preview");
    }

    #[test]
    fn inventory_has_the_full_grid() {
        let db = Db::open_memory();
        let pid = db.create_product(&ProductInput { name: "Vase".into(), price: 10.0, ..Default::default() }).unwrap();
        let input = crate::variants::VariantsInput {
            attrs: "Farbe, Größe".into(),
            variants: vec![
                crate::variants::VariantInput { values: vec!["Rot".into(), "S".into()], stock: Some(2), ..Default::default() },
                crate::variants::VariantInput { values: vec!["Blau".into(), "M".into()], stock: Some(1), price: 12.0, ..Default::default() },
            ],
        };
        let vs = db.set_variants(pid, &input).unwrap();
        let p = db.products().unwrap().remove(0);
        let inv = inventory(&p, &db.variant_attrs(pid), &vs, "77");
        let prods = inv["products"].as_array().unwrap();
        assert_eq!(prods.len(), 4, "Rot/Blau × S/M");
        assert_eq!(inv["price_on_property"], json!([513, 514]));
        let red = prods.iter().find(|x| x["sku"] == vs[0].sku()).unwrap();
        assert_eq!(red["offerings"][0], json!({ "price": 10.0, "quantity": 2, "is_enabled": true, "readiness_state_id": 77 }));
        assert_eq!(red["property_values"][1]["property_name"], "Größe");
        assert_eq!(prods.iter().filter(|x| x["offerings"][0]["is_enabled"] == false).count(), 2);
        let single = inventory(&Product { id: 9, stock: 3, price: 5.0, ..p }, &[], &[], "77");
        assert_eq!(single["products"][0]["sku"], "LAYRA-P9");
    }

    /// Against a mock Etsy: creates the draft, uploads the logo, sets the inventory, activates
    /// it, then deactivates it when the stock runs out.
    #[tokio::test]
    async fn listing_lifecycle_with_mock_etsy() {
        use axum::{extract::Path, routing::{get, patch, post, put}, Router};
        use std::sync::{Arc, Mutex};
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let l1 = log.clone();
        let l2 = log.clone();
        let l3 = log.clone();
        let l4 = log.clone();
        let app = Router::new()
            .route("/v3/public/oauth/token", post(|| async { axum::Json(json!({ "access_token": "5.tok", "refresh_token": "rt2", "expires_in": 3600 })) }))
            .route("/v3/application/shops/{shop}/listings", post(move |body: String| {
                let l = l1.clone();
                async move {
                    l.lock().unwrap().push(format!("create {body}"));
                    axum::Json(json!({ "listing_id": 111, "state": "draft" }))
                }
            }))
            .route("/v3/application/shops/{shop}/listings/{id}", patch(move |body: String| {
                let l = l2.clone();
                async move {
                    l.lock().unwrap().push(format!("patch {body}"));
                    axum::Json(json!({ "listing_id": 111, "state": if body.contains("inactive") { "inactive" } else { "active" } }))
                }
            }))
            .route("/v3/application/shops/{shop}/listings/{id}/images", post(move || {
                let l = l3.clone();
                async move {
                    l.lock().unwrap().push("image".into());
                    axum::Json(json!({ "listing_image_id": 900 }))
                }
            }))
            .route("/v3/application/listings/{id}/inventory", put(move |body: String| {
                let l = l4.clone();
                async move {
                    l.lock().unwrap().push(format!("inventory {body}"));
                    axum::Json(json!({}))
                }
            }))
            .route("/v3/application/listings/{id}", get(|Path(id): Path<String>| async move {
                axum::Json(json!({ "listing_id": id, "state": "active", "url": format!("https://www.etsy.com/listing/{id}/vase?utm=x") }))
            }));
        let _guard = crate::etsy::TEST_LOCK.lock().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::env::set_var("LAYRA_ETSY_API", &url);
        crate::etsy::clear_token();

        let db = Db::open_memory();
        db.set_setting("logo", "iVBORw==").unwrap();
        db.write_etsy(&crate::etsy::EtsySettings {
            keystring: "k".into(),
            shared_secret: "s".into(),
            redirect_uri: "https://x.de/cb".into(),
            refresh_token: "rt".into(),
            user_id: "5".into(),
            shop_id: "42".into(),
            taxonomy_id: "1".into(),
            shipping_profile_id: "2".into(),
            readiness_state_id: "3".into(),
            ..Default::default()
        })
        .unwrap();
        let pid = db.create_product(&ProductInput { name: "Vase".into(), description: "PLA".into(), price: 9.5, ..Default::default() }).unwrap();
        db.set_product_stock(pid, 2, &crate::inventory::Move::new("korrektur")).unwrap();
        db.set_etsy_product(pid, &EtsyProductInput { enabled: true, tags: "Vase".into(), ..Default::default() }).unwrap();
        let e = sync(&db, pid).await.unwrap();
        assert_eq!((e.status.as_str(), e.listing_id.as_str(), e.url.as_str()), ("aktiv", "111", "https://www.etsy.com/listing/111/vase"));
        assert_eq!(db.etsy_settings().refresh_token, "rt2", "the new refresh token is kept");
        {
            let l = log.lock().unwrap();
            assert!(l[0].starts_with("create ") && l[0].contains("quantity=2") && l[0].contains("readiness_state_id=3") && l[0].contains("tags=Vase%2C3D%20Druck"), "{}", l[0]);
            assert_eq!(l[1], "image");
            assert!(l[2].contains("\"quantity\":2") && l[2].contains("LAYRA-P"), "{}", l[2]);
            assert!(l[3].contains("state=active"));
        }
        // the shop website gets the article with its picture
        let c = shop_catalog(&db).unwrap();
        assert_eq!(c["items"].as_array().unwrap().len(), 1);
        let it = &c["items"][0];
        assert_eq!((it["title"].as_str(), it["url"].as_str(), it["price"].as_f64()), (Some("Vase"), Some("https://www.etsy.com/listing/111/vase"), Some(9.5)));
        let logo = it["images"][0].as_str().unwrap().to_string();
        assert!(logo.starts_with("logo-") && it["images"].as_array().unwrap().len() == 1);
        assert!(shop_image(&db, pid, &logo).await.unwrap().is_some());
        db.set_setting("logo", "iVBORw0=").unwrap();
        assert_ne!(wanted_images(&db, pid).unwrap()[0].0, logo, "the shop fetches the new one");
        db.set_setting("logo", "iVBORw==").unwrap();
        assert!(shop_image(&db, pid, "i1").await.unwrap().is_none(), "only the article's own pictures");
        // nothing changed: nothing to do
        assert_eq!(refresh_all(&db).await.unwrap(), 0);
        // sold out in Layra (e.g. on eBay): the listing is switched off
        db.set_product_stock(pid, 0, &crate::inventory::Move::new("ebay")).unwrap();
        assert_eq!(refresh_all(&db).await.unwrap(), 1);
        assert_eq!(db.etsy_product(pid).unwrap().unwrap().status, "ausverkauft");
        assert_eq!(shop_catalog(&db).unwrap()["items"], json!([]), "sold out: not in the shop");
        assert!(shop_image(&db, pid, &logo).await.unwrap().is_none());
        assert!(log.lock().unwrap().last().unwrap().contains("state=inactive"));
        std::env::remove_var("LAYRA_ETSY_API");
    }
}
