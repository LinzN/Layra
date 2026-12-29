//! Etsy (Open API v3): connection to the seller's Etsy shop.
//!
//! Layra signs in with OAuth 2.0 (authorization code with PKCE). The access token lives one
//! hour, the refresh token 90 days; every refresh brings a new refresh token, so a Layra that
//! polls orders every 10 minutes stays connected. Every request also carries the app's API
//! key as `x-api-key: keystring:shared_secret`.
//!
//! Etsy only redirects to the https callback URLs registered for the app. If Layra itself is
//! reachable there (…/etsy/callback), the connection finishes by itself; otherwise the user
//! pastes the address Etsy redirected to, like with eBay.

use crate::db::{Db, DbResult};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

const SCOPES: &str = "listings_r listings_w listings_d shops_r transactions_r transactions_w";

/// Etsy fees for sellers in Germany (as of 2026): 6.5 % transaction fee on the total incl.
/// shipping, payment processing 4 % + 0.30 €, 0.20 USD (≈ 0.18 €) listing fee for every sold
/// piece (the listing renews itself), and VAT on the Etsy fees (not on payment processing)
/// when no VAT ID is stored at Etsy.
pub const FEES: EtsyFees = EtsyFees { transaction: 6.5, payment_percent: 4.0, payment_fixed: 0.30, listing: 0.18, regulatory: 0.0, vat: 19.0 };

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct EtsyFees {
    pub transaction: f64,
    pub payment_percent: f64,
    pub payment_fixed: f64,
    pub listing: f64,
    pub regulatory: f64,
    pub vat: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EtsySettings {
    /// API key (keystring) of the Etsy app.
    pub keystring: String,
    /// Shared secret of the app. Never sent to the browser.
    pub shared_secret: String,
    /// Callback URL registered for the app (https, exactly as at Etsy).
    pub redirect_uri: String,
    /// Never sent to the browser.
    pub refresh_token: String,
    pub refresh_expires: String,
    pub user_id: String,
    pub shop_id: String,
    pub shop_name: String,
    /// PKCE verifier and state of a running sign-in. Never sent to the browser.
    pub pending_verifier: String,
    pub pending_state: String,
    /// Default category (seller taxonomy id).
    pub taxonomy_id: String,
    pub taxonomy_name: String,
    pub shipping_profile_id: String,
    pub return_policy_id: String,
    /// Processing profile (Bearbeitungszeit).
    pub readiness_state_id: String,
    /// "i_did", "collective" or "someone_else".
    pub who_made: String,
    /// "made_to_order" or a period such as "2020_2026".
    pub when_made: String,
    /// Tags for every article, comma separated.
    pub tags: String,
    /// Write an invoice for every Etsy order.
    pub auto_invoice: bool,
    /// Mail this invoice to the buyer once the order is paid.
    pub mail_invoice: bool,
    pub fee_transaction: f64,
    pub fee_payment_percent: f64,
    pub fee_payment_fixed: f64,
    /// Listing fee per sold piece (€).
    pub fee_listing: f64,
    /// Regulatory operating fee (%), 0 where Etsy charges none.
    pub fee_regulatory: f64,
    /// VAT Etsy adds to its fees (%).
    pub fee_vat: f64,
}

impl Default for EtsySettings {
    fn default() -> Self {
        Self {
            keystring: String::new(),
            shared_secret: String::new(),
            redirect_uri: String::new(),
            refresh_token: String::new(),
            refresh_expires: String::new(),
            user_id: String::new(),
            shop_id: String::new(),
            shop_name: String::new(),
            pending_verifier: String::new(),
            pending_state: String::new(),
            taxonomy_id: String::new(),
            taxonomy_name: String::new(),
            shipping_profile_id: String::new(),
            return_policy_id: String::new(),
            readiness_state_id: String::new(),
            who_made: "i_did".into(),
            when_made: "made_to_order".into(),
            tags: "3D Druck".into(),
            auto_invoice: true,
            mail_invoice: true,
            fee_transaction: FEES.transaction,
            fee_payment_percent: FEES.payment_percent,
            fee_payment_fixed: FEES.payment_fixed,
            fee_listing: FEES.listing,
            fee_regulatory: FEES.regulatory,
            fee_vat: FEES.vat,
        }
    }
}

impl EtsySettings {
    pub fn has_keys(&self) -> bool {
        !self.keystring.trim().is_empty() && !self.shared_secret.trim().is_empty() && !self.redirect_uri.trim().is_empty()
    }
    pub fn connected(&self) -> bool {
        self.has_keys() && !self.refresh_token.is_empty() && !self.shop_id.is_empty()
    }
    /// What is still missing before an article can go to Etsy.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if !self.connected() {
            m.push("Verbindung mit Etsy");
        }
        if self.taxonomy_id.trim().is_empty() {
            m.push("Kategorie");
        }
        if self.shipping_profile_id.is_empty() {
            m.push("Versandprofil");
        }
        if self.readiness_state_id.is_empty() {
            m.push("Bearbeitungsprofil");
        }
        m
    }
    /// Estimated Etsy fees of an order of this total (incl. shipping) with this many pieces.
    /// Etsy reports no fees per order, so Layra always estimates them.
    pub fn estimate_fee(&self, total: f64, pieces: i64) -> f64 {
        if !total.is_finite() || total <= 0.0 {
            return 0.0;
        }
        let etsy = total * (self.fee_transaction + self.fee_regulatory) / 100.0 + self.fee_listing * pieces.max(1) as f64;
        let payment = total * self.fee_payment_percent / 100.0 + self.fee_payment_fixed;
        crate::orders::round2(etsy * (1.0 + self.fee_vat / 100.0) + payment)
    }
    /// The fee settings for the calculator: one piece per sale, as in `estimate_fee`.
    pub fn channel_fees(&self) -> crate::calc::ChannelFees {
        let vat = 1.0 + self.fee_vat / 100.0;
        let fixed = self.fee_listing * vat + self.fee_payment_fixed;
        crate::calc::ChannelFees {
            rate: (self.fee_transaction + self.fee_regulatory) / 100.0 * vat + self.fee_payment_percent / 100.0,
            fixed,
            fixed_high: fixed,
            limit: f64::INFINITY,
        }
    }
    /// For the browser: without secrets.
    pub fn public(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        for k in ["shared_secret", "refresh_token", "pending_verifier", "pending_state"] {
            v[k] = json!("");
        }
        v["has_secret"] = json!(!self.shared_secret.is_empty());
        v["connected"] = json!(self.connected());
        v["missing"] = json!(self.missing());
        v
    }
    fn api(&self) -> String {
        if let Ok(u) = std::env::var("LAYRA_ETSY_API") {
            return u.trim_end_matches('/').to_string();
        }
        "https://api.etsy.com".into()
    }
    fn api_key(&self) -> String {
        format!("{}:{}", self.keystring.trim(), self.shared_secret.trim())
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

/// Percent-encoding for a query value.
pub fn query_enc(s: &str) -> String {
    enc(s)
}

fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn random(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("system random generator");
    b64url(&b)
}

/// PKCE: the challenge for a verifier (S256).
pub fn challenge(verifier: &str) -> String {
    b64url(&sha2::Sha256::digest(verifier.as_bytes()))
}

/// Code and state from what the user pastes (the whole callback address or just the code).
pub fn extract_code(input: &str) -> Option<(String, Option<String>)> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let query = s.split_once('?').map(|x| x.1).or(if s.contains("code=") { Some(s) } else { None });
    if let Some(q) = query {
        let get = |k: &str| q.split(['&', '#']).find_map(|kv| kv.strip_prefix(k)).map(crate::ebay::url_decode).filter(|v| !v.is_empty());
        return get("code=").map(|c| (c, get("state=")));
    }
    Some((s.to_string(), None))
}

impl Db {
    pub fn etsy_settings(&self) -> EtsySettings {
        self.setting_json("etsy").unwrap_or_default()
    }

    /// Saves the settings from the browser: empty secrets keep the stored ones; another app key
    /// drops the connection.
    pub fn save_etsy_settings(&self, mut s: EtsySettings) -> DbResult<()> {
        let old = self.etsy_settings();
        if s.shared_secret.trim().is_empty() {
            s.shared_secret = old.shared_secret.clone();
        }
        s.keystring = s.keystring.trim().to_string();
        s.shared_secret = s.shared_secret.trim().to_string();
        s.redirect_uri = s.redirect_uri.trim().to_string();
        if !s.redirect_uri.is_empty() && !s.redirect_uri.starts_with("https://") {
            return Err("Etsy verlangt eine Callback-URL mit https://".into());
        }
        s.pending_verifier = old.pending_verifier.clone();
        s.pending_state = old.pending_state.clone();
        if s.keystring == old.keystring && s.shared_secret == old.shared_secret {
            s.refresh_token = old.refresh_token.clone();
            s.refresh_expires = old.refresh_expires.clone();
            s.user_id = old.user_id.clone();
            s.shop_id = old.shop_id.clone();
            s.shop_name = old.shop_name.clone();
        } else {
            s.refresh_token.clear();
            s.refresh_expires.clear();
            s.user_id.clear();
            s.shop_id.clear();
            s.shop_name.clear();
            clear_token();
        }
        if !["i_did", "collective", "someone_else"].contains(&s.who_made.as_str()) {
            s.who_made = "i_did".into();
        }
        if s.when_made.trim().is_empty() {
            s.when_made = "made_to_order".into();
        }
        for v in [&mut s.fee_transaction, &mut s.fee_payment_percent, &mut s.fee_payment_fixed, &mut s.fee_listing, &mut s.fee_regulatory, &mut s.fee_vat] {
            if !v.is_finite() || *v < 0.0 {
                *v = 0.0;
            }
        }
        self.write_etsy(&s)
    }

    pub(crate) fn write_etsy(&self, s: &EtsySettings) -> DbResult<()> {
        self.set_setting("etsy", &serde_json::to_string(s).map_err(err)?)
    }
}

// ---------- OAuth ----------

static TOKEN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Tests that point Layra at a mock Etsy (env LAYRA_ETSY_API) run one at a time.
#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn clear_token() {
    if let Ok(mut t) = TOKEN.lock() {
        *t = None;
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(60)).connect_timeout(Duration::from_secs(10)).build().unwrap_or_default()
}

/// Etsy's error answer as one readable line.
fn etsy_error(status: reqwest::StatusCode, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let msg = v
        .get("error_description")
        .or(v.get("error"))
        .or(v.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| body.chars().take(300).collect());
    if msg.trim().is_empty() {
        format!("Etsy antwortet mit {status}")
    } else {
        format!("Etsy: {msg} ({})", status.as_u16())
    }
}

async fn read(r: Result<reqwest::Response, reqwest::Error>) -> DbResult<Value> {
    let r = r.map_err(|e| format!("Etsy nicht erreichbar: {e}"))?;
    let status = r.status();
    let body = r.text().await.map_err(err)?;
    if !status.is_success() {
        return Err(etsy_error(status, &body));
    }
    Ok(serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// Starts a sign-in: stores verifier and state, returns the address of Etsy's consent page.
pub fn consent_url(db: &Db) -> DbResult<String> {
    let mut s = db.etsy_settings();
    if !s.has_keys() {
        return Err("Trage zuerst API-Key (Keystring), Shared Secret und Callback-URL ein und speichere".into());
    }
    s.pending_verifier = random(48);
    s.pending_state = random(16);
    db.write_etsy(&s)?;
    Ok(format!(
        "https://www.etsy.com/oauth/connect?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        enc(&s.keystring),
        enc(&s.redirect_uri),
        enc(SCOPES),
        enc(&s.pending_state),
        enc(&challenge(&s.pending_verifier))
    ))
}

fn store_tokens(s: &mut EtsySettings, v: &Value) -> DbResult<String> {
    let access = v.get("access_token").and_then(Value::as_str).ok_or("Etsy hat kein Access-Token geliefert")?.to_string();
    if let Some(r) = v.get("refresh_token").and_then(Value::as_str) {
        s.refresh_token = r.to_string();
        s.refresh_expires = (chrono::Utc::now() + chrono::Duration::days(90)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    }
    if let Some((uid, _)) = access.split_once('.') {
        s.user_id = uid.to_string();
    }
    let exp = v.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);
    if let Ok(mut c) = TOKEN.lock() {
        *c = Some((access.clone(), Instant::now() + Duration::from_secs(exp.saturating_sub(120))));
    }
    Ok(access)
}

/// Exchanges the authorization code, stores the refresh token and looks up the shop.
pub async fn connect(db: &Db, code: &str, state: Option<&str>) -> DbResult<()> {
    let mut s = db.etsy_settings();
    if !s.has_keys() {
        return Err("API-Key, Shared Secret und Callback-URL fehlen".into());
    }
    if s.pending_verifier.is_empty() {
        return Err("Starte die Verbindung noch einmal mit „Mit Etsy verbinden“".into());
    }
    if let Some(st) = state {
        if st != s.pending_state {
            return Err("Der Code gehört zu einer älteren Anmeldung – starte „Mit Etsy verbinden“ noch einmal".into());
        }
    }
    let form = format!(
        "grant_type=authorization_code&client_id={}&redirect_uri={}&code={}&code_verifier={}",
        enc(&s.keystring),
        enc(&s.redirect_uri),
        enc(code),
        enc(&s.pending_verifier)
    );
    let v = read(
        client()
            .post(format!("{}/v3/public/oauth/token", s.api()))
            .header("x-api-key", s.api_key())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await,
    )
    .await?;
    let token = store_tokens(&mut s, &v)?;
    s.pending_verifier.clear();
    s.pending_state.clear();
    // the shop of the user
    let me = read(client().get(format!("{}/v3/application/users/me", s.api())).header("x-api-key", s.api_key()).bearer_auth(&token).send().await).await?;
    let shop_id = me.get("shop_id").map(|x| x.as_i64().map(|n| n.to_string()).unwrap_or_else(|| x.as_str().unwrap_or("").to_string())).unwrap_or_default();
    if shop_id.is_empty() || shop_id == "0" {
        db.write_etsy(&s)?;
        return Err("Das Etsy-Konto hat noch keinen Shop. Eröffne zuerst einen Shop bei Etsy.".into());
    }
    s.shop_id = shop_id;
    if let Ok(shop) = read(client().get(format!("{}/v3/application/shops/{}", s.api(), s.shop_id)).header("x-api-key", s.api_key()).send().await).await {
        s.shop_name = shop.get("shop_name").and_then(Value::as_str).unwrap_or("").to_string();
    }
    tracing::info!("Etsy: verbunden mit Shop {} ({})", s.shop_name, s.shop_id);
    db.write_etsy(&s)
}

pub fn disconnect(db: &Db) -> DbResult<()> {
    let mut s = db.etsy_settings();
    s.refresh_token.clear();
    s.refresh_expires.clear();
    s.shop_id.clear();
    s.shop_name.clear();
    clear_token();
    db.write_etsy(&s)
}

/// A valid access token; refreshes (and stores the new refresh token) when needed.
pub(crate) async fn access_token(db: &Db) -> DbResult<String> {
    let mut s = db.etsy_settings();
    if !s.connected() {
        return Err("Layra ist nicht mit Etsy verbunden (Einstellungen → Etsy)".into());
    }
    if let Ok(t) = TOKEN.lock() {
        if let Some((tok, until)) = t.as_ref() {
            if *until > Instant::now() && tok.starts_with(&format!("{}.", s.user_id)) {
                return Ok(tok.clone());
            }
        }
    }
    let form = format!("grant_type=refresh_token&client_id={}&refresh_token={}", enc(&s.keystring), enc(&s.refresh_token));
    let v = read(
        client()
            .post(format!("{}/v3/public/oauth/token", s.api()))
            .header("x-api-key", s.api_key())
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await,
    )
    .await
    .map_err(|e| format!("{e} – verbinde Layra unter Einstellungen → Etsy neu"))?;
    let tok = store_tokens(&mut s, &v)?;
    db.write_etsy(&s)?;
    Ok(tok)
}

pub(crate) struct Api {
    pub(crate) s: EtsySettings,
    token: String,
    http: reqwest::Client,
}

impl Api {
    pub(crate) async fn new(db: &Db) -> DbResult<Api> {
        let token = access_token(db).await?;
        Ok(Api { s: db.etsy_settings(), token, http: client() })
    }
    fn req(&self, m: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(m, format!("{}/v3/application{path}", self.s.api())).header("x-api-key", self.s.api_key()).bearer_auth(&self.token)
    }
    pub(crate) fn shop(&self) -> String {
        format!("/shops/{}", self.s.shop_id)
    }
    pub(crate) async fn get(&self, path: &str) -> DbResult<Value> {
        read(self.req(reqwest::Method::GET, path).send().await).await
    }
    /// Form-encoded request (createDraftListing, updateListing …).
    pub(crate) async fn form(&self, m: reqwest::Method, path: &str, fields: &[(&str, String)]) -> DbResult<Value> {
        let body = fields.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&");
        read(self.req(m, path).header("Content-Type", "application/x-www-form-urlencoded").body(body).send().await).await
    }
    pub(crate) async fn json(&self, m: reqwest::Method, path: &str, body: &Value) -> DbResult<Value> {
        read(self.req(m, path).json(body).send().await).await
    }
    pub(crate) async fn delete(&self, path: &str) -> DbResult<()> {
        read(self.req(reqwest::Method::DELETE, path).send().await).await.map(|_| ())
    }
    /// Uploads a picture to a listing; returns its listing_image_id.
    pub(crate) async fn upload_image(&self, listing_id: &str, name: &str, content_type: &str, data: Vec<u8>, rank: usize) -> DbResult<String> {
        let part = reqwest::multipart::Part::bytes(data).file_name(name.to_string()).mime_str(content_type).map_err(err)?;
        let form = reqwest::multipart::Form::new().part("image", part).text("rank", rank.to_string());
        let v = read(self.req(reqwest::Method::POST, &format!("{}/listings/{listing_id}/images", self.shop())).multipart(form).send().await).await?;
        id_of(&v, "listing_image_id").ok_or_else(|| "Etsy hat keine Bild-ID geliefert".into())
    }
    /// Moves an uploaded picture to another position.
    pub(crate) async fn rank_image(&self, listing_id: &str, image_id: &str, rank: usize) -> DbResult<()> {
        let form = reqwest::multipart::Form::new().text("listing_image_id", image_id.to_string()).text("rank", rank.to_string()).text("overwrite", "true");
        read(self.req(reqwest::Method::POST, &format!("{}/listings/{listing_id}/images", self.shop())).multipart(form).send().await).await.map(|_| ())
    }
}

/// An id field that Etsy sends as number (or string).
pub(crate) fn id_of(v: &Value, key: &str) -> Option<String> {
    let x = v.get(key)?;
    x.as_i64().map(|n| n.to_string()).or_else(|| x.as_str().map(str::to_string)).filter(|s| !s.is_empty() && s != "0")
}

/// Money as Etsy sends it: {amount, divisor, currency_code}.
pub(crate) fn money(v: &Value, key: &str) -> f64 {
    let Some(m) = v.get(key) else { return 0.0 };
    let amount = m.get("amount").and_then(Value::as_f64).unwrap_or(0.0);
    let divisor = m.get("divisor").and_then(Value::as_f64).filter(|d| *d > 0.0).unwrap_or(100.0);
    crate::orders::round2(amount / divisor)
}

/// Shipping profiles, return policies and processing profiles of the shop, for the settings.
pub async fn shop_data(db: &Db) -> DbResult<Value> {
    let api = Api::new(db).await?;
    let shop = api.shop();
    let list = |v: &Value| v.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
    let ships = list(&api.get(&format!("{shop}/shipping-profiles")).await?)
        .iter()
        .filter_map(|p| Some(json!({ "id": id_of(p, "shipping_profile_id")?, "name": p.get("title").and_then(Value::as_str).unwrap_or("") })))
        .collect::<Vec<_>>();
    let returns = match api.get(&format!("{shop}/policies/return")).await {
        Ok(v) => list(&v)
            .iter()
            .filter_map(|p| {
                let days = p.get("return_deadline").and_then(Value::as_i64);
                let accepts = p.get("accepts_returns").and_then(Value::as_bool).unwrap_or(false);
                let name = match (accepts, days) {
                    (true, Some(d)) => format!("Rückgabe innerhalb {d} Tagen"),
                    (true, None) => "Rückgabe möglich".to_string(),
                    _ => "keine Rückgabe".to_string(),
                };
                Some(json!({ "id": id_of(p, "return_policy_id")?, "name": name }))
            })
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let ready = list(&api.get(&format!("{shop}/readiness-state-definitions")).await?)
        .iter()
        .filter_map(|p| {
            let state = match p.get("readiness_state").and_then(Value::as_str).unwrap_or("") {
                "ready_to_ship" => "versandfertig",
                "made_to_order" => "wird angefertigt",
                x => x,
            };
            let min = p.get("min_processing_time").and_then(Value::as_i64).unwrap_or(0);
            let max = p.get("max_processing_time").and_then(Value::as_i64).unwrap_or(0);
            let unit = if p.get("processing_time_unit").and_then(Value::as_str) == Some("weeks") { "Wochen" } else { "Tage" };
            Some(json!({ "id": id_of(p, "readiness_state_id")?, "name": format!("{state}, {min}–{max} {unit}") }))
        })
        .collect::<Vec<_>>();
    Ok(json!({ "shipping": ships, "returns": returns, "readiness": ready }))
}

static TAXONOMY: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);

fn flatten(nodes: &[Value], path: &str, out: &mut Vec<(String, String)>) {
    for n in nodes {
        let name = n.get("name").and_then(Value::as_str).unwrap_or("");
        let full = if path.is_empty() { name.to_string() } else { format!("{path} › {name}") };
        if let Some(id) = id_of(n, "id") {
            out.push((id, full.clone()));
        }
        if let Some(children) = n.get("children").and_then(Value::as_array) {
            flatten(children, &full, out);
        }
    }
}

/// Etsy categories whose path contains the search words (at most 50).
pub async fn taxonomy(db: &Db, q: &str) -> DbResult<Vec<Value>> {
    let cached = TAXONOMY.lock().ok().and_then(|t| t.clone());
    let all = match cached {
        Some(a) => a,
        None => {
            let s = db.etsy_settings();
            if !s.has_keys() {
                return Err("Trage zuerst den API-Key ein".into());
            }
            let v = read(client().get(format!("{}/v3/application/seller-taxonomy/nodes", s.api())).header("x-api-key", s.api_key()).send().await).await?;
            let mut out = Vec::new();
            flatten(v.get("results").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]), "", &mut out);
            if let Ok(mut t) = TAXONOMY.lock() {
                *t = Some(out.clone());
            }
            out
        }
    };
    let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
    Ok(all
        .iter()
        .filter(|(id, name)| {
            let n = name.to_lowercase();
            words.iter().all(|w| n.contains(w.as_str()) || id == w)
        })
        .take(50)
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_and_code() {
        // example from RFC 7636
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(extract_code("https://mirras-printlab.de/etsy?code=abc%2Bd&state=xy").unwrap(), ("abc+d".to_string(), Some("xy".to_string())));
        assert_eq!(extract_code("abc").unwrap(), ("abc".to_string(), None));
        assert!(extract_code(" ").is_none());
    }

    #[test]
    fn fees_and_settings() {
        let s = EtsySettings::default();
        // 20 €, 1 piece: (6.5 % · 20 + 0.18) · 1.19 + 4 % · 20 + 0.30 = 1.76 + 1.10
        assert_eq!(s.estimate_fee(20.0, 1), 2.86);
        assert_eq!(s.estimate_fee(0.0, 1), 0.0);
        let db = Db::open_memory();
        let mut s = EtsySettings { keystring: "k".into(), shared_secret: "sec".into(), redirect_uri: "https://x.de/etsy/callback".into(), ..Default::default() };
        db.save_etsy_settings(s.clone()).unwrap();
        let mut st = db.etsy_settings();
        st.refresh_token = "rt".into();
        st.shop_id = "42".into();
        db.write_etsy(&st).unwrap();
        s.shared_secret.clear();
        db.save_etsy_settings(s.clone()).unwrap();
        let st = db.etsy_settings();
        assert_eq!((st.shared_secret.as_str(), st.refresh_token.as_str()), ("sec", "rt"));
        assert!(st.connected());
        assert_eq!(st.public()["shared_secret"], "");
        assert!(st.missing().contains(&"Kategorie"));
        s.keystring = "other".into();
        db.save_etsy_settings(s.clone()).unwrap();
        assert!(!db.etsy_settings().connected(), "another app drops the connection");
        s.redirect_uri = "http://x.de".into();
        assert!(db.save_etsy_settings(s).is_err());
    }
}
