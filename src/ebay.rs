//! eBay: a fixed-price listing for one customer's custom order ("Reserviert für …").
//!
//! eBay has no private offers for a single buyer, so Layra lists the order as a normal
//! "Sofort-Kaufen" listing with quantity 1 and a title that names the customer, and sends
//! the link to the customer. Uses the Sell Inventory API (inventory location, inventory item,
//! offer, publish, withdraw), the Account API (business policies) and the Media API (pictures)
//! with a user token from the OAuth authorization code grant. The refresh token is stored in
//! the database and is valid for 18 months.

use crate::db::{Db, DbResult};
use crate::orders::Order;
use base64::Engine;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ebay_listings (
    order_id   INTEGER PRIMARY KEY,
    sku        TEXT NOT NULL DEFAULT '',
    offer_id   TEXT NOT NULL DEFAULT '',
    listing_id TEXT NOT NULL DEFAULT '',
    url        TEXT NOT NULL DEFAULT '',
    price      REAL NOT NULL DEFAULT 0,
    status     TEXT NOT NULL DEFAULT '',
    error      TEXT NOT NULL DEFAULT '',
    checked    TEXT NOT NULL DEFAULT '',
    created    TEXT NOT NULL
);
"#;

const SCOPES: &str = "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory https://api.ebay.com/oauth/api_scope/sell.account.readonly https://api.ebay.com/oauth/api_scope/sell.fulfillment";
pub(crate) const LOCATION_KEY: &str = "layra";

/// When Layra lists a custom order on eBay by itself.
pub const AUTO_OFF: &str = "aus";
/// When the quote is sent by mail (the link goes into the mail).
pub const AUTO_MAIL: &str = "angebot";
/// Right when a shop request comes in, at the automatic guide price.
pub const AUTO_REQUEST: &str = "anfrage";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EbaySettings {
    pub sandbox: bool,
    /// App ID (Client ID) of the eBay developer keyset.
    pub client_id: String,
    /// Cert ID (Client Secret). Never sent to the browser.
    pub client_secret: String,
    /// RuName (eBay redirect URL name) of the keyset.
    pub ru_name: String,
    /// Never sent to the browser.
    pub refresh_token: String,
    /// When the refresh token expires (RFC 3339).
    pub refresh_expires: String,
    pub marketplace: String,
    pub category_id: String,
    pub payment_policy: String,
    pub return_policy: String,
    pub fulfillment_policy: String,
    pub postal_code: String,
    pub city: String,
    pub country: String,
    /// Item specifics, one "Name: Wert" per line.
    pub aspects: String,
    /// Title template with {kunde}, {titel} and {nr}.
    pub title: String,
    /// "aus", "angebot" or "anfrage".
    pub auto: String,
    /// Shipping positions ("Versand …") are left out of the price, because the
    /// fulfillment policy charges shipping on eBay.
    pub exclude_shipping: bool,
    /// Write an invoice for every eBay order (paid or open, as eBay reports it).
    pub auto_invoice: bool,
}

impl Default for EbaySettings {
    fn default() -> Self {
        Self {
            sandbox: false,
            client_id: String::new(),
            client_secret: String::new(),
            ru_name: String::new(),
            refresh_token: String::new(),
            refresh_expires: String::new(),
            marketplace: "EBAY_DE".into(),
            category_id: String::new(),
            payment_policy: String::new(),
            return_policy: String::new(),
            fulfillment_policy: String::new(),
            postal_code: String::new(),
            city: String::new(),
            country: "DE".into(),
            aspects: "Marke: Markenlos".into(),
            title: "Reserviert für {kunde}: {titel}".into(),
            auto: AUTO_MAIL.into(),
            exclude_shipping: true,
            auto_invoice: true,
        }
    }
}

impl EbaySettings {
    pub fn has_keys(&self) -> bool {
        !self.client_id.trim().is_empty() && !self.client_secret.trim().is_empty() && !self.ru_name.trim().is_empty()
    }
    pub fn connected(&self) -> bool {
        self.has_keys() && !self.refresh_token.is_empty()
    }
    /// What is still missing before a listing can be created.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if !self.connected() {
            m.push("Verbindung mit eBay");
        }
        if self.category_id.trim().is_empty() {
            m.push("Kategorie");
        }
        if self.payment_policy.is_empty() || self.return_policy.is_empty() || self.fulfillment_policy.is_empty() {
            m.push("Zahlungs-, Rücknahme- und Versandrichtlinie");
        }
        if self.postal_code.trim().is_empty() || self.country.trim().is_empty() {
            m.push("Artikelstandort (PLZ)");
        }
        m
    }
    pub fn ready(&self) -> bool {
        self.missing().is_empty()
    }
    /// For the browser: without secrets.
    pub fn public(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["client_secret"] = json!("");
        v["refresh_token"] = json!("");
        v["has_secret"] = json!(!self.client_secret.is_empty());
        v["connected"] = json!(self.connected());
        v["missing"] = json!(self.missing());
        v
    }

    fn api(&self) -> String {
        if let Ok(u) = std::env::var("LAYRA_EBAY_API") {
            return u.trim_end_matches('/').to_string();
        }
        if self.sandbox { "https://api.sandbox.ebay.com" } else { "https://api.ebay.com" }.into()
    }
    fn apim(&self) -> String {
        if let Ok(u) = std::env::var("LAYRA_EBAY_API") {
            return u.trim_end_matches('/').to_string();
        }
        if self.sandbox { "https://apim.sandbox.ebay.com" } else { "https://apim.ebay.com" }.into()
    }
    pub fn consent_url(&self, state: &str) -> String {
        let host = if self.sandbox { "https://auth.sandbox.ebay.com" } else { "https://auth.ebay.com" };
        format!(
            "{host}/oauth2/authorize?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}",
            enc(self.client_id.trim()),
            enc(self.ru_name.trim()),
            enc(SCOPES),
            enc(state)
        )
    }
    pub fn item_url(&self, listing_id: &str) -> String {
        let domain = if self.sandbox {
            "sandbox.ebay.com"
        } else {
            match self.marketplace.as_str() {
                "EBAY_AT" => "ebay.at",
                "EBAY_CH" => "ebay.ch",
                "EBAY_US" => "ebay.com",
                "EBAY_GB" => "ebay.co.uk",
                _ => "ebay.de",
            }
        };
        format!("https://www.{domain}/itm/{listing_id}")
    }
}

fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The authorization code from what the user pastes: the whole URL eBay redirected to, or
/// just the code.
pub fn extract_code(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(q) = s.split_once('?').map(|x| x.1).or(if s.contains("code=") { Some(s) } else { None }) {
        return q.split('&').find_map(|kv| kv.strip_prefix("code=")).map(dec).filter(|c| !c.is_empty());
    }
    Some(if s.contains('%') { dec(s) } else { s.to_string() })
}

/// One row per order that was listed on eBay.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Listing {
    pub order_id: i64,
    pub sku: String,
    pub offer_id: String,
    pub listing_id: String,
    pub url: String,
    pub price: f64,
    /// "aktiv", "verkauft", "beendet" or "fehler".
    pub status: String,
    pub error: String,
    pub checked: String,
    pub created: String,
}

impl Db {
    pub fn ebay_settings(&self) -> EbaySettings {
        self.setting_json("ebay").unwrap_or_default()
    }

    /// Saves the settings from the browser: empty secrets keep the stored ones; changed keys
    /// or environment drop the connection.
    pub fn save_ebay_settings(&self, mut s: EbaySettings) -> DbResult<()> {
        let old = self.ebay_settings();
        if s.client_secret.trim().is_empty() {
            s.client_secret = old.client_secret.clone();
        }
        let same_keys = s.client_id.trim() == old.client_id.trim() && s.client_secret == old.client_secret && s.sandbox == old.sandbox;
        if same_keys {
            s.refresh_token = old.refresh_token.clone();
            s.refresh_expires = old.refresh_expires.clone();
        } else {
            s.refresh_token.clear();
            s.refresh_expires.clear();
            clear_token();
        }
        if ![AUTO_OFF, AUTO_MAIL, AUTO_REQUEST].contains(&s.auto.as_str()) {
            s.auto = AUTO_MAIL.into();
        }
        if s.marketplace.trim().is_empty() {
            s.marketplace = "EBAY_DE".into();
        }
        self.write_ebay(&s)
    }

    fn write_ebay(&self, s: &EbaySettings) -> DbResult<()> {
        self.set_setting("ebay", &serde_json::to_string(s).map_err(err)?)
    }

    pub fn ebay_listing(&self, order_id: i64) -> Option<Listing> {
        self.c()
            .query_row(
                "SELECT order_id, sku, offer_id, listing_id, url, price, status, error, checked, created FROM ebay_listings WHERE order_id = ?1",
                params![order_id],
                |r| {
                    Ok(Listing {
                        order_id: r.get(0)?,
                        sku: r.get(1)?,
                        offer_id: r.get(2)?,
                        listing_id: r.get(3)?,
                        url: r.get(4)?,
                        price: r.get(5)?,
                        status: r.get(6)?,
                        error: r.get(7)?,
                        checked: r.get(8)?,
                        created: r.get(9)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn save_listing(&self, l: &Listing) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO ebay_listings (order_id, sku, offer_id, listing_id, url, price, status, error, checked, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(order_id) DO UPDATE SET sku = excluded.sku, offer_id = excluded.offer_id, listing_id = excluded.listing_id,
                   url = excluded.url, price = excluded.price, status = excluded.status, error = excluded.error, checked = excluded.checked",
                params![l.order_id, l.sku, l.offer_id, l.listing_id, l.url, l.price, l.status, l.error, l.checked, l.created],
            )
            .map_err(err)?;
        Ok(())
    }
}

// ---------- HTTP ----------

static TOKEN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

fn clear_token() {
    if let Ok(mut t) = TOKEN.lock() {
        *t = None;
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(60)).build().unwrap_or_default()
}

fn basic(s: &EbaySettings) -> String {
    let raw = format!("{}:{}", s.client_id.trim(), s.client_secret.trim());
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(raw))
}

/// eBay's error answer as one readable line.
fn ebay_error(status: reqwest::StatusCode, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if let Some(list) = v.get("errors").and_then(Value::as_array) {
        let msgs: Vec<String> = list
            .iter()
            .map(|e| {
                let m = e.get("longMessage").or(e.get("message")).and_then(Value::as_str).unwrap_or("");
                match e.get("errorId").and_then(Value::as_i64) {
                    Some(id) => format!("{m} ({id})"),
                    None => m.to_string(),
                }
            })
            .collect();
        return format!("eBay: {}", msgs.join("; "));
    }
    if let Some(d) = v.get("error_description").and_then(Value::as_str) {
        return format!("eBay: {d}");
    }
    format!("eBay antwortet mit {status}: {}", body.chars().take(300).collect::<String>())
}

async fn read(r: Result<reqwest::Response, reqwest::Error>) -> DbResult<(reqwest::StatusCode, Value)> {
    let r = r.map_err(|e| format!("eBay nicht erreichbar: {e}"))?;
    let status = r.status();
    let body = r.text().await.map_err(err)?;
    if !status.is_success() {
        return Err(ebay_error(status, &body));
    }
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

/// Exchanges the authorization code and stores the refresh token.
pub async fn connect(db: &Db, code: &str) -> DbResult<()> {
    let mut s = db.ebay_settings();
    if !s.has_keys() {
        return Err("App ID, Cert ID und RuName fehlen".into());
    }
    let form = format!("grant_type=authorization_code&code={}&redirect_uri={}", enc(code), enc(s.ru_name.trim()));
    let (_, v) = read(
        client()
            .post(format!("{}/identity/v1/oauth2/token", s.api()))
            .header("Authorization", basic(&s))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await,
    )
    .await?;
    let refresh = v.get("refresh_token").and_then(Value::as_str).ok_or("eBay hat kein Refresh-Token geliefert")?;
    let secs = v.get("refresh_token_expires_in").and_then(Value::as_i64).unwrap_or(47_304_000);
    s.refresh_token = refresh.to_string();
    s.refresh_expires = (chrono::Utc::now() + chrono::Duration::seconds(secs)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    if let (Some(t), Some(exp)) = (v.get("access_token").and_then(Value::as_str), v.get("expires_in").and_then(Value::as_u64)) {
        if let Ok(mut c) = TOKEN.lock() {
            *c = Some((t.to_string(), Instant::now() + Duration::from_secs(exp.saturating_sub(120))));
        }
    }
    db.write_ebay(&s)
}

pub fn disconnect(db: &Db) -> DbResult<()> {
    let mut s = db.ebay_settings();
    s.refresh_token.clear();
    s.refresh_expires.clear();
    clear_token();
    db.write_ebay(&s)
}

pub(crate) async fn access_token(s: &EbaySettings) -> DbResult<String> {
    if !s.connected() {
        return Err("Layra ist nicht mit eBay verbunden (Einstellungen → eBay)".into());
    }
    if let Ok(t) = TOKEN.lock() {
        if let Some((tok, until)) = t.as_ref() {
            if *until > Instant::now() {
                return Ok(tok.clone());
            }
        }
    }
    let form = format!("grant_type=refresh_token&refresh_token={}&scope={}", enc(&s.refresh_token), enc(SCOPES));
    let (_, v) = read(
        client()
            .post(format!("{}/identity/v1/oauth2/token", s.api()))
            .header("Authorization", basic(s))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await,
    )
    .await
    .map_err(|e| format!("{e} – verbinde Layra unter Einstellungen → eBay neu"))?;
    let tok = v.get("access_token").and_then(Value::as_str).ok_or("eBay hat kein Access-Token geliefert")?.to_string();
    let exp = v.get("expires_in").and_then(Value::as_u64).unwrap_or(7200);
    if let Ok(mut c) = TOKEN.lock() {
        *c = Some((tok.clone(), Instant::now() + Duration::from_secs(exp.saturating_sub(120))));
    }
    Ok(tok)
}

pub(crate) struct Api {
    pub(crate) s: EbaySettings,
    token: String,
    http: reqwest::Client,
}

impl Api {
    pub(crate) async fn new(db: &Db) -> DbResult<Api> {
        let s = db.ebay_settings();
        let token = access_token(&s).await?;
        Ok(Api { s, token, http: client() })
    }
    pub(crate) fn req(&self, m: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(m, format!("{}{path}", self.s.api()))
            .bearer_auth(&self.token)
            .header("Content-Language", "de-DE")
            .header("Accept-Language", "de-DE")
            .header("X-EBAY-C-MARKETPLACE-ID", self.s.marketplace.as_str())
    }
    pub(crate) async fn get(&self, path: &str) -> DbResult<Value> {
        Ok(read(self.req(reqwest::Method::GET, path).send().await).await?.1)
    }
    pub(crate) async fn send(&self, m: reqwest::Method, path: &str, body: &Value) -> DbResult<Value> {
        Ok(read(self.req(m, path).json(body).send().await).await?.1)
    }

    pub(crate) async fn ensure_location(&self) -> DbResult<()> {
        let path = format!("/sell/inventory/v1/location/{LOCATION_KEY}");
        let r = self.req(reqwest::Method::GET, &path).send().await.map_err(|e| format!("eBay nicht erreichbar: {e}"))?;
        if r.status().is_success() {
            return Ok(());
        }
        let mut address = json!({ "postalCode": self.s.postal_code.trim(), "country": self.s.country.trim().to_uppercase() });
        if !self.s.city.trim().is_empty() {
            address["city"] = json!(self.s.city.trim());
        }
        self.send(
            reqwest::Method::POST,
            &path,
            &json!({ "location": { "address": address }, "locationTypes": ["WAREHOUSE"], "name": "Layra", "merchantLocationStatus": "ENABLED" }),
        )
        .await?;
        Ok(())
    }

    /// Downloads a picture from eBay's picture servers: (content type, bytes).
    pub(crate) async fn download(&self, url: &str) -> DbResult<(String, Vec<u8>)> {
        let r = self.http.get(url).send().await.map_err(|e| format!("Bild von eBay nicht ladbar: {e}"))?;
        if !r.status().is_success() {
            return Err(format!("Bild von eBay nicht ladbar: HTTP {}", r.status()));
        }
        let ct = r.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("image/jpeg").to_string();
        let data = r.bytes().await.map_err(|e| format!("Bild von eBay nicht ladbar: {e}"))?.to_vec();
        if data.len() > 12 * 1024 * 1024 {
            return Err("Bild von eBay ist zu groß".into());
        }
        Ok((if ct.starts_with("image/") { ct } else { "image/jpeg".into() }, data))
    }

    pub(crate) async fn upload_image(&self, name: &str, content_type: &str, data: Vec<u8>) -> DbResult<String> {
        let part = reqwest::multipart::Part::bytes(data).file_name(name.to_string()).mime_str(content_type).map_err(err)?;
        let form = reqwest::multipart::Form::new().part("image", part);
        let r = self
            .http
            .post(format!("{}/commerce/media/v1_beta/image/create_image_from_file", self.s.apim()))
            .bearer_auth(&self.token)
            .multipart(form)
            .send()
            .await;
        let (_, v) = read(r).await?;
        v.get("imageUrl").and_then(Value::as_str).map(str::to_string).ok_or_else(|| "eBay hat keine Bild-URL geliefert".into())
    }
}

/// Business policies of the seller, for the settings page.
pub async fn policies(db: &Db) -> DbResult<Value> {
    let api = Api::new(db).await?;
    let mp = api.s.marketplace.clone();
    let mut out = json!({});
    for (kind, key) in [("payment", "paymentPolicies"), ("return", "returnPolicies"), ("fulfillment", "fulfillmentPolicies")] {
        let v = api.get(&format!("/sell/account/v1/{kind}_policy?marketplace_id={mp}")).await?;
        let id_key = format!("{kind}PolicyId");
        let list: Vec<Value> = v
            .get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|p| json!({ "id": p.get(&id_key).cloned().unwrap_or_default(), "name": p.get("name").cloned().unwrap_or_default() })).collect())
            .unwrap_or_default();
        out[kind] = json!(list);
    }
    Ok(out)
}

pub(crate) fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn is_shipping(desc: &str) -> bool {
    let first = desc.lines().next().unwrap_or("").trim().to_lowercase();
    first.starts_with("versand") || first.starts_with("shipping")
}

pub(crate) fn is_image(name: &str, ct: &str) -> bool {
    let n = name.to_lowercase();
    ct.starts_with("image/") || [".jpg", ".jpeg", ".png", ".webp", ".gif", ".heic", ".avif"].iter().any(|e| n.ends_with(e))
}

pub(crate) fn image_type(name: &str, ct: &str) -> String {
    if ct.starts_with("image/") {
        return ct.to_string();
    }
    let n = name.to_lowercase();
    if n.ends_with(".png") {
        "image/png"
    } else if n.ends_with(".webp") {
        "image/webp"
    } else if n.ends_with(".gif") {
        "image/gif"
    } else {
        "image/jpeg"
    }
    .into()
}

/// Title and description of the listing.
pub fn texts(s: &EbaySettings, db: &Db, o: &Order) -> DbResult<(String, String, f64)> {
    let q = db.quote(o.id)?;
    let items: Vec<_> = q.items.iter().filter(|i| !(s.exclude_shipping && is_shipping(&i.description))).collect();
    let price = (items.iter().map(|i| i.total).sum::<f64>() * 100.0).round() / 100.0;
    if price <= 0.0 {
        return Err("Der Auftrag hat keinen Preis über 0 € (ohne Versand)".into());
    }
    let what = o.title.trim().trim_start_matches("Anfrage:").trim();
    let what = if what.is_empty() { "3D-Druck nach Wunsch" } else { what };
    let mut title = s
        .title
        .replace("{kunde}", o.customer_name.trim())
        .replace("{titel}", what)
        .replace("{nr}", &format!("A-{}", o.id));
    if title.trim().is_empty() {
        title = format!("Reserviert für {}: {what}", o.customer_name.trim());
    }
    let title: String = title.chars().take(80).collect();
    let c = db.company();
    let mut d = format!(
        "<p><b>Individuelles Angebot A-{} für {}.</b> Bitte nur kaufen, wenn es mit uns so abgesprochen ist.</p><ul>",
        o.id,
        html(o.customer_name.trim())
    );
    for i in &items {
        let mut lines = i.description.lines();
        let head = lines.next().unwrap_or("");
        let rest: Vec<&str> = lines.collect();
        let qty = if (i.quantity - 1.0).abs() > 1e-9 { format!("{} × ", crate::mail::number(i.quantity, if i.quantity.fract() == 0.0 { 0 } else { 2 })) } else { String::new() };
        d += &format!("<li>{qty}{}{}</li>", html(head), if rest.is_empty() { String::new() } else { format!("<br>{}", html(&rest.join(", "))) });
    }
    d += "</ul>";
    if s.exclude_shipping {
        d += "<p>Der Preis gilt für alle Positionen zusammen, Versand wie bei eBay angegeben.</p>";
    }
    if c.small_business {
        d += "<p>Gemäß § 19 UStG wird keine Umsatzsteuer berechnet.</p>";
    }
    if !c.name.is_empty() {
        d += &format!("<p>{}</p>", html(&c.name));
    }
    Ok((title, d, price))
}

fn aspects(s: &EbaySettings) -> Value {
    aspects_from(&s.aspects)
}

/// Item specifics from "Name: Wert" lines (several values with |).
pub(crate) fn aspects_from(text: &str) -> Value {
    let mut m = serde_json::Map::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let (k, v) = (k.trim(), v.trim());
            if !k.is_empty() && !v.is_empty() {
                let vals: Vec<Value> = v.split('|').map(|x| json!(x.trim())).collect();
                m.insert(k.to_string(), Value::Array(vals));
            }
        }
    }
    Value::Object(m)
}

/// Lists the order on eBay (or returns the active listing).
pub async fn create_listing(db: &Db, order_id: i64) -> DbResult<Listing> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    if o.status == "storniert" {
        return Err("Der Auftrag ist storniert".into());
    }
    let s = db.ebay_settings();
    let (title, description, price) = texts(&s, db, &o)?;
    if let Some(l) = db.ebay_listing(order_id) {
        if l.status == "verkauft" || (l.status == "aktiv" && (l.price - price).abs() < 0.005) {
            return Ok(l);
        }
        if l.status == "aktiv" {
            // the price changed since: end the old listing and list again
            end_listing(db, order_id).await?;
        }
    }
    let missing = s.missing();
    if !missing.is_empty() {
        return Err(format!("eBay ist noch nicht fertig eingerichtet, es fehlt: {}", missing.join(", ")));
    }
    let now = crate::db::now();
    let mut l = Listing {
        order_id,
        sku: format!("LAYRA-A{order_id}-{}", chrono::Utc::now().timestamp()),
        offer_id: String::new(),
        listing_id: String::new(),
        url: String::new(),
        price,
        status: "fehler".into(),
        error: String::new(),
        checked: now.clone(),
        created: now,
    };
    let old = db.ebay_listing(order_id);
    let r = publish(db, &s, &o, &mut l, &title, &description, old.as_ref()).await;
    if let Err(e) = &r {
        l.error = e.clone();
        l.status = "fehler".into();
    }
    db.save_listing(&l)?;
    r.map(|_| l)
}

async fn publish(db: &Db, s: &EbaySettings, o: &Order, l: &mut Listing, title: &str, description: &str, old: Option<&Listing>) -> DbResult<()> {
    let api = Api::new(db).await?;
    // a failed earlier attempt may have left an unpublished offer behind
    if let Some(old) = old.filter(|x| !x.offer_id.is_empty() && x.listing_id.is_empty()) {
        let _ = api.req(reqwest::Method::DELETE, &format!("/sell/inventory/v1/offer/{}", old.offer_id)).send().await;
    }
    api.ensure_location().await?;

    let mut images = Vec::new();
    for f in db.files(o.id)?.iter().filter(|f| is_image(&f.name, &f.content_type)).take(12) {
        if let Some((f, data)) = db.file(f.id)? {
            images.push(api.upload_image(&f.name, &image_type(&f.name, &f.content_type), data).await?);
        }
    }
    if images.is_empty() {
        let logo = db.logo().ok_or("eBay braucht mindestens ein Bild: lade ein Foto beim Auftrag hoch oder hinterlege ein Logo unter Firma & Rechnung")?;
        images.push(api.upload_image("logo.png", "image/png", logo).await?);
    }

    api.send(
        reqwest::Method::PUT,
        &format!("/sell/inventory/v1/inventory_item/{}", l.sku),
        &json!({
            "availability": { "shipToLocationAvailability": { "quantity": 1 } },
            "condition": "NEW",
            "product": { "title": title, "description": description, "aspects": aspects(s), "imageUrls": images },
        }),
    )
    .await?;
    let v = api
        .send(
            reqwest::Method::POST,
            "/sell/inventory/v1/offer",
            &json!({
                "sku": l.sku,
                "marketplaceId": s.marketplace,
                "format": "FIXED_PRICE",
                "availableQuantity": 1,
                "categoryId": s.category_id.trim(),
                "listingDescription": description,
                "listingDuration": "GTC",
                "listingPolicies": {
                    "paymentPolicyId": s.payment_policy,
                    "returnPolicyId": s.return_policy,
                    "fulfillmentPolicyId": s.fulfillment_policy,
                },
                "merchantLocationKey": LOCATION_KEY,
                "pricingSummary": { "price": { "value": format!("{:.2}", l.price), "currency": "EUR" } },
            }),
        )
        .await?;
    l.offer_id = v.get("offerId").and_then(Value::as_str).ok_or("eBay hat keine Angebots-ID geliefert")?.to_string();
    let v = api.send(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/publish", l.offer_id), &json!({})).await?;
    l.listing_id = v.get("listingId").and_then(Value::as_str).ok_or("eBay hat keine Artikelnummer geliefert")?.to_string();
    l.url = s.item_url(&l.listing_id);
    l.status = "aktiv".into();
    l.error.clear();
    tracing::info!("eBay: Auftrag A-{} eingestellt als {} ({:.2} €)", o.id, l.listing_id, l.price);
    Ok(())
}

/// Ends the listing on eBay (the offer is withdrawn).
pub async fn end_listing(db: &Db, order_id: i64) -> DbResult<Listing> {
    let mut l = db.ebay_listing(order_id).ok_or("Der Auftrag hat kein eBay-Angebot")?;
    if l.status == "aktiv" && !l.offer_id.is_empty() {
        let api = Api::new(db).await?;
        api.send(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/withdraw", l.offer_id), &json!({})).await?;
    }
    if l.status != "verkauft" {
        l.status = "beendet".into();
    }
    l.checked = crate::db::now();
    db.save_listing(&l)?;
    Ok(l)
}

/// Asks eBay whether the listing was bought. A bought listing moves a request or quote to "offen".
pub async fn refresh(db: &Db, order_id: i64) -> DbResult<Option<Listing>> {
    let Some(mut l) = db.ebay_listing(order_id) else { return Ok(None) };
    if l.status != "aktiv" || l.offer_id.is_empty() {
        return Ok(Some(l));
    }
    let api = Api::new(db).await?;
    let v = api.get(&format!("/sell/inventory/v1/offer/{}", l.offer_id)).await?;
    let sold = v.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(0);
    let status = v.pointer("/listing/listingStatus").and_then(Value::as_str).unwrap_or("");
    if sold > 0 {
        l.status = "verkauft".into();
        if let Some(o) = db.order(order_id)? {
            if o.status == "anfrage" || o.status == "angebot" {
                db.set_order_status(order_id, "offen")?;
            }
        }
        tracing::info!("eBay: Angebot zu Auftrag A-{order_id} wurde gekauft");
    } else if status == "ENDED" || v.get("status").and_then(Value::as_str) == Some("UNPUBLISHED") {
        l.status = "beendet".into();
    }
    l.checked = crate::db::now();
    db.save_listing(&l)?;
    Ok(Some(l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_from_redirect_url() {
        assert_eq!(extract_code("https://example.org/ok?state=x&code=v%5E1.1%23i%5E1&expires_in=299").as_deref(), Some("v^1.1#i^1"));
        assert_eq!(extract_code("v^1.1#abc").as_deref(), Some("v^1.1#abc"));
        assert_eq!(extract_code("code=abc&expires_in=1").as_deref(), Some("abc"));
        assert_eq!(extract_code("  "), None);
    }

    #[test]
    fn settings_keep_secrets_and_report_missing() {
        let db = Db::open_memory();
        let mut s = EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), ..Default::default() };
        db.save_ebay_settings(s.clone()).unwrap();
        let mut stored = db.ebay_settings();
        stored.refresh_token = "rt".into();
        db.write_ebay(&stored).unwrap();
        s.client_secret.clear();
        s.category_id = "123".into();
        db.save_ebay_settings(s.clone()).unwrap();
        let st = db.ebay_settings();
        assert_eq!(st.client_secret, "sec");
        assert_eq!(st.refresh_token, "rt", "same keys keep the connection");
        assert_eq!(st.public()["client_secret"], "");
        assert!(st.missing().iter().any(|m| m.contains("richtlinie")));
        s.sandbox = true;
        db.save_ebay_settings(s).unwrap();
        assert!(db.ebay_settings().refresh_token.is_empty(), "other environment drops the connection");
    }

    #[test]
    fn texts_leave_out_shipping() {
        use crate::orders::{ItemInput, OrderInput};
        let db = Db::open_memory();
        let id = db
            .create_request(&OrderInput { title: "Anfrage: Halter".into(), customer_name: "Max".into(), customer_email: "m@x.de".into(), ..Default::default() }, "shop", "r1", "", "de")
            .unwrap();
        db.add_item(id, &ItemInput { description: "3D-Druck: Halter\nPLA".into(), quantity: Some(2.0), unit_price: 7.5, ..Default::default() }).unwrap();
        db.add_item(id, &ItemInput { description: "Versand\nDHL".into(), quantity: Some(1.0), unit_price: 5.49, ..Default::default() }).unwrap();
        let s = EbaySettings::default();
        let (title, desc, price) = texts(&s, &db, &db.order(id).unwrap().unwrap()).unwrap();
        assert_eq!(title, "Reserviert für Max: Halter");
        assert_eq!(price, 15.0);
        assert!(desc.contains("2 × 3D-Druck: Halter") && !desc.contains("DHL"));
        assert_eq!(aspects(&EbaySettings { aspects: "Marke: Markenlos\nFarbe: Rot | Blau\nkaputt".into(), ..s })["Farbe"], json!(["Rot", "Blau"]));
    }
}
