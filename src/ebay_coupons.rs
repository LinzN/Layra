//! Discount codes as eBay coupons (Marketing API, coded coupons), so buyers can use the
//! same code for the normal articles on eBay.
//!
//! Layra keeps one eBay promotion per code ("Auch bei eBay"): private coupon (the code is
//! not shown on eBay, the seller shares it), all of the seller's listings, a percentage or
//! amount off the order, optional minimum order value, Layra's validity period.
//! eBay's rules: code 8–15 characters, percentage 5–80, a running coupon only allows a new
//! end date. A code that is inactive, expired or used up is paused on eBay.
//! eBay orders that used the coupon carry its promotion id, so they count for the code.

use crate::db::{Db, DbResult};
use crate::discounts::{ebay_snapshot, DiscountCode};
use crate::ebay::{read, Api};
use serde_json::{json, Value};

const PATH: &str = "/sell/marketing/v1/item_promotion";

fn money(v: f64) -> Value {
    json!({ "value": format!("{v:.2}"), "currency": "EUR" })
}

/// Start of the coupon: the first valid day, but never in the past.
fn start(d: &DiscountCode, now: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
    let soon = now + chrono::Duration::minutes(5);
    chrono::NaiveDate::parse_from_str(&d.valid_from, "%Y-%m-%d")
        .ok()
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .and_then(|t| t.and_local_timezone(chrono::Local).single())
        .map(|t| t.with_timezone(&chrono::Utc))
        .filter(|t| *t > soon)
        .unwrap_or(soon)
}

/// End: end of the last valid day, or one year after the start.
fn end(d: &DiscountCode, start: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
    chrono::NaiveDate::parse_from_str(&d.valid_until, "%Y-%m-%d")
        .ok()
        .and_then(|day| day.and_hms_opt(23, 59, 0))
        .and_then(|t| t.and_local_timezone(chrono::Local).single())
        .map(|t| t.with_timezone(&chrono::Utc))
        .filter(|t| *t > start)
        .unwrap_or(start + chrono::Duration::days(365))
}

fn ts(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Request body of the coupon.
pub fn body(d: &DiscountCode, marketplace: &str, image_url: &str, now: chrono::DateTime<chrono::Utc>) -> Value {
    let s = start(d, now);
    let benefit = if d.kind == "betrag" {
        json!({ "amountOffOrder": money(d.value) })
    } else {
        json!({ "percentageOffOrder": format!("{:.0}", d.value) })
    };
    let spec = if d.min_total > 0.0 { json!({ "minAmount": money(d.min_total) }) } else { json!({ "minQuantity": 1 }) };
    let mut description = format!("{} Rabatt mit Code {}", d.short(), d.code);
    if description.chars().count() > 50 {
        description = format!("{} Rabatt", d.short());
    }
    json!({
        "name": format!("Layra-Rabattcode {}", d.code),
        "description": description,
        "marketplaceId": marketplace,
        "promotionType": "CODED_COUPON",
        "promotionStatus": "SCHEDULED",
        "startDate": ts(s),
        "endDate": ts(end(d, s)),
        "promotionImageUrl": image_url,
        "couponConfiguration": { "couponCode": d.code, "couponType": "PRIVATE_SINGLE_SELLER_COUPON" },
        "discountRules": [{ "discountSpecification": spec, "discountBenefit": benefit }],
        "inventoryCriterion": { "inventoryCriterionType": "INVENTORY_ANY" },
    })
}

/// The code should be redeemable on eBay right now (or later, when it starts).
pub fn wanted(d: &DiscountCode) -> bool {
    let today = chrono::Local::now().date_naive().format("%Y-%m-%d").to_string();
    d.ebay && d.active && (d.valid_until.is_empty() || today <= d.valid_until) && !(d.max_uses > 0 && d.uses >= d.max_uses)
}

/// Picture for the coupon (eBay wants at least 500 × 500 px): the logo centred on white.
pub fn coupon_png(logo: Option<&[u8]>) -> DbResult<Vec<u8>> {
    const SIZE: u32 = 800;
    let mut px = vec![255u8; (SIZE * SIZE * 3) as usize];
    if let Some((w, h, rgb)) = logo.and_then(|l| crate::pdf::decode_rgb(l).ok()) {
        let scale = (640.0 / w as f64).min(640.0 / h as f64);
        let (nw, nh) = (((w as f64 * scale) as u32).max(1), ((h as f64 * scale) as u32).max(1));
        let (ox, oy) = ((SIZE - nw.min(SIZE)) / 2, (SIZE - nh.min(SIZE)) / 2);
        for y in 0..nh.min(SIZE) {
            for x in 0..nw.min(SIZE) {
                // bilinear sampling
                let fx = ((x as f64 + 0.5) / scale - 0.5).clamp(0.0, (w - 1) as f64);
                let fy = ((y as f64 + 0.5) / scale - 0.5).clamp(0.0, (h - 1) as f64);
                let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
                let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
                let (tx, ty) = (fx - x0 as f64, fy - y0 as f64);
                let at = |xx: u32, yy: u32, c: usize| rgb[((yy * w + xx) * 3) as usize + c] as f64;
                let o = (((oy + y) * SIZE + ox + x) * 3) as usize;
                for c in 0..3 {
                    let top = at(x0, y0, c) * (1.0 - tx) + at(x1, y0, c) * tx;
                    let bottom = at(x0, y1, c) * (1.0 - tx) + at(x1, y1, c) * tx;
                    px[o + c] = (top * (1.0 - ty) + bottom * ty).round() as u8;
                }
            }
        }
    } else {
        // no logo: a calm slate frame
        for y in 0..SIZE {
            for x in 0..SIZE {
                if x < 40 || y < 40 || x >= SIZE - 40 || y >= SIZE - 40 {
                    let o = ((y * SIZE + x) * 3) as usize;
                    px[o..o + 3].copy_from_slice(&[37, 99, 235]);
                }
            }
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, SIZE, SIZE);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        w.write_image_data(&px).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// Upload the coupon picture once (again when the logo changes or eBay has deleted it).
async fn image_url(db: &Db, api: &Api) -> DbResult<String> {
    use sha2::Digest;
    let logo = db.logo();
    let hash = format!("{:x}", sha2::Sha256::digest(logo.as_deref().unwrap_or_default()));
    if let Some(v) = db.setting_json::<Value>("ebay_coupon_image") {
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        if v["hash"] == json!(hash) && v["sandbox"] == json!(api.s.sandbox) && crate::ebay::picture_there(&text("url"), &text("until")) {
            return Ok(text("url"));
        }
    }
    let u = api.upload("gutschein.png", "image/png", coupon_png(logo.as_deref())?).await?;
    db.set_setting("ebay_coupon_image", &json!({ "hash": hash, "sandbox": api.s.sandbox, "url": u.url, "until": u.until }).to_string())?;
    Ok(u.url)
}

async fn status(api: &Api, id: &str) -> DbResult<Option<Value>> {
    let r = api.req(reqwest::Method::GET, &format!("{PATH}/{id}")).send().await.map_err(|e| format!("eBay nicht erreichbar: {e}"))?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    Ok(Some(read(Ok(r)).await?.1))
}

async fn create(api: &Api, body: &Value) -> DbResult<String> {
    let r = api.req(reqwest::Method::POST, PATH).json(body).send().await.map_err(|e| format!("eBay nicht erreichbar: {e}"))?;
    let location = r.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
    let (_, v) = read(Ok(r)).await?;
    location
        .and_then(|l| l.rsplit('/').next().map(str::to_string))
        .filter(|s| !s.is_empty())
        .or_else(|| v.get("promotionId").and_then(Value::as_str).map(str::to_string))
        .ok_or_else(|| "eBay hat keine Gutschein-ID geliefert".into())
}

async fn post_action(api: &Api, id: &str, action: &str) -> DbResult<()> {
    let r = api.req(reqwest::Method::POST, &format!("/sell/marketing/v1/promotion/{id}/{action}")).send().await;
    read(r).await.map(|_| ())
}

async fn delete(api: &Api, id: &str) -> DbResult<()> {
    let r = api.req(reqwest::Method::DELETE, &format!("{PATH}/{id}")).send().await;
    read(r).await.map(|_| ())
}

fn hint(e: String) -> String {
    if e.contains("Insufficient permissions") || e.contains("insufficient_scope") || e.contains("Access denied") || e.contains("(1100)") {
        format!("{e} – verbinde Layra unter Einstellungen → eBay neu, damit Layra Gutscheine anlegen darf")
    } else {
        e
    }
}

/// Bring eBay in line with one code. Errors are stored with the code and returned.
pub async fn sync(db: &Db, id: i64) -> DbResult<()> {
    let Some(d) = db.discount_code_by_id(id)? else { return Ok(()) };
    if !d.ebay && d.ebay_promotion_id.is_empty() {
        return Ok(());
    }
    let result = sync_inner(db, &d).await;
    if let Err(e) = &result {
        let fresh = db.discount_code_by_id(id)?.unwrap_or(d);
        db.set_discount_ebay(id, &fresh.ebay_promotion_id, &fresh.ebay_status, &hint(e.clone()), None)?;
    }
    result.map_err(hint)
}

async fn sync_inner(db: &Db, d: &DiscountCode) -> DbResult<()> {
    let api = Api::new(db).await?;
    let mut pid = d.ebay_promotion_id.clone();
    let mut current = if pid.is_empty() { None } else { status(&api, &pid).await? };
    if current.is_none() {
        pid.clear();
    }
    let st = current.as_ref().and_then(|v| v["promotionStatus"].as_str()).unwrap_or("").to_string();
    if st == "ENDED" {
        pid.clear();
        current = None;
    }

    if !d.ebay {
        // switched off: remove it from eBay
        if !pid.is_empty() {
            if st == "RUNNING" {
                post_action(&api, &pid, "pause").await?;
            }
            delete(&api, &pid).await?;
        }
        return db.set_discount_ebay(d.id, "", "", "", Some(""));
    }

    if !wanted(d) {
        // inactive, expired or used up: pause (a running coupon can't be deleted)
        match st.as_str() {
            "RUNNING" => {
                post_action(&api, &pid, "pause").await?;
                return db.set_discount_ebay(d.id, &pid, "PAUSED", "", None);
            }
            "DRAFT" | "SCHEDULED" => {
                delete(&api, &pid).await?;
                return db.set_discount_ebay(d.id, "", "", "", Some(""));
            }
            _ => return db.set_discount_ebay(d.id, &pid, &st, "", None),
        }
    }

    let snap = ebay_snapshot(&d.code, &d.kind, d.value, d.min_total, &d.valid_from);
    let now = chrono::Utc::now();
    match (current, st.as_str()) {
        (None, _) => {
            let body = body(d, &api.s.marketplace, &image_url(db, &api).await?, now);
            let new = create(&api, &body).await?;
            let st = status(&api, &new).await?.and_then(|v| v["promotionStatus"].as_str().map(str::to_string)).unwrap_or("SCHEDULED".into());
            db.set_discount_ebay(d.id, &new, &st, "", Some(&snap))
        }
        (Some(_), "DRAFT" | "SCHEDULED") => {
            let body = body(d, &api.s.marketplace, &image_url(db, &api).await?, now);
            crate::ebay::read(api.req(reqwest::Method::PUT, &format!("{PATH}/{pid}")).json(&body).send().await).await?;
            db.set_discount_ebay(d.id, &pid, "SCHEDULED", "", Some(&snap))
        }
        (Some(cur), _) => {
            // RUNNING or PAUSED: only the end date can change
            let started = cur["startDate"].as_str().and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()).map(|t| t.with_timezone(&chrono::Utc));
            let want_end = ts(end(d, started.unwrap_or(now)));
            let have_end = cur["endDate"].as_str().unwrap_or("");
            let same_end = chrono::DateTime::parse_from_rfc3339(have_end).ok().map(|t| ts(t.with_timezone(&chrono::Utc))) == Some(want_end.clone());
            if !same_end {
                let mut b = cur.clone();
                if let Some(o) = b.as_object_mut() {
                    o.remove("promotionId");
                    o.insert("endDate".into(), json!(want_end));
                    o.insert("promotionStatus".into(), json!("SCHEDULED"));
                }
                crate::ebay::read(api.req(reqwest::Method::PUT, &format!("{PATH}/{pid}")).json(&b).send().await).await?;
            }
            let mut st = st.clone();
            if st == "PAUSED" {
                post_action(&api, &pid, "resume").await?;
                st = "RUNNING".into();
            }
            db.set_discount_ebay(d.id, &pid, &st, "", None)
        }
    }
}

/// Before a code is deleted in Layra: take its coupon off eBay.
pub async fn remove(db: &Db, d: &DiscountCode) -> DbResult<()> {
    if d.ebay_promotion_id.is_empty() {
        return Ok(());
    }
    let api = Api::new(db).await?;
    if let Some(cur) = status(&api, &d.ebay_promotion_id).await? {
        match cur["promotionStatus"].as_str().unwrap_or("") {
            "ENDED" => {}
            "RUNNING" => {
                post_action(&api, &d.ebay_promotion_id, "pause").await?;
                delete(&api, &d.ebay_promotion_id).await?;
            }
            _ => delete(&api, &d.ebay_promotion_id).await?,
        }
    }
    Ok(())
}

/// Every 10 minutes (with the eBay orders): start, pause and extend coupons as needed.
pub async fn sync_all(db: &Db) -> DbResult<usize> {
    let mut errors = 0;
    for d in db.discount_codes()?.into_iter().filter(|d| d.ebay || !d.ebay_promotion_id.is_empty()) {
        if let Err(e) = sync(db, d.id).await {
            tracing::warn!("eBay-Gutschein {}: {e}", d.code);
            errors += 1;
        }
    }
    Ok(errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discounts::DiscountInput;

    fn code(db: &Db, d: DiscountInput) -> DiscountCode {
        let id = db.create_discount_code(&d).unwrap();
        db.discount_code_by_id(id).unwrap().unwrap()
    }

    #[test]
    fn body_follows_ebay_rules() {
        let db = Db::open_memory();
        let d = code(&db, DiscountInput { code: "dennis10".into(), kind: "prozent".into(), value: 10.0, ebay: Some(true), ..Default::default() });
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-07T20:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let b = body(&d, "EBAY_DE", "https://i.ebayimg.com/x.png", now);
        assert_eq!(b["couponConfiguration"]["couponCode"], "DENNIS10");
        assert_eq!(b["couponConfiguration"]["couponType"], "PRIVATE_SINGLE_SELLER_COUPON");
        assert_eq!(b["discountRules"][0]["discountBenefit"]["percentageOffOrder"], "10");
        assert_eq!(b["discountRules"][0]["discountSpecification"]["minQuantity"], 1);
        assert_eq!(b["startDate"], "2026-12-07T20:05:00Z");
        assert_eq!(b["endDate"], "2027-12-07T20:05:00Z");
        assert!(b["description"].as_str().unwrap().chars().count() <= 50);

        let f = code(
            &db,
            DiscountInput { code: "FEST-5-EURO".into(), kind: "betrag".into(), value: 5.0, min_total: 30.0, valid_until: "2027-01-31".into(), ebay: Some(true), ..Default::default() },
        );
        let b = body(&f, "EBAY_DE", "u", now);
        assert_eq!(b["discountRules"][0]["discountBenefit"]["amountOffOrder"]["value"], "5.00");
        assert_eq!(b["discountRules"][0]["discountSpecification"]["minAmount"]["value"], "30.00");
        assert!(b["endDate"].as_str().unwrap().starts_with("2027-01-31"));

        // eBay's limits
        assert!(db.create_discount_code(&DiscountInput { code: "KURZ".into(), kind: "prozent".into(), value: 10.0, ebay: Some(true), ..Default::default() }).is_err());
        assert!(db.create_discount_code(&DiscountInput { code: "PROZENT99".into(), kind: "prozent".into(), value: 90.0, ebay: Some(true), ..Default::default() }).is_err());
        assert!(db.create_discount_code(&DiscountInput { code: "KURZ".into(), kind: "prozent".into(), value: 10.0, ..Default::default() }).is_ok());
    }

    #[test]
    fn coupon_picture_is_big_enough() {
        let png = coupon_png(None).unwrap();
        let (w, h, _) = crate::pdf::decode_rgb(&png).unwrap();
        assert!(w >= 500 && h >= 500);
        let with_logo = coupon_png(Some(&png)).unwrap();
        assert_eq!(crate::pdf::decode_rgb(&with_logo).unwrap().0, 800);
    }

    /// Create, pause when used up and resume, against a mock eBay.
    #[tokio::test]
    async fn sync_with_mock_ebay() {
        use axum::{extract::Path, routing::{get, post}, Router};
        use std::sync::{Arc, Mutex};
        let state: Arc<Mutex<Value>> = Arc::new(Mutex::new(Value::Null));
        let (s1, s2, s3, s4) = (state.clone(), state.clone(), state.clone(), state.clone());
        let app = Router::new()
            .route("/identity/v1/oauth2/token", post(|| async { axum::Json(json!({ "access_token": "tok", "expires_in": 7200 })) }))
            .route("/commerce/media/v1_beta/image/create_image_from_file", post(|| async { axum::Json(json!({ "imageUrl": "https://i.ebayimg.com/c.png" })) }))
            .route(
                PATH,
                post(move |axum::Json(b): axum::Json<Value>| async move {
                    let mut b = b;
                    b["promotionStatus"] = json!("RUNNING");
                    *s1.lock().unwrap() = b;
                    (axum::http::StatusCode::CREATED, [(axum::http::header::LOCATION, "https://api.ebay.com/sell/marketing/v1/item_promotion/P42")])
                }),
            )
            .route(
                &format!("{PATH}/{{id}}"),
                get(move |Path(_id): Path<String>| async move {
                    let v = s2.lock().unwrap().clone();
                    if v.is_null() { (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({}))) } else { (axum::http::StatusCode::OK, axum::Json(v)) }
                }),
            )
            .route("/sell/marketing/v1/promotion/{id}/pause", post(move || async move { s3.lock().unwrap()["promotionStatus"] = json!("PAUSED"); axum::http::StatusCode::NO_CONTENT }))
            .route("/sell/marketing/v1/promotion/{id}/resume", post(move || async move { s4.lock().unwrap()["promotionStatus"] = json!("RUNNING"); axum::http::StatusCode::NO_CONTENT }));
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        std::env::set_var("LAYRA_EBAY_API", &url);
        crate::ebay::clear_token_for_tests();

        let db = Db::open_memory();
        let s = crate::ebay::EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(), ..Default::default() };
        db.save_ebay_settings_raw(&s).unwrap();
        let d = code(&db, DiscountInput { code: "DENNIS10".into(), kind: "prozent".into(), value: 10.0, max_uses: 1, ebay: Some(true), ..Default::default() });
        sync(&db, d.id).await.unwrap();
        let d = db.discount_code_by_id(d.id).unwrap().unwrap();
        assert_eq!((d.ebay_promotion_id.as_str(), d.ebay_status.as_str(), d.ebay_error.as_str()), ("P42", "RUNNING", ""));
        assert_eq!(state.lock().unwrap()["couponConfiguration"]["couponCode"], "DENNIS10");

        // a running coupon keeps its discount
        let change = DiscountInput { code: "DENNIS10".into(), kind: "prozent".into(), value: 20.0, max_uses: 1, ebay: Some(true), ..Default::default() };
        assert!(db.update_discount_code(d.id, &change).unwrap_err().contains("läuft schon"));

        // used up (an eBay order with the coupon) → paused
        let o = db.create_order(&crate::orders::OrderInput::default()).unwrap();
        db.set_order_discount_code(o, "DENNIS10").unwrap();
        sync(&db, d.id).await.unwrap();
        assert_eq!(db.discount_code_by_id(d.id).unwrap().unwrap().ebay_status, "PAUSED");
        db.set_order_status(o, "storniert").unwrap();
        sync(&db, d.id).await.unwrap();
        assert_eq!(db.discount_code_by_id(d.id).unwrap().unwrap().ebay_status, "RUNNING");
        assert_eq!(db.discount_code_by_promotion("P42").unwrap().as_deref(), Some("DENNIS10"));
        db.set_discount_ebay(d.id, "P42@EBAY_DE", "RUNNING", "", None).unwrap();
        for id in ["P42", "P42@EBAY_DE"] {
            assert_eq!(db.discount_code_by_promotion(id).unwrap().as_deref(), Some("DENNIS10"), "{id}");
        }
        assert_eq!(db.discount_code_by_promotion("P4").unwrap(), None);
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
