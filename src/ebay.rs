//! eBay: a fixed-price listing for one customer's custom order ("Reserviert für …").
//!
//! eBay has no private offers for a single buyer, so Layra lists the order as a normal
//! "Sofort-Kaufen" listing with quantity 1 and a title that names the customer, and sends
//! the link to the customer. Uses the Sell Inventory API (inventory location, inventory item,
//! offer, publish, withdraw), the Account API (business policies) and the Media API (pictures)
//! with a user token from the OAuth authorization code grant. The refresh token is stored in
//! the database and is valid for 18 months.

use crate::db::{Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::orders::Order;
use base64::Engine;
use crate::sql::params;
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

const SCOPES: &str = "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory https://api.ebay.com/oauth/api_scope/sell.account.readonly https://api.ebay.com/oauth/api_scope/sell.account https://api.ebay.com/oauth/api_scope/sell.fulfillment https://api.ebay.com/oauth/api_scope/sell.marketing";
/// Scopes of connections made with 2.16.2 – 2.17.0 (no marketing API, so no coupons).
const SCOPES_2_16: &str = "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory https://api.ebay.com/oauth/api_scope/sell.account.readonly https://api.ebay.com/oauth/api_scope/sell.account https://api.ebay.com/oauth/api_scope/sell.fulfillment";
/// Scopes of connections made before 2.16.2 (no write access to the account API).
/// Refreshing with SCOPES fails for those, so Layra falls back to these.
const OLD_SCOPES: &str = "https://api.ebay.com/oauth/api_scope https://api.ebay.com/oauth/api_scope/sell.inventory https://api.ebay.com/oauth/api_scope/sell.account.readonly https://api.ebay.com/oauth/api_scope/sell.fulfillment";
pub(crate) const LOCATION_KEY: &str = "layra";
/// Entry of [`EbaySettings::missing`]; not needed where a shipping method brings its policy.
pub const NO_SHIPPING_POLICY: &str = "Versandrichtlinie (oder Versandart)";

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
    /// Name and address from the company data go into every offer as its manufacturer. The EU
    /// asks for it (GPSR), eBay may hide offers without it.
    pub manufacturer: bool,
    /// Title template with {kunde}, {titel} and {nr}.
    pub title: String,
    /// "aus", "angebot" or "anfrage".
    pub auto: String,
    /// Shipping positions ("Versand …") are left out of the price, because the
    /// fulfillment policy charges shipping on eBay.
    pub exclude_shipping: bool,
    /// Write an invoice for every eBay order (paid or open, as eBay reports it).
    pub auto_invoice: bool,
    /// Mail this invoice to the buyer once the order is paid.
    pub mail_invoice: bool,
    /// eBay fees, only for the profit overview (never on an invoice): "gewerblich" or "privat".
    pub fee_seller: String,
    /// Sales commission in percent of the order total (incl. shipping), as eBay charges it.
    pub fee_percent: f64,
    /// Fixed fee per order up to `fee_fixed_limit` …
    pub fee_fixed: f64,
    /// … and above it.
    pub fee_fixed_high: f64,
    pub fee_fixed_limit: f64,
    /// Fee for a fixed-price listing, taken when it goes online and every month after that.
    pub fee_listing: f64,
    /// VAT that comes on top of the amounts above (%), 0 if they include it.
    pub fee_vat: f64,
    /// Every sale runs through eBay: estimate the fee for every order, also before it is listed
    /// (Niklas, 2026-12-25). Off: only eBay orders and running custom listings.
    pub fee_all_orders: bool,
    /// Look of the descriptions: color of headings and lines (#rrggbb), logo on top.
    pub look_color: String,
    pub look_logo: bool,
    /// "Über uns" below every description of an article, `{firma}` and `{ort}` come from the company
    /// data. Empty for none.
    pub about: String,
}

/// eBay.de fees for business sellers since 1 July 2026, without VAT: 14 % for most categories (Verschiedenes, Bastel- &
/// Künstlerbedarf, Möbel & Wohnen …) on the total incl. shipping, plus 0.35 € per order,
/// 0.45 € above 10 €. Private sellers in Germany pay no sales fees.
pub const FEE_BUSINESS: (f64, f64, f64, f64) = (14.0, 0.35, 0.45, 10.0);
/// German VAT on top of them (Niklas, 2026-12-27). eBay lists its fees without it.
pub const FEE_VAT: f64 = 19.0;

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
            look_color: crate::description::DEFAULT_COLOR.into(),
            look_logo: true,
            about: crate::description::DEFAULT_ABOUT.into(),
            category_id: String::new(),
            payment_policy: String::new(),
            return_policy: String::new(),
            fulfillment_policy: String::new(),
            postal_code: String::new(),
            city: String::new(),
            country: "DE".into(),
            aspects: "Marke: Markenlos".into(),
            manufacturer: true,
            title: "Reserviert für {kunde}: {titel}".into(),
            auto: AUTO_MAIL.into(),
            exclude_shipping: true,
            auto_invoice: true,
            mail_invoice: true,
            fee_seller: "gewerblich".into(),
            fee_percent: FEE_BUSINESS.0,
            fee_fixed: FEE_BUSINESS.1,
            fee_fixed_high: FEE_BUSINESS.2,
            fee_fixed_limit: FEE_BUSINESS.3,
            fee_listing: 0.35,
            fee_vat: FEE_VAT,
            fee_all_orders: true,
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
        if self.payment_policy.is_empty() || self.return_policy.is_empty() {
            m.push("Zahlungs- und Rücknahmerichtlinie");
        }
        if self.fulfillment_policy.is_empty() {
            m.push(NO_SHIPPING_POLICY);
        }
        if self.postal_code.trim().is_empty() || self.country.trim().is_empty() {
            m.push("Artikelstandort (PLZ)");
        }
        m
    }
    pub fn ready(&self) -> bool {
        self.missing().is_empty()
    }
    /// Estimated eBay fees for an order of this total (incl. shipping), for the profit
    /// overview. Layra takes the real fee from eBay once the order reports it.
    pub fn estimate_fee(&self, total: f64) -> f64 {
        if !total.is_finite() || total <= 0.0 {
            return 0.0;
        }
        let fixed = if total > self.fee_fixed_limit { self.fee_fixed_high } else { self.fee_fixed };
        crate::orders::round2((total * self.fee_percent / 100.0 + fixed) * self.vat())
    }
    fn vat(&self) -> f64 {
        1.0 + self.fee_vat / 100.0
    }
    /// What a listing costs when it goes online and for every further month.
    pub fn listing_fee(&self) -> f64 {
        if self.fee_seller == "privat" { 0.0 } else { crate::orders::round2(self.fee_listing * self.vat()) }
    }
    /// The fee settings for the calculator.
    pub fn channel_fees(&self) -> crate::calc::ChannelFees {
        crate::calc::ChannelFees {
            rate: self.fee_percent / 100.0 * self.vat(),
            fixed: self.fee_fixed * self.vat(),
            fixed_high: self.fee_fixed_high * self.vat(),
            limit: self.fee_fixed_limit,
        }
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

    pub(crate) fn api(&self) -> String {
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

pub(crate) fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

/// Percent-decoding of a query value (also used for Etsy).
pub(crate) fn url_decode(s: &str) -> String {
    dec(s)
}

fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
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

const LISTING_COLS: &str = "order_id, sku, offer_id, listing_id, url, price, status, error, checked, created";

fn row_listing(r: &crate::sql::Row) -> crate::sql::Result<Listing> {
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
}

impl Db {
    pub fn ebay_settings(&self) -> EbaySettings {
        let mut s: EbaySettings = self.setting_json("ebay").unwrap_or_default();
        if crate::description::OLD_ABOUTS.contains(&s.about.replace('\r', "").trim()) {
            s.about = crate::description::DEFAULT_ABOUT.into();
        }
        s
    }

    /// Saves the settings from the browser: empty secrets keep the stored ones; changed keys
    /// or environment drop the connection.
    pub fn save_ebay_settings(&self, mut s: EbaySettings) -> DbResult<()> {
        let old = self.ebay_settings();
        if s.client_secret.trim().is_empty() {
            s.client_secret = old.client_secret.clone();
        }
        let same_keys = s.client_id.trim() == old.client_id.trim() && s.client_secret == old.client_secret;
        if same_keys {
            s.refresh_token = old.refresh_token.clone();
            s.refresh_expires = old.refresh_expires.clone();
        } else {
            s.refresh_token.clear();
            s.refresh_expires.clear();
        }
        if ![AUTO_OFF, AUTO_MAIL, AUTO_REQUEST].contains(&s.auto.as_str()) {
            s.auto = AUTO_MAIL.into();
        }
        if s.marketplace.trim().is_empty() {
            s.marketplace = "EBAY_DE".into();
        }
        if s.fee_seller != "privat" {
            s.fee_seller = "gewerblich".into();
        }
        for v in [&mut s.fee_percent, &mut s.fee_fixed, &mut s.fee_fixed_high, &mut s.fee_fixed_limit, &mut s.fee_listing, &mut s.fee_vat] {
            if !v.is_finite() || *v < 0.0 {
                *v = 0.0;
            }
        }
        s.fee_percent = s.fee_percent.min(100.0);
        s.fee_vat = s.fee_vat.min(100.0);
        if s.sandbox == old.sandbox {
            return self.write_ebay(&s);
        }
        self.atomic(|| {
            crate::ebay_switch::switch(self, &old, &mut s)?;
            self.write_ebay(&s)?;
            self.track_ebay_listings()
        })
    }

    pub(crate) fn write_ebay(&self, s: &EbaySettings) -> DbResult<()> {
        self.set_setting("ebay", &serde_json::to_string(s).map_err(err)?)
    }

    /// Item numbers of all custom-order listings ("Reserviert für …"), also ended ones.
    pub fn ebay_custom_listing_ids(&self) -> DbResult<Vec<String>> {
        let c = self.c();
        let mut st = c.prepare("SELECT listing_id FROM ebay_listings WHERE listing_id != ''").map_err(err)?;
        let ids = st.query_map([], |r| r.get::<_, String>(0)).map_err(err)?.collect::<Result<Vec<_>, _>>().map_err(err)?;
        Ok(ids)
    }

    pub fn ebay_listing(&self, order_id: i64) -> Option<Listing> {
        self.select_of(Of::Order, "ebay_listing", order_id, &format!("SELECT {LISTING_COLS}, order_id FROM ebay_listings WHERE order_id {IN_LIST}"), row_listing).ok()?.pop()
    }

    /// Listings of orders that run on eBay.
    pub fn active_listings(&self) -> DbResult<Vec<Listing>> {
        let rows = self.c().query_all(&format!("SELECT {LISTING_COLS} FROM ebay_listings WHERE status = 'aktiv'"), []).map_err(err)?;
        rows.iter().map(row_listing).collect::<Result<_, _>>().map_err(err)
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
        self.track_ebay_listings()
    }
}

// ---------- HTTP ----------

/// Before a second try.
const PAUSE: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1500 });

/// Token of the seller: (connection it was made for, token, until).
static TOKEN: Mutex<Option<(String, String, Instant)>> = Mutex::new(None);
/// Token of the app itself, for what is the same for every seller: (server and app, token, until).
static APP_TOKEN: Mutex<Option<(String, String, Instant)>> = Mutex::new(None);

/// Tests that point Layra at a mock eBay (env LAYRA_EBAY_API) run one at a time.
#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub(crate) fn clear_token_for_tests() {
    clear_token();
    *APP_TOKEN.lock().unwrap() = None;
}

#[cfg(test)]
impl Db {
    pub(crate) fn save_ebay_settings_raw(&self, s: &EbaySettings) -> DbResult<()> {
        self.write_ebay(s)
    }
}

fn clear_token() {
    if let Ok(mut t) = TOKEN.lock() {
        *t = None;
    }
}

/// The connection a token is good for. A new sign-in or a switch between sandbox and live needs a new one.
fn connection(s: &EbaySettings) -> String {
    format!("{}|{}|{}", s.api(), s.client_id.trim(), s.refresh_token)
}

fn keep_token(s: &EbaySettings, answer: &Value) -> Option<String> {
    let token = answer.get("access_token")?.as_str()?.to_string();
    let secs = answer.get("expires_in").and_then(Value::as_u64).unwrap_or(7200);
    if let Ok(mut t) = TOKEN.lock() {
        *t = Some((connection(s), token.clone(), Instant::now() + Duration::from_secs(secs.saturating_sub(120))));
    }
    Some(token)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(60)).connect_timeout(Duration::from_secs(10)).build().unwrap_or_default()
}

fn basic(s: &EbaySettings) -> String {
    let raw = format!("{}:{}", s.client_id.trim(), s.client_secret.trim());
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(raw))
}

/// eBay's error answer as one readable line.
pub(crate) fn ebay_error(status: reqwest::StatusCode, body: &str) -> String {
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
        // what goes wrong while Layra is connected
        return match v.get("error").and_then(Value::as_str) {
            Some("invalid_client") => "eBay kennt diese Schlüssel nicht. App ID und Cert ID müssen aus demselben Satz kommen und zur Umgebung passen, für Live aus dem Production-Satz.".into(),
            Some("invalid_grant") if d.contains("grant code") => "eBay nimmt diesen Code nicht an. Er gilt nur einmal und nur 5 Minuten. Klicke noch einmal auf „Mit eBay verbinden“ und kopiere die neue Adresse.".into(),
            _ => format!("eBay: {d}"),
        };
    }
    format!("eBay antwortet mit {status}: {}", body.chars().take(300).collect::<String>())
}

pub(crate) async fn read(r: Result<reqwest::Response, reqwest::Error>) -> DbResult<(reqwest::StatusCode, Value)> {
    let r = r.map_err(|e| format!("eBay nicht erreichbar: {e}"))?;
    let status = r.status();
    let body = r.text().await.map_err(err)?;
    if !status.is_success() {
        if status == reqwest::StatusCode::UNAUTHORIZED {
            // withdrawn before its time: the next request gets a new one
            clear_token();
        }
        return Err(ebay_error(status, &body));
    }
    Ok((status, serde_json::from_str(&body).unwrap_or(Value::Null)))
}

/// eBay's answer about something of the account, None if there is no such thing (any more).
async fn known(r: Result<reqwest::Response, reqwest::Error>) -> DbResult<Option<Value>> {
    if r.as_ref().is_ok_and(|r| r.status() == reqwest::StatusCode::NOT_FOUND) {
        return Ok(None);
    }
    Ok(Some(read(r).await?.1))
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
    keep_token(&s, &v);
    db.write_ebay(&s)
}

pub fn disconnect(db: &Db) -> DbResult<()> {
    let mut s = db.ebay_settings();
    s.refresh_token.clear();
    s.refresh_expires.clear();
    db.write_ebay(&s)
}

pub(crate) async fn access_token(s: &EbaySettings) -> DbResult<String> {
    if !s.connected() {
        return Err("Layra ist nicht mit eBay verbunden (Einstellungen → eBay)".into());
    }
    if let Ok(t) = TOKEN.lock() {
        if let Some((for_this, tok, until)) = t.as_ref() {
            if *for_this == connection(s) && *until > Instant::now() {
                return Ok(tok.clone());
            }
        }
    }
    let http = client();
    let mut refused = String::new();
    for scopes in [SCOPES, SCOPES_2_16, OLD_SCOPES] {
        let r = http
            .post(format!("{}/identity/v1/oauth2/token", s.api()))
            .header("Authorization", basic(s))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(format!("grant_type=refresh_token&refresh_token={}&scope={}", enc(&s.refresh_token), enc(scopes)))
            .send()
            .await
            .map_err(|e| format!("eBay nicht erreichbar: {e}"))?;
        let status = r.status();
        let body = r.text().await.map_err(err)?;
        if status.is_success() {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            return keep_token(s, &v).ok_or_else(|| "eBay hat kein Access-Token geliefert".into());
        }
        refused = ebay_error(status, &body);
        if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS || body.contains("invalid_client") {
            return Err(refused);
        }
        if body.contains("invalid_grant") {
            break; // fewer rights would not help
        }
    }
    Err(format!("{refused} – verbinde Layra unter Einstellungen → eBay neu"))
}

/// Token for eBay's public data (categories). It needs only the keys of the app.
async fn app_token(s: &EbaySettings) -> DbResult<String> {
    if s.client_id.trim().is_empty() || s.client_secret.trim().is_empty() {
        return Err("Trage zuerst App ID und Cert ID ein (Einstellungen → eBay)".into());
    }
    let key = format!("{}|{}", s.api(), s.client_id.trim());
    if let Ok(t) = APP_TOKEN.lock() {
        if let Some((k, tok, until)) = t.as_ref() {
            if *k == key && *until > Instant::now() {
                return Ok(tok.clone());
            }
        }
    }
    let form = format!("grant_type=client_credentials&scope={}", enc("https://api.ebay.com/oauth/api_scope"));
    let (_, v) = read(
        client()
            .post(format!("{}/identity/v1/oauth2/token", s.api()))
            .header("Authorization", basic(s))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await,
    )
    .await?;
    let tok = v.get("access_token").and_then(Value::as_str).ok_or("eBay hat kein Access-Token geliefert")?.to_string();
    let exp = v.get("expires_in").and_then(Value::as_u64).unwrap_or(7200);
    if let Ok(mut c) = APP_TOKEN.lock() {
        *c = Some((key, tok.clone(), Instant::now() + Duration::from_secs(exp.saturating_sub(120))));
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
    /// For eBay's public data, also before a seller account is connected.
    pub(crate) async fn catalog(db: &Db) -> DbResult<Api> {
        let s = db.ebay_settings();
        let token = match app_token(&s).await {
            Err(_) if s.connected() => access_token(&s).await?,
            t => t?,
        };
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
        Ok(read(self.answer(reqwest::Method::GET, path, None).await).await?.1)
    }
    /// As [`Api::get`], None if eBay does not know it (any more).
    pub(crate) async fn find(&self, path: &str) -> DbResult<Option<Value>> {
        known(self.answer(reqwest::Method::GET, path, None).await).await
    }
    pub(crate) async fn send(&self, m: reqwest::Method, path: &str, body: &Value) -> DbResult<Value> {
        Ok(read(self.answer(m, path, Some(body)).await).await?.1)
    }
    /// As [`Api::send`], None if eBay does not know what should be changed (any more).
    pub(crate) async fn change(&self, m: reqwest::Method, path: &str, body: &Value) -> DbResult<Option<Value>> {
        known(self.answer(m, path, Some(body)).await).await
    }

    /// Sends a request. If eBay stumbles, it gets another chance as long as doing it twice does no harm.
    async fn answer(&self, m: reqwest::Method, path: &str, body: Option<&Value>) -> Result<reqwest::Response, reqwest::Error> {
        let request = || {
            let r = self.req(m.clone(), path);
            match body {
                Some(b) => r.json(b),
                None => r,
            }
            .send()
        };
        let first = request().await;
        let stumbled = match &first {
            Ok(r) => m != reqwest::Method::POST && (r.status().is_server_error() || r.status() == reqwest::StatusCode::TOO_MANY_REQUESTS),
            Err(e) => e.is_connect(),
        };
        if !stumbled {
            return first;
        }
        tokio::time::sleep(PAUSE).await;
        request().await
    }

    pub(crate) async fn ensure_location(&self) -> DbResult<()> {
        // it stays where it is
        static THERE: Mutex<String> = Mutex::new(String::new());
        let account = connection(&self.s);
        if THERE.lock().is_ok_and(|t| *t == account) && !cfg!(test) {
            return Ok(());
        }
        self.make_location().await?;
        if let Ok(mut t) = THERE.lock() {
            *t = account;
        }
        Ok(())
    }

    async fn make_location(&self) -> DbResult<()> {
        let path = format!("/sell/inventory/v1/location/{LOCATION_KEY}");
        if self.find(&path).await?.is_some() {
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

    /// Uploads a picture. eBay deletes it at `until` unless a listing uses it.
    pub(crate) async fn upload(&self, name: &str, content_type: &str, data: Vec<u8>) -> DbResult<Uploaded> {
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
        let url = v.get("imageUrl").and_then(Value::as_str).ok_or("eBay hat keine Bild-URL geliefert")?.to_string();
        let until = v
            .get("expirationDate")
            .and_then(Value::as_str)
            .and_then(crate::shop_articles::parse)
            .unwrap_or_else(|| chrono::Utc::now() + chrono::Duration::days(PICTURE_DAYS));
        Ok(Uploaded { url, until: crate::shop_articles::stamp(until) })
    }

    /// The address of a picture for a listing that is made right now.
    pub(crate) async fn upload_image(&self, name: &str, content_type: &str, data: Vec<u8>) -> DbResult<String> {
        Ok(self.upload(name, content_type, data).await?.url)
    }
}

/// How long eBay keeps a picture that is in no listing, if it does not say.
const PICTURE_DAYS: i64 = 5;

pub(crate) struct Uploaded {
    pub url: String,
    /// UTC, as [`crate::shop_articles::stamp`] writes it.
    pub until: String,
}

/// Whether eBay still has a picture that is in no listing, with some time to spare.
pub(crate) fn picture_there(url: &str, until: &str) -> bool {
    !url.is_empty() && crate::shop_articles::parse(until).is_some_and(|t| t > chrono::Utc::now() + chrono::Duration::days(1))
}

/// Shipping services tried for the sandbox test policy, first that eBay accepts wins.
const SANDBOX_SHIPPING: [&str; 4] = ["DE_DHLPaket", "DE_DHLPackchen", "DE_HermesPaket", "DE_SonstigeDomestic"];

/// Sandbox only: opts the connected test seller in to business policies and creates one
/// payment, return and fulfillment policy where none exists yet, then selects them in the
/// settings. New sandbox users have no policies, and eBay's sandbox pages for them don't work.
pub async fn sandbox_policies(db: &Db) -> DbResult<Value> {
    let api = Api::new(db).await?;
    if !api.s.sandbox {
        return Err("Nur in der Sandbox: lege die Richtlinien im echten eBay-Konto unter Geschäftsrichtlinien an".into());
    }
    let denied = |e: String| {
        if e.contains("403") || e.to_lowercase().contains("insufficient") || e.to_lowercase().contains("scope") {
            format!("{e} – trenne die eBay-Verbindung und verbinde neu, damit Layra Richtlinien anlegen darf")
        } else {
            e
        }
    };
    // Opting in twice is fine; eBay answers with an error we can ignore.
    let _ = api.send(reqwest::Method::POST, "/sell/account/v1/program/opt_in", &json!({ "programType": "SELLING_POLICY_MANAGEMENT" })).await;
    let mp = api.s.marketplace.clone();
    let cat = json!([{ "name": "ALL_EXCLUDING_MOTORS_VEHICLES" }]);
    let mut ids = json!({});
    let mut created = Vec::new();
    for kind in ["payment", "return", "fulfillment"] {
        let list = api.get(&format!("/sell/account/v1/{kind}_policy?marketplace_id={mp}")).await.map_err(denied)?;
        let key = format!("{kind}Policies");
        let id_key = format!("{kind}PolicyId");
        if let Some(id) = list.get(&key).and_then(Value::as_array).and_then(|a| a.first()).and_then(|p| p.get(&id_key)).and_then(Value::as_str) {
            ids[kind] = json!(id);
            continue;
        }
        let v = match kind {
            "payment" => api
                .send(reqwest::Method::POST, "/sell/account/v1/payment_policy", &json!({ "name": "Layra Test Zahlung", "marketplaceId": mp, "categoryTypes": cat }))
                .await
                .map_err(denied)?,
            "return" => api
                .send(
                    reqwest::Method::POST,
                    "/sell/account/v1/return_policy",
                    &json!({ "name": "Layra Test Rücknahme", "marketplaceId": mp, "categoryTypes": cat, "returnsAccepted": true,
                             "returnPeriod": { "value": 30, "unit": "DAY" }, "returnShippingCostPayer": "BUYER" }),
                )
                .await
                .map_err(denied)?,
            _ => {
                let mut last = String::new();
                let mut got = None;
                for code in SANDBOX_SHIPPING {
                    let body = json!({ "name": "Layra Test Versand", "marketplaceId": mp, "categoryTypes": cat, "handlingTime": { "value": 3, "unit": "DAY" },
                        "shippingOptions": [{ "optionType": "DOMESTIC", "costType": "FLAT_RATE",
                            "shippingServices": [{ "sortOrder": 1, "shippingServiceCode": code, "shippingCost": { "value": "4.99", "currency": "EUR" } }] }] });
                    match api.send(reqwest::Method::POST, "/sell/account/v1/fulfillment_policy", &body).await {
                        Ok(v) => {
                            got = Some(v);
                            break;
                        }
                        Err(e) => last = e,
                    }
                }
                got.ok_or_else(|| denied(last))?
            }
        };
        let id = v.get(&id_key).and_then(Value::as_str).ok_or("eBay hat keine Richtlinien-ID geliefert")?;
        ids[kind] = json!(id);
        created.push(kind);
    }
    let mut s = db.ebay_settings();
    s.payment_policy = ids["payment"].as_str().unwrap_or_default().to_string();
    s.return_policy = ids["return"].as_str().unwrap_or_default().to_string();
    s.fulfillment_policy = ids["fulfillment"].as_str().unwrap_or_default().to_string();
    db.write_ebay(&s)?;
    Ok(json!({ "created": created, "payment": s.payment_policy, "return": s.return_policy, "fulfillment": s.fulfillment_policy }))
}

pub(crate) fn html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn is_shipping(desc: &str) -> bool {
    crate::discounts::is_shipping(desc) || desc.trim_start().to_lowercase().starts_with("shipping")
}

/// Preview picture of an order file that is a 3D model (rendered off the async threads).
pub(crate) async fn model_preview(db: &Db, file_id: i64) -> Option<Vec<u8>> {
    let (f, data) = db.file(file_id).ok().flatten()?;
    crate::preview::render_async(f.name, data).await.ok()
}

pub(crate) fn is_image(name: &str, ct: &str) -> bool {
    let n = name.to_lowercase();
    ct.starts_with("image/") || [".jpg", ".jpeg", ".png", ".webp", ".gif", ".heic", ".avif"].iter().any(|e| n.ends_with(e))
}

/// Type of a picture by its content, `None` if it is no photo format. Name and type of an upload
/// can be anything, and an SVG "picture" may contain scripts.
pub(crate) fn picture_type(d: &[u8]) -> Option<&'static str> {
    let brand = if d.get(4..8) == Some(b"ftyp") { d.get(8..12).unwrap_or(b"") } else { b"" };
    Some(match brand {
        b"avif" | b"avis" => "image/avif",
        b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"mif1" | b"msf1" => "image/heic",
        _ if d.starts_with(b"\xff\xd8\xff") => "image/jpeg",
        _ if d.starts_with(b"\x89PNG\r\n\x1a\n") => "image/png",
        _ if d.starts_with(b"RIFF") && d.get(8..12) == Some(b"WEBP") => "image/webp",
        _ if d.starts_with(b"GIF8") => "image/gif",
        _ if d.starts_with(b"II*\0") || d.starts_with(b"MM\0*") => "image/tiff",
        _ if d.starts_with(b"BM") => "image/bmp",
        _ => return None,
    })
}

/// Name of the customer for the public listing: first name and first letter of the last name, or
/// the number of the order if it does not look like a name (anyone can send a request).
fn public_name(o: &Order) -> String {
    let words: Vec<&str> = crate::mail::plain_name(&o.customer_name).unwrap_or("").split_whitespace().collect();
    match words[..] {
        [] => format!("Auftrag {}", crate::orders::order_number(o.id)),
        [name] => name.to_string(),
        [first, .., last] => format!("{first} {}.", last.chars().next().unwrap_or_default()),
    }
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
    let customer = public_name(o);
    let mut title = s
        .title
        .replace("{kunde}", &customer)
        .replace("{titel}", what)
        .replace("{nr}", &crate::orders::order_number(o.id));
    if title.trim().is_empty() {
        title = format!("Reserviert für {customer}: {what}");
    }
    let title: String = title.chars().take(80).collect();
    let c = db.company();
    let mut d = format!(
        "<p><b>Individuelles Angebot {} für {}.</b> Bitte nur kaufen, wenn es mit uns so abgesprochen ist.</p><ul>",
        crate::orders::order_number(o.id),
        html(customer.trim_end_matches('.'))
    );
    for i in &items {
        let mut lines = i.description.lines();
        let head = lines.next().unwrap_or("");
        // everybody can read the listing, the code is not for them
        let head = &match head.strip_prefix("Rabattcode ") {
            Some(code) => format!("Rabatt{}", code.find(' ').map_or("", |at| &code[at..])),
            None => head.to_string(),
        };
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

/// Who made the article, for the offer: whoever prints it is its manufacturer. None while the
/// address is not complete, eBay would reject the offer.
pub(crate) fn regulatory(db: &Db, s: &EbaySettings) -> Option<Value> {
    if !s.manufacturer {
        return None;
    }
    let c = db.company();
    let cut = |t: &str, max: usize| t.trim().chars().take(max).collect::<String>();
    let name = c.maker();
    // "66440 Blieskastel"
    let (zip, city) = c.zip_city.trim().split_once(' ').filter(|(zip, _)| zip.chars().any(|c| c.is_ascii_digit()))?;
    if name.is_empty() || c.street.trim().is_empty() || !c.email.contains('@') {
        return None;
    }
    Some(json!({ "manufacturer": {
        "companyName": cut(&name, 100),
        "addressLine1": cut(&c.street, 180),
        "postalCode": cut(zip, 9),
        "city": cut(city, 64),
        "country": s.country.trim().to_uppercase(),
        "email": cut(&c.email, 180),
    } }))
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

/// Listings of orders are changed one after the other, else a second click makes a second listing.
pub(crate) static LISTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Lists the order on eBay (or returns the active listing).
pub async fn create_listing(db: &Db, order_id: i64) -> DbResult<Listing> {
    let _one = LISTING.lock().await;
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    if o.status == "storniert" {
        return Err("Der Auftrag ist storniert".into());
    }
    let s = db.ebay_settings();
    let (title, description, price) = texts(&s, db, &o)?;
    if let Some(l) = db.ebay_listing(order_id) {
        if l.status == "verkauft" || ((l.price - price).abs() < 0.005 && crate::quotes::lasts(&l, chrono::Utc::now())) {
            return Ok(l);
        }
        if l.status == "aktiv" {
            // the price changed since, or its month is nearly over: end the old listing and list again
            end(db, order_id).await?;
        }
    }
    let has_method = db.order_shipping(order_id).and_then(|id| db.shipping_method(id).ok().flatten()).is_some();
    let missing: Vec<_> = s.missing().into_iter().filter(|m| !(has_method && *m == NO_SHIPPING_POLICY)).collect();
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

/// The product of an inventory item. eBay takes at most 4000 characters as its description. A longer
/// text is left out here, buyers see the one of the offer.
pub fn item_product(title: &str, description: &str, aspects: Value, images: &[String], ean: &Option<Value>) -> Value {
    let mut p = json!({ "title": title, "aspects": aspects, "imageUrls": images });
    if description.chars().count() <= 4000 {
        p["description"] = json!(description);
    }
    if let Some(ean) = ean {
        p["ean"] = ean.clone();
    }
    p
}

async fn publish(db: &Db, s: &EbaySettings, o: &Order, l: &mut Listing, title: &str, description: &str, old: Option<&Listing>) -> DbResult<()> {
    let fulfillment = crate::shipping::policy_for_order(db, o.id).await?;
    let api = Api::new(db).await?;
    // a failed earlier attempt may have left an unpublished offer behind
    if let Some(old) = old.filter(|x| !x.offer_id.is_empty() && x.listing_id.is_empty()) {
        let _ = api.req(reqwest::Method::DELETE, &format!("/sell/inventory/v1/offer/{}", old.offer_id)).send().await;
    }
    api.ensure_location().await?;

    let mut images = Vec::new();
    for f in db.files(o.id)?.iter().filter(|f| is_image(&f.name, &f.content_type)).take(12) {
        if let Some((f, data)) = db.file(f.id)? {
            if let Some(ct) = picture_type(&data) {
                images.push(api.upload_image(&f.name, ct, data).await?);
            }
        }
    }
    // after the photos a preview of every 3D model of the order (STL, 3MF …), without any the logo
    // (of a file with a copy in the chosen colors only the copy)
    let files = db.files(o.id)?;
    let has_copy = |name: &str| files.iter().any(|c| c.name == crate::recolor::copy_name(name));
    for f in files.iter().filter(|f| crate::preview::is_model(&f.name) && !has_copy(&f.name)) {
        if images.len() >= 12 {
            break;
        }
        if let Some(png) = model_preview(db, f.id).await {
            images.push(api.upload_image("vorschau.png", "image/png", png).await?);
        }
    }
    if images.is_empty() {
        let logo = db.logo().ok_or("eBay braucht mindestens ein Bild: lade ein Foto oder ein 3D-Modell beim Auftrag hoch oder hinterlege ein Logo unter Firma & Rechnung")?;
        images.push(api.upload_image("logo.png", "image/png", logo).await?);
    }

    // what the category asks for, without it eBay checks alone
    let wanted = crate::taxonomy::specifics(db, &s.category_id).await.unwrap_or_default();
    let mut aspects = aspects_from(&s.aspects);
    let mut facts = crate::taxonomy::Facts { text: o.title.clone(), country: s.country.clone(), ..Default::default() };
    for i in db.items(o.id)? {
        facts.text += &format!("\n{}", i.description);
        facts.filaments.extend(db.item_calc(i.id)?.map(|c| c.filaments).unwrap_or_default());
    }
    crate::taxonomy::complete(&wanted, &mut aspects, &facts, &[]);
    let missing = crate::taxonomy::missing(&wanted, &aspects, &[]);
    let ean = crate::taxonomy::take_ean(&mut aspects);
    // without the logo: eBay deletes pictures that are only in the description after a month
    let description = &crate::description::framed(&Default::default(), description);
    let product = item_product(title, description, aspects, &images, &ean);
    api.send(
        reqwest::Method::PUT,
        &format!("/sell/inventory/v1/inventory_item/{}", l.sku),
        &json!({
            "availability": { "shipToLocationAvailability": { "quantity": 1 } },
            "condition": "NEW",
            "product": product,
        }),
    )
    .await?;
    let mut offer = json!({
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
            "fulfillmentPolicyId": fulfillment,
        },
        "merchantLocationKey": LOCATION_KEY,
        "pricingSummary": { "price": { "value": format!("{:.2}", l.price), "currency": "EUR" } },
    });
    if let Some(r) = regulatory(db, s) {
        offer["regulatory"] = r;
    }
    let v = api.send(reqwest::Method::POST, "/sell/inventory/v1/offer", &offer).await?;
    l.offer_id = v.get("offerId").and_then(Value::as_str).ok_or("eBay hat keine Angebots-ID geliefert")?.to_string();
    // should Layra stop right now, the next try removes this offer
    db.save_listing(&Listing { error: "Layra wurde dabei unterbrochen, schick es noch einmal".into(), ..l.clone() })?;
    let v = api
        .send(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/publish", l.offer_id), &json!({}))
        .await
        .map_err(|e| if missing.is_empty() { e } else { format!("{e}. In deiner eBay-Kategorie sind Pflicht und fehlen noch: {} (Einstellungen → eBay → Artikelmerkmale)", missing.join(", ")) })?;
    l.listing_id = v.get("listingId").and_then(Value::as_str).ok_or("eBay hat keine Artikelnummer geliefert")?.to_string();
    l.url = s.item_url(&l.listing_id);
    l.status = "aktiv".into();
    l.error.clear();
    tracing::info!("eBay: Auftrag {} eingestellt als {} ({:.2} €)", crate::orders::order_number(o.id), l.listing_id, l.price);
    Ok(())
}

/// Ends the listing on eBay (the offer is withdrawn).
pub async fn end_listing(db: &Db, order_id: i64) -> DbResult<Listing> {
    let _one = LISTING.lock().await;
    end(db, order_id).await
}

/// Ends this listing, unless the order has got a new one in the meantime.
pub async fn end_old(db: &Db, old: &Listing) -> DbResult<()> {
    let _one = LISTING.lock().await;
    if db.ebay_listing(old.order_id).is_some_and(|l| l.status == "aktiv" && l.offer_id == old.offer_id) {
        end(db, old.order_id).await?;
    }
    Ok(())
}

async fn end(db: &Db, order_id: i64) -> DbResult<Listing> {
    let mut l = db.ebay_listing(order_id).ok_or("Der Auftrag hat kein eBay-Angebot")?;
    if l.status == "aktiv" && !l.offer_id.is_empty() {
        let api = Api::new(db).await?;
        api.change(reqwest::Method::POST, &format!("/sell/inventory/v1/offer/{}/withdraw", l.offer_id), &json!({})).await?;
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
    let _one = LISTING.lock().await;
    let Some(mut l) = db.ebay_listing(order_id) else { return Ok(None) };
    if l.status != "aktiv" || l.offer_id.is_empty() {
        return Ok(Some(l));
    }
    let offer = Api::new(db).await?.find(&format!("/sell/inventory/v1/offer/{}", l.offer_id)).await?;
    let v = offer.unwrap_or_else(|| json!({ "status": "UNPUBLISHED" }));
    let sold = v.pointer("/listing/soldQuantity").and_then(Value::as_i64).unwrap_or(0);
    let status = v.pointer("/listing/listingStatus").and_then(Value::as_str).unwrap_or("");
    if sold > 0 {
        l.status = "verkauft".into();
        if let Some(o) = db.order(order_id)? {
            if o.status == "anfrage" || o.status == "angebot" {
                db.set_order_status(order_id, "offen")?;
            }
        }
        tracing::info!("eBay: Angebot zu Auftrag {} wurde gekauft", crate::orders::order_number(order_id));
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
    fn long_texts_are_only_in_the_offer() {
        let product = |text: &str, ean| item_product("Hase", text, json!({ "Farbe": ["Rot"] }), &["https://i/1".into()], &ean);
        assert_eq!(product("<p>Text</p>", None), json!({ "title": "Hase", "description": "<p>Text</p>", "aspects": { "Farbe": ["Rot"] }, "imageUrls": ["https://i/1"] }));
        assert!(product(&"ä".repeat(4000), None)["description"].is_string());
        let long = product(&"ä".repeat(4001), Some(json!(["Nicht zutreffend"])));
        assert_eq!((long.get("description"), &long["ean"]), (None, &json!(["Nicht zutreffend"])));
    }

    #[test]
    fn picture_types_and_odd_urls() {
        assert_eq!(picture_type(b"\x89PNG\r\n\x1a\nx"), Some("image/png"));
        assert_eq!(picture_type(b"RIFF1234WEBPVP8 "), Some("image/webp"));
        assert_eq!(picture_type(b"\0\0\0\x20ftypheic"), Some("image/heic"));
        for d in [&b"<svg xmlns='http://www.w3.org/2000/svg'/>"[..], b"<html>", b"", b"\0\0\0\x20ftyp"] {
            assert_eq!(picture_type(d), None);
        }
        assert_eq!(url_decode("a%20b%zz%a€%"), "a b%zz%a€%");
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
        // the listing is public: no full names, and no text that a stranger put into the name field
        let public = |name: &str| public_name(&Order { customer_name: name.into(), ..db.order(id).unwrap().unwrap() });
        assert_eq!(public("Max Peter Mustermann"), "Max M.");
        assert_eq!(public("Gratis auf boese.example"), format!("Auftrag {}", crate::orders::order_number(id)));
        assert!(desc.contains("2 × 3D-Druck: Halter") && !desc.contains("DHL"));
        // nor the discount code, and one full stop after "Max M."
        db.add_item(id, &ItemInput { description: "Rabattcode GEHEIM10 (10 %)".into(), quantity: Some(1.0), unit_price: -1.5, ..Default::default() }).unwrap();
        let (_, desc, price) = texts(&s, &db, &Order { customer_name: "Max Mustermann".into(), ..db.order(id).unwrap().unwrap() }).unwrap();
        assert!(desc.contains(" für Max M.</b>") && desc.contains("<li>Rabatt (10 %)</li>"), "{desc}");
        assert_eq!(price, 13.5);
        assert_eq!(aspects_from("Marke: Markenlos\nFarbe: Rot | Blau\nkaputt")["Farbe"], json!(["Rot", "Blau"]));
    }

    #[test]
    fn offers_name_the_manufacturer() {
        let db = Db::open_memory();
        let s = EbaySettings::default();
        assert_eq!(regulatory(&db, &s), None, "no address yet, eBay would reject it");
        let mut c = db.company();
        (c.name, c.owner, c.street) = ("PrintLab".into(), "Kim Muster".into(), "Hauptstr. 1".into());
        (c.zip_city, c.email) = ("66440 Bad Ort".into(), "post@x.de".into());
        db.save_company(&c).unwrap();
        assert_eq!(
            regulatory(&db, &s).unwrap()["manufacturer"],
            json!({ "companyName": "PrintLab, Kim Muster", "addressLine1": "Hauptstr. 1", "postalCode": "66440", "city": "Bad Ort", "country": "DE", "email": "post@x.de" })
        );
        assert_eq!(regulatory(&db, &EbaySettings { manufacturer: false, ..s }), None);
    }

    /// The seller's token is made anew for another connection and after eBay refused it. Fewer rights
    /// are only tried when the connection lacks some.
    #[tokio::test]
    async fn tokens_belong_to_their_connection() {
        use axum::http::{HeaderMap, StatusCode, Uri};
        use std::sync::{Arc, Mutex};
        #[derive(Default)]
        struct State {
            asked: Vec<String>,
            answer: Option<(u16, &'static str)>,
            refuse: String,
        }
        let state: Arc<Mutex<State>> = Arc::default();
        let on_ebay = state.clone();
        let app = axum::Router::new().fallback(move |u: Uri, h: HeaderMap, body: String| {
            let mut s = on_ebay.lock().unwrap();
            let bearer = h.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().replace("Bearer ", "");
            let (status, v) = if u.path().ends_with("/token") {
                let refresh = body.split("refresh_token=").last().unwrap_or_default().split('&').next().unwrap_or_default().to_string();
                s.asked.push(refresh.clone());
                let old = !body.contains("sell.marketing") && !body.contains("sell.account%20");
                match s.answer {
                    Some((code, text)) if !(text.contains("invalid_scope") && old) => (code, text.to_string()),
                    _ => (200, json!({ "access_token": format!("{refresh}-{}", s.asked.len()), "expires_in": 7200 }).to_string()),
                }
            } else if bearer == s.refuse {
                (401, json!({ "errors": [{ "errorId": 1001, "message": "Invalid access token" }] }).to_string())
            } else {
                (200, json!({ "token": bearer }).to_string())
            };
            async move { (StatusCode::from_u16(status).unwrap(), v) }
        });
        let _guard = TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        clear_token_for_tests();
        let a = EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "A".into(), ..Default::default() };
        let b = EbaySettings { refresh_token: "B".into(), ..a.clone() };
        let asked = || std::mem::take(&mut state.lock().unwrap().asked);
        assert_eq!((access_token(&a).await.unwrap(), access_token(&a).await.unwrap(), asked().len()), ("A-1".into(), "A-1".into(), 1));
        assert_eq!((access_token(&b).await.unwrap(), asked()), ("B-1".into(), vec!["B".to_string()]));

        // refused: the next request asks for a new one
        let db = Db::open_memory();
        db.write_ebay(&b).unwrap();
        state.lock().unwrap().refuse = "B-1".into();
        assert!(Api::new(&db).await.unwrap().get("/x").await.unwrap_err().contains("Invalid access token"));
        state.lock().unwrap().refuse.clear();
        assert_eq!(Api::new(&db).await.unwrap().get("/x").await.unwrap()["token"], "B-1");
        assert_eq!(asked().len(), 1);

        let refused = |code, text| {
            clear_token_for_tests();
            state.lock().unwrap().answer = Some((code, text));
        };
        refused(503, "");
        let e = access_token(&a).await.unwrap_err();
        assert!(!e.contains("neu"), "nothing the owner could do: {e}");
        assert_eq!(asked().len(), 1);
        refused(400, r#"{"error":"invalid_grant","error_description":"the provided authorization refresh token is invalid"}"#);
        let e = access_token(&a).await.unwrap_err();
        assert!(e.contains("verbinde Layra"), "{e}");
        assert_eq!(asked().len(), 1);
        refused(400, r#"{"error":"invalid_scope","error_description":"The requested scope is invalid"}"#);
        assert!(access_token(&a).await.is_ok());
        assert_eq!(asked().len(), 3, "a connection from before 2.16.2");
        refused(401, r#"{"error":"invalid_client","error_description":"client authentication failed"}"#);
        let e = access_token(&a).await.unwrap_err();
        assert!(e.contains("Production-Satz") && !e.contains("verbinde"), "{e}");
        refused(400, r#"{"error":"invalid_grant","error_description":"the provided authorization grant code is invalid or was issued to another client"}"#);
        assert!(connect(&db, "old").await.unwrap_err().contains("nur 5 Minuten"));
        state.lock().unwrap().answer = None;
        std::env::remove_var("LAYRA_EBAY_API");
    }

    /// Sandbox helper against a mock eBay: falls back to the old scopes, opts in, keeps an
    /// existing return policy, creates the others and tries the next shipping service on error.
    #[tokio::test]
    async fn sandbox_policies_with_mock_ebay() {
        use axum::{extract::Path, routing::{get, post}, Router};
        let app = Router::new()
            .route("/identity/v1/oauth2/token", post(|body: String| async move {
                if body.contains("sell.account%20") || body.contains("sell.account+") {
                    (axum::http::StatusCode::BAD_REQUEST, axum::Json(json!({ "error": "invalid_scope" })))
                } else {
                    (axum::http::StatusCode::OK, axum::Json(json!({ "access_token": "tok", "expires_in": 7200 })))
                }
            }))
            .route("/sell/account/v1/program/opt_in", post(|| async { axum::Json(json!({})) }))
            .route("/sell/account/v1/{kind}", get(|Path(kind): Path<String>| async move {
                axum::Json(if kind == "return_policy" { json!({ "returnPolicies": [{ "returnPolicyId": "R1", "name": "alt" }] }) } else { json!({}) })
            }).post(|Path(kind): Path<String>, body: String| async move {
                if kind == "fulfillment_policy" && body.contains("DE_DHLPaket") {
                    return (axum::http::StatusCode::BAD_REQUEST, axum::Json(json!({ "errors": [{ "message": "invalid shipping service" }] })));
                }
                let id = if kind == "payment_policy" { json!({ "paymentPolicyId": "P1" }) } else { json!({ "fulfillmentPolicyId": "F1" }) };
                (axum::http::StatusCode::CREATED, axum::Json(id))
            }));
        let _guard = TEST_LOCK.lock().await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        std::env::set_var("LAYRA_EBAY_API", &url);
        clear_token();

        let db = Db::open_memory();
        let s = EbaySettings { sandbox: true, client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(), ..Default::default() };
        db.write_ebay(&s).unwrap();
        let r = sandbox_policies(&db).await.unwrap();
        assert_eq!(r["created"], json!(["payment", "fulfillment"]));
        let st = db.ebay_settings();
        assert_eq!((st.payment_policy.as_str(), st.return_policy.as_str(), st.fulfillment_policy.as_str()), ("P1", "R1", "F1"));

        db.write_ebay(&EbaySettings { sandbox: false, ..st }).unwrap();
        assert!(sandbox_policies(&db).await.unwrap_err().contains("Nur in der Sandbox"));
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
