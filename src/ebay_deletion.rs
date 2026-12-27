//! eBay's marketplace account deletion notices: who stores data of eBay users has to delete it
//! when such a user closes the account. eBay posts to a public https address, the shop's
//! `ebay-loeschung.php`, which hands everything over to Layra (`/api/shop/ebay-deletion`).
//!
//! Invoices keep name and address, tax law asks for that. An order that is still open keeps its
//! data until it is finished, at most [`OPEN_DAYS`].
//! https://developer.ebay.com/develop/guides/sell/marketplace-user-account-deletion

use crate::db::{now, Db, DbResult};
use crate::ebay::Api;
use crate::sql::params;
use base64::Engine;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const STATE: &str = "ebay_deletion";
/// Purchases whose data have to go: [[eBay order id, when eBay asked]]. Kept for good, so that a
/// restored backup does not bring the data back. It names no person.
const LIST: &str = "ebay_deleted_orders";
/// An open order is worked off first, but its data are not kept longer than this.
const OPEN_DAYS: i64 = 30;
const TOPIC: &str = "MARKETPLACE_ACCOUNT_DELETION";
const PAGE: &str = "/ebay-loeschung.php";
pub const NOTE: &str = "Der Käufer hat sein eBay-Konto gelöscht. Seine Daten sind entfernt.";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct State {
    /// Verification token, entered at eBay together with the address.
    pub token: String,
    /// When eBay last checked the address.
    pub checked: String,
    /// When the last genuine notice came.
    pub received: String,
}

/// Why a notice is not taken.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Not from eBay.
    Forged(&'static str),
    /// Can't be handled now, eBay sends it again.
    Later(String),
}

impl Db {
    /// The token is made on first use.
    pub fn ebay_deletion(&self) -> DbResult<State> {
        self.change_ebay_deletion(|_| {})
    }

    fn change_ebay_deletion(&self, change: impl FnOnce(&mut State)) -> DbResult<State> {
        static CHANGE: Mutex<()> = Mutex::new(());
        let _guard = CHANGE.lock().map_err(err)?;
        let old: State = self.setting_json(STATE).unwrap_or_default();
        let mut s = old.clone();
        if s.token.is_empty() {
            let mut b = [0u8; 32];
            getrandom::fill(&mut b).map_err(err)?;
            s.token = b.iter().map(|x| format!("{x:02x}")).collect();
        }
        change(&mut s);
        if s != old {
            self.set_setting(STATE, &serde_json::to_string(&s).map_err(err)?)?;
        }
        Ok(s)
    }

    /// Address for eBay, None without a public address of the shop.
    pub fn ebay_deletion_url(&self) -> Option<String> {
        self.shop_settings().public_page(PAGE)
    }

    pub fn deleted_ebay_orders(&self) -> Vec<(String, String)> {
        self.setting_json(LIST).unwrap_or_default()
    }

    /// Adds purchases to the list, those already there stay as they are.
    pub fn add_deleted_ebay_orders(&self, more: Vec<(String, String)>) -> DbResult<()> {
        let mut list = self.deleted_ebay_orders();
        let before = list.len();
        for (id, asked) in more {
            if !list.iter().any(|(known, _)| *known == id) {
                list.push((id, asked));
            }
        }
        if list.len() == before {
            return Ok(());
        }
        self.set_setting(LIST, &serde_json::to_string(&list).map_err(err)?)
    }

    fn ebay_orders_of(&self, names: &[&str]) -> DbResult<Vec<String>> {
        let c = self.c();
        let mut ids = Vec::new();
        for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
            for r in c.query_all("SELECT ebay_order_id FROM ebay_orders WHERE LOWER(buyer) = LOWER(?1)", params![name]).map_err(err)? {
                ids.push(r.get::<_, String>(0usize).map_err(err)?);
            }
        }
        Ok(ids)
    }
}

/// Answer to eBay's check of the address: SHA-256 of code, token and address.
pub fn challenge(db: &Db, code: &str) -> DbResult<String> {
    let url = db.ebay_deletion_url().ok_or("Die öffentliche Shop-Adresse fehlt (Einstellungen → Shop-Anbindung)")?;
    let s = db.change_ebay_deletion(|s| s.checked = now())?;
    Ok(hash(code, &s.token, &url))
}

fn hash(code: &str, token: &str, url: &str) -> String {
    let h = sha2::Sha256::new().chain_update(code).chain_update(token).chain_update(url).finalize();
    h.iter().map(|b| format!("{b:02x}")).collect()
}

/// Takes a notice: checks that it comes from eBay and deletes what Layra has of the user.
/// Returns how many purchases that concerns.
pub async fn receive(db: &Db, signature: &str, body: &[u8]) -> Result<usize, Refused> {
    let (kid, signature) = parse_signature(signature).ok_or(Refused::Forged("Signatur fehlt oder ist unlesbar"))?;
    let key = public_key(db, &kid).await?;
    if !genuine(&key, &signature, body) {
        return Err(Refused::Forged("Signatur passt nicht"));
    }
    let v: Value = serde_json::from_slice(body).map_err(|_| Refused::Forged("Kein JSON"))?;
    let n = take(db, &v).map_err(Refused::Later)?;
    db.change_ebay_deletion(|s| s.received = now()).map_err(Refused::Later)?;
    Ok(n)
}

fn take(db: &Db, v: &Value) -> DbResult<usize> {
    let text = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or("");
    if text("/metadata/topic") != TOPIC {
        return Ok(0);
    }
    // for users in the US an order carries the id instead of the name
    let ids = db.ebay_orders_of(&[text("/notification/data/username"), text("/notification/data/userId")])?;
    if ids.is_empty() {
        return Ok(0);
    }
    let n = ids.len();
    let asked = now();
    db.add_deleted_ebay_orders(ids.into_iter().map(|id| (id, asked.clone())).collect())?;
    clean_up(db, chrono::Utc::now())?;
    Ok(n)
}

/// The header is Base64 of {"alg", "kid", "signature", "digest"}: key id and signature.
fn parse_signature(header: &str) -> Option<(String, Vec<u8>)> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let v: Value = serde_json::from_slice(&b64.decode(header.trim()).ok()?).ok()?;
    let kid = v.get("kid")?.as_str()?.to_string();
    let plain = (1..=64).contains(&kid.len()) && kid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let signature = b64.decode(v.get("signature")?.as_str()?).ok()?;
    plain.then_some((kid, signature))
}

/// ECDSA with SHA-1, as eBay's own SDKs check it.
fn genuine(key: &VerifyingKey, signature: &[u8], body: &[u8]) -> bool {
    Signature::from_der(signature).is_ok_and(|s| key.verify_prehash(&sha1::Sha1::digest(body), &s).is_ok())
}

/// "-----BEGIN PUBLIC KEY-----MFkw…-----END PUBLIC KEY-----", eBay leaves out the line breaks.
fn parse_key(pem: &str) -> Option<VerifyingKey> {
    let b64: String = pem.replace("-----BEGIN PUBLIC KEY-----", "").replace("-----END PUBLIC KEY-----", "").split_whitespace().collect();
    VerifyingKey::from_public_key_der(&base64::engine::general_purpose::STANDARD.decode(b64).ok()?).ok()
}

#[derive(Default)]
struct Keys {
    /// (server and key id, key, when fetched)
    known: Vec<(String, VerifyingKey, Instant)>,
    /// Questions to eBay in the last hour: anybody can send notices with made up key ids.
    asked: Vec<Instant>,
}

const HOUR: Duration = Duration::from_secs(3600);
const MAX_QUESTIONS: usize = 30;

/// eBay's key for a key id, kept for an hour. If eBay can't be asked, the old one still counts.
async fn public_key(db: &Db, kid: &str) -> Result<VerifyingKey, Refused> {
    static KEYS: tokio::sync::Mutex<Keys> = tokio::sync::Mutex::const_new(Keys { known: Vec::new(), asked: Vec::new() });
    let name = format!("{}|{kid}", db.ebay_settings().api());
    let mut keys = KEYS.lock().await;
    let old = keys.known.iter().find(|k| k.0 == name).map(|k| (k.1, k.2.elapsed() < HOUR));
    if let Some((key, true)) = old {
        return Ok(key);
    }
    let later = |e: String| old.map(|k| k.0).ok_or(Refused::Later(e));
    keys.asked.retain(|t| t.elapsed() < HOUR);
    if keys.asked.len() >= MAX_QUESTIONS {
        return later("Zu viele unbekannte Schlüssel".into());
    }
    keys.asked.push(Instant::now());
    let api = match Api::catalog(db).await {
        Ok(a) => a,
        Err(e) => return later(e),
    };
    let r = match api.req(reqwest::Method::GET, &format!("/commerce/notification/v1/public_key/{kid}")).send().await {
        Ok(r) => r,
        Err(e) => return later(format!("eBay nicht erreichbar: {e}")),
    };
    if matches!(r.status().as_u16(), 400 | 404) {
        return Err(Refused::Forged("eBay kennt den Schlüssel nicht"));
    }
    let v = match crate::ebay::read(Ok(r)).await {
        Ok((_, v)) => v,
        Err(e) => return later(e),
    };
    let Some(key) = v.get("key").and_then(Value::as_str).and_then(parse_key) else {
        return later("eBay hat keinen lesbaren Schlüssel geliefert".into());
    };
    keys.known.retain(|k| k.0 != name);
    keys.known.push((name, key, Instant::now()));
    Ok(key)
}

/// Deletes the data of the purchases on the list, as far as their orders are finished.
/// Returns how many purchases that were.
pub fn clean_up(db: &Db, today: chrono::DateTime<chrono::Utc>) -> DbResult<usize> {
    let mut n = 0;
    for (id, asked) in db.deleted_ebay_orders() {
        let row = db
            .c()
            .query_all("SELECT order_id, cancelled, erased FROM ebay_orders WHERE ebay_order_id = ?1", params![id])
            .map_err(err)?
            .first()
            .map(|r| Ok::<_, crate::sql::Error>((r.get::<_, i64>(0usize)?, r.get::<_, i64>(1usize)? != 0, r.get::<_, String>(2usize)?)))
            .transpose()
            .map_err(err)?;
        let Some((order_id, cancelled, erased)) = row else { continue };
        if !erased.is_empty() {
            continue;
        }
        let finished = cancelled || db.order(order_id)?.is_none_or(|o| matches!(o.status.as_str(), "abgerechnet" | "storniert"));
        let waited = chrono::DateTime::parse_from_rfc3339(&asked).map_or(OPEN_DAYS, |t| (today - t.to_utc()).num_days());
        if finished || waited >= OPEN_DAYS {
            erase(db, &id, order_id)?;
            tracing::info!("eBay: Konto des Käufers gelöscht, Daten der Bestellung {id} entfernt");
            n += 1;
        }
    }
    Ok(n)
}

/// Lines in the note of an order that come from the purchase.
const BUYER_LINES: &[&str] = &["Käufer: ", "Nachricht des Käufers bei eBay: ", "Name vor dem Kauf bei eBay: "];

fn erase(db: &Db, ebay_id: &str, order_id: i64) -> DbResult<()> {
    let order = db.order(order_id)?;
    // after a cancelled purchase somebody else may have bought
    let current = db.ebay_order_for(order_id).is_none_or(|e| e.ebay_order_id == ebay_id);
    let mut c = db.c();
    let tx = c.transaction().map_err(err)?;
    if let Some(o) = &order {
        let mut note: Vec<&str> = o.note.lines().filter(|l| !BUYER_LINES.iter().any(|b| l.starts_with(b))).collect();
        if current {
            note.push(NOTE);
        }
        tx.execute("UPDATE orders SET note = ?2 WHERE id = ?1", params![order_id, note.join("\n")]).map_err(err)?;
    }
    if current {
        for sql in [
            "UPDATE orders SET customer_name = '', customer_address = '', customer_email = '', message = '', tracking = '', letter = '' WHERE id = ?1",
            "UPDATE invoices SET customer_email = '' WHERE order_id = ?1",
            "UPDATE mail_log SET recipient = '', error = CASE WHEN error IS NULL THEN NULL ELSE 'nicht zugestellt' END,
               subject = CASE WHEN kind = 'benachrichtigung' THEN '' ELSE subject END WHERE order_id = ?1",
            "DELETE FROM inbox WHERE order_id = ?1",
            "DELETE FROM customer_mails WHERE order_id = ?1",
            "DELETE FROM invoice_mails WHERE status = 'wartet' AND invoice_id IN (SELECT id FROM invoices WHERE order_id = ?1)",
            "DELETE FROM ship_labels WHERE order_id = ?1",
        ] {
            tx.execute(sql, params![order_id]).map_err(err)?;
        }
    }
    tx.execute("UPDATE ebay_orders SET buyer = '', asked_name = NULL, tracking = '', erased = ?2 WHERE ebay_order_id = ?1", params![ebay_id, now()]).map_err(err)?;
    tx.commit().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput};
    use serde_json::json;

    // from the tests of eBay's event-notification-nodejs-sdk
    const HEADER: &str = "eyJhbGciOiJlY2RzYSIsImtpZCI6Ijk5MzYyNjFhLTdkN2ItNDYyMS1hMGYxLTk2Y2NiNDI4YWY0OSIsInNpZ25hdHVyZSI6Ik1FWUNJUUNmeGZJV3V4bVdjSUJRSjljNS9YN2lHREpxczJSQ0dzQkVhQWppbnlycmZBSWhBSVY2d0djVGlCdVY1S0pVaWYyaG9reXJMK1E5c3NIa2FkK214Mm5FRTI1dyIsImRpZ2VzdCI6IlNIQTEifQ==";
    const KEY: &str = "-----BEGIN PUBLIC KEY-----MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEZhhxXKtR+TOvtDbgTPCkSof02qgBB7IsYOyf76ilExJ/upAa/vKIKheOoCyOpcLmi4t0b4uepb7LLjmMr90FUg==-----END PUBLIC KEY-----";
    const NOTICE: &str = r#"{"metadata":{"topic":"MARKETPLACE_ACCOUNT_DELETION","schemaVersion":"1.0","deprecated":false},"notification":{"notificationId":"49feeaeb-4982-42d9-a377-9645b8479411_33f7e043-fed8-442b-9d44-791923bd9a6d","eventDate":"2021-03-19T20:43:59.462Z","publishDate":"2021-03-19T20:43:59.679Z","publishAttemptCount":1,"data":{"username":"test_user","userId":"ma8vp1jySJC","eiasToken":"nY+sHZ2PrBmdj6wVnY+sEZ2PrA2dj6wJnY+gAZGEpwmdj6x9nY+seQ=="}}}"#;

    fn purchase(id: &str, sku: &str, buyer: &str, state: &str) -> Value {
        json!({
            "orderId": id, "orderPaymentStatus": "PAID", "orderFulfillmentStatus": state, "buyer": { "username": buyer }, "buyerCheckoutNotes": "Klingel defekt",
            "pricingSummary": { "total": { "value": "15.00" } },
            "fulfillmentStartInstructions": [{ "shippingStep": { "shipTo": { "fullName": "Erika Muster", "email": "e@members.ebay.com",
                "contactAddress": { "addressLine1": "Weg 1", "postalCode": "10115", "city": "Berlin", "countryCode": "DE" } } } }],
            "lineItems": [{ "sku": sku, "title": "Vase", "quantity": 1, "lineItemCost": { "value": "15.00" } }],
        })
    }

    fn notice(name: &str, id: &str) -> Value {
        json!({ "metadata": { "topic": TOPIC }, "notification": { "data": { "username": name, "userId": id } } })
    }

    #[test]
    fn answers_the_check_of_the_address() {
        let db = Db::open_memory();
        assert!(challenge(&db, "abc").is_err());
        db.save_shop_settings(&crate::shop::ShopSettings { url: "http://10.0.0.8:8080".into(), public_url: "https://www.example.de/".into(), ..Default::default() }).unwrap();
        assert_eq!(db.ebay_deletion_url().as_deref(), Some("https://www.example.de/ebay-loeschung.php"));
        let token = db.ebay_deletion().unwrap().token;
        assert!(token.len() == 64 && token == db.ebay_deletion().unwrap().token);
        assert_eq!(challenge(&db, "abc").unwrap(), hash("abc", &token, "https://www.example.de/ebay-loeschung.php"));
        assert!(!db.ebay_deletion().unwrap().checked.is_empty());
        assert_eq!(hash("a", "b", "c"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[tokio::test]
    async fn only_takes_notices_from_ebay() {
        use axum::http::StatusCode;
        let app = axum::Router::new().fallback(|u: axum::http::Uri| async move {
            match u.path() {
                "/identity/v1/oauth2/token" => (StatusCode::OK, axum::Json(json!({ "access_token": "app", "expires_in": 7200 }))),
                "/commerce/notification/v1/public_key/9936261a-7d7b-4621-a0f1-96ccb428af49" => (StatusCode::OK, axum::Json(json!({ "key": KEY, "algorithm": "ECDSA", "digest": "SHA1" }))),
                "/commerce/notification/v1/public_key/down" => (StatusCode::BAD_GATEWAY, axum::Json(json!({}))),
                _ => (StatusCode::NOT_FOUND, axum::Json(json!({}))),
            }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ..Default::default() }).unwrap();
        crate::ebay_orders::import(&db, &purchase("1-1", "", "Test_User", "FULFILLED")).unwrap();

        let forged = |r: Result<usize, Refused>| matches!(r, Err(Refused::Forged(_)));
        let header = |kid: &str| base64::engine::general_purpose::STANDARD.encode(json!({ "alg": "ecdsa", "kid": kid, "signature": "MEUC", "digest": "SHA1" }).to_string());
        assert!(forged(receive(&db, "", NOTICE.as_bytes()).await));
        assert!(forged(receive(&db, HEADER, NOTICE.replace("test_user", "other").as_bytes()).await));
        assert!(forged(receive(&db, &header("unknown"), NOTICE.as_bytes()).await));
        assert!(forged(receive(&db, &header("../x"), NOTICE.as_bytes()).await));
        assert!(matches!(receive(&db, &header("down"), NOTICE.as_bytes()).await, Err(Refused::Later(_))));
        assert!(db.ebay_deletion().unwrap().received.is_empty() && db.deleted_ebay_orders().is_empty());

        assert_eq!(receive(&db, HEADER, NOTICE.as_bytes()).await, Ok(1));
        assert!(!db.ebay_deletion().unwrap().received.is_empty());
        std::env::remove_var("LAYRA_EBAY_API");
    }

    #[test]
    fn finished_orders_lose_the_buyer_and_invoices_keep_the_address() {
        let db = Db::open_memory();
        let sold = crate::ebay_orders::import(&db, &purchase("1-1", "", "erika42", "FULFILLED")).unwrap().unwrap();
        let other = crate::ebay_orders::import(&db, &purchase("2-2", "", "max", "FULFILLED")).unwrap().unwrap();
        let open = crate::ebay_orders::import(&db, &purchase("3-3", "", "erika42", "NOT_STARTED")).unwrap().unwrap();
        for id in [sold, other] {
            db.create_invoice(id, &Default::default()).ok();
            db.set_order_status(id, "abgerechnet").unwrap();
            db.log_mail(Some(id), "benachrichtigung", "e@members.ebay.com", "Neue Anfrage (Erika Muster)", Some("e@members.ebay.com unbekannt"));
        }
        assert_eq!(take(&db, &notice("nobody", "x")).unwrap(), 0);
        assert_eq!(take(&db, &notice("", "")).unwrap(), 0);
        assert_eq!(take(&db, &notice("ERIKA42", "x")).unwrap(), 2);

        let o = db.order(sold).unwrap().unwrap();
        assert_eq!((o.customer_name.as_str(), o.customer_address.as_str(), o.customer_email.as_str(), o.message.as_str()), ("", "", "", ""));
        assert_eq!(o.note, format!("eBay-Bestellung 1-1\n{NOTE}"));
        assert_eq!(db.ebay_order_for(sold).unwrap().buyer, "");
        let inv = db.invoices().unwrap().into_iter().find(|i| i.order_id == Some(sold)).unwrap();
        assert_eq!((inv.customer_name.as_str(), inv.customer_address.as_str(), inv.customer_email.as_str()), ("Erika Muster", "Weg 1\n10115 Berlin", ""));
        let log = db.mail_log(sold).unwrap();
        assert!(log.iter().all(|m| !format!("{m:?}").contains("Erika") && m.recipient.is_empty() && !m.error.as_deref().unwrap_or("").contains('@')), "{log:?}");

        assert_eq!(db.order(other).unwrap().unwrap().customer_name, "Erika Muster", "another buyer");
        assert_eq!(db.order(open).unwrap().unwrap().customer_address, "Weg 1\n10115 Berlin", "still to be shipped");
        assert_eq!(clean_up(&db, chrono::Utc::now()).unwrap(), 0);
        assert_eq!(clean_up(&db, chrono::Utc::now() + chrono::Duration::days(OPEN_DAYS + 1)).unwrap(), 1);
        assert_eq!(db.order(open).unwrap().unwrap().customer_address, "");
        // the next sync brings nothing back
        crate::ebay_orders::import(&db, &purchase("3-3", "", "erika42", "FULFILLED")).unwrap();
        assert_eq!((db.order(open).unwrap().unwrap().customer_name.as_str(), db.ebay_order_for(open).unwrap().buyer.as_str()), ("", ""));
    }

    #[test]
    fn a_later_buyer_of_the_same_order_stays() {
        let db = Db::open_memory();
        let id = db.create_request(&OrderInput { title: "Halter".into(), ..Default::default() }, "shop", "r", "", "de").unwrap();
        db.add_item(id, &ItemInput { description: "Halter".into(), quantity: Some(1.0), unit_price: 15.0, ..Default::default() }).unwrap();
        let sku = format!("LAYRA-A{id}-1");
        crate::ebay_orders::import(&db, &purchase("1-1", &sku, "erika42", "NOT_STARTED")).unwrap();
        let mut o = purchase("1-1", &sku, "erika42", "NOT_STARTED");
        o["cancelStatus"] = json!({ "cancelState": "CANCELED" });
        crate::ebay_orders::import(&db, &o).unwrap();
        crate::ebay_orders::import(&db, &purchase("2-2", &sku, "max", "NOT_STARTED")).unwrap();
        assert_eq!(take(&db, &notice("erika42", "")).unwrap(), 1);
        assert_eq!(db.order(id).unwrap().unwrap().customer_address, "Weg 1\n10115 Berlin");
        assert!(db.ebay_orders_of(&["erika42"]).unwrap().is_empty());
        assert_eq!(db.ebay_order_for(id).unwrap().buyer, "max");
    }
}
