//! Keeps eBay's business policies and Layra in line, in both directions.
//!
//! Shipping: each method belongs to one fulfillment policy. What both sides had last
//! (`ebay_pushed`) tells who changed something since. A change on one side goes to the other. If
//! both changed, or if they never agreed before, nothing is written and the owner decides.
//! Payment and returns: Layra keeps no copy, it shows and changes what eBay has.

use crate::db::{Db, DbResult};
use crate::ebay::Api;
use crate::shipping::{policy_body, ShippingInput, ShippingMethod};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, Value};

const BASE: &str = "/sell/account/v1";
/// Name of the policies Layra makes itself.
pub const PREFIX: &str = "Layra: ";
/// `ebay_error` of a method while the owner has to decide.
pub const ASK: &str = "Bei eBay steht etwas anderes als in Layra. Entscheide unter Versandarten → Mit eBay abgleichen, was gilt.";
const GONE: &str = "Diese Richtlinie gibt es bei eBay nicht mehr, wähle eine andere";

/// Whoever reads and then writes policies holds it. Taken after `ebay_products::UPDATE` and
/// `ebay::LISTING`, never the other way round.
pub(crate) static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What Layra and a fulfillment policy have in common, amounts in cents. None: eBay does not say.
#[derive(Clone, Debug, PartialEq)]
pub struct Terms {
    pub service: String,
    pub price: i64,
    pub extra: Option<i64>,
    pub days: Option<i64>,
}

fn cents(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())?;
    n.is_finite().then(|| (n * 100.0).round() as i64)
}

/// Where the service stands that Layra follows: (option, service). It is the first one within the country.
fn first_service(p: &Value) -> Result<(usize, usize), &'static str> {
    let options = p["shippingOptions"].as_array().map(Vec::as_slice).unwrap_or_default();
    let (i, o) = options.iter().enumerate().find(|(_, o)| o["optionType"] == "DOMESTIC").ok_or("ohne Versand im Inland")?;
    if o["costType"] != "FLAT_RATE" {
        return Err("kein fester Preis");
    }
    let services = o["shippingServices"].as_array().map(Vec::as_slice).unwrap_or_default();
    let (j, _) = services.iter().enumerate().min_by_key(|(_, s)| s["sortOrder"].as_i64().unwrap_or(1)).ok_or("ohne Versandservice")?;
    Ok((i, j))
}

/// What a policy asks for shipping, or why Layra can't follow it.
pub fn terms(p: &Value) -> Result<Terms, &'static str> {
    let (i, j) = first_service(p)?;
    let s = &p["shippingOptions"][i]["shippingServices"][j];
    let free = s["freeShipping"] == json!(true);
    let price = if free { 0 } else { cents(s.pointer("/shippingCost/value")).ok_or("ohne Preis")? };
    Ok(Terms {
        service: s["shippingServiceCode"].as_str().ok_or("ohne Versandservice")?.to_string(),
        price,
        extra: if price == 0 { None } else { cents(s.pointer("/additionalShippingCost/value")) },
        days: p.pointer("/handlingTime/value").and_then(Value::as_i64).filter(|_| p["handlingTime"]["unit"] == "DAY"),
    })
}

impl Terms {
    fn same(&self, o: &Terms) -> bool {
        let eq = |a: Option<i64>, b: Option<i64>| a.is_none() || b.is_none() || a == b;
        self.service == o.service && self.price == o.price && eq(self.extra, o.extra) && eq(self.days, o.days)
    }
    fn json(&self) -> Value {
        let eur = |c: i64| c as f64 / 100.0;
        json!({ "service": self.service, "price": eur(self.price), "extra_price": self.extra.map(eur), "handling_days": self.days })
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    /// Layra's values go to eBay.
    Push,
    /// eBay's values go to Layra.
    Pull,
    Ask,
    /// Offers use the policy, but its costs don't fit into a method.
    Unfit(&'static str),
}

/// Who changed something since both sides agreed (`base`, empty if they never did).
fn compare(auto: bool, mine: &Value, base: &str, ebay: &Value) -> Step {
    let theirs = match terms(ebay) {
        Ok(t) => t,
        Err(why) => return Step::Unfit(why),
    };
    let Ok(ours) = terms(mine) else { return Step::Ask };
    let base: Value = serde_json::from_str(base).unwrap_or_default();
    if ours.same(&theirs) {
        let renamed = auto && base["name"].is_string() && base["name"] != mine["name"] && ebay["name"] != mine["name"];
        return if renamed { Step::Push } else { Step::Nothing };
    }
    match terms(&base) {
        Ok(b) if ours.same(&b) => Step::Pull,
        Ok(b) if theirs.same(&b) => Step::Push,
        _ => Step::Ask,
    }
}

/// An update replaces the whole policy, so everything Layra does not know goes back as it came.
fn sendable(ebay: &Value) -> Value {
    let mut p = ebay.clone();
    if let Some(o) = p.as_object_mut() {
        o.retain(|k, _| !matches!(k.as_str(), "fulfillmentPolicyId" | "paymentPolicyId" | "returnPolicyId" | "warnings"));
    }
    for c in p["categoryTypes"].as_array_mut().into_iter().flatten() {
        if let Some(c) = c.as_object_mut() {
            c.remove("default");
        }
    }
    p
}

/// eBay's policy with Layra's service, price and days.
fn merged(auto: bool, mine: &Value, ebay: &Value) -> Result<Value, &'static str> {
    let (i, j) = first_service(ebay)?;
    let mut p = sendable(ebay);
    if auto {
        p["name"] = mine["name"].clone();
    }
    p["handlingTime"] = mine["handlingTime"].clone();
    let from = &mine["shippingOptions"][0]["shippingServices"][0];
    let to = &mut p["shippingOptions"][i]["shippingServices"][j];
    if to["shippingServiceCode"] != from["shippingServiceCode"] {
        // belongs to the service that was there
        if let Some(o) = to.as_object_mut() {
            o.remove("shippingCarrierCode");
        }
    }
    for k in ["shippingServiceCode", "shippingCost", "additionalShippingCost", "freeShipping"] {
        to[k] = from[k].clone();
    }
    Ok(p)
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Layra,
    Ebay,
}

/// Brings one method and its policy in line. `wins` is the owner's decision. Tells what was done.
async fn settle(db: &Db, api: &Api, m: &ShippingMethod, ebay: &Value, wins: Option<Side>) -> DbResult<Option<String>> {
    let body = policy_body(m, &api.s.marketplace);
    let pushed = body.to_string();
    let base = db.shipping_pushed(m.id);
    let step = match (compare(m.ebay_auto, &body, &base, ebay), wins) {
        (s @ (Step::Nothing | Step::Unfit(_)), _) => s,
        (_, Some(Side::Layra)) => Step::Push,
        (_, Some(Side::Ebay)) => Step::Pull,
        (s, None) => s,
    };
    match step {
        Step::Nothing => {
            if base != pushed || !m.ebay_error.is_empty() {
                db.set_shipping_ebay(m.id, &m.ebay_policy, &pushed, "")?;
            }
            Ok(None)
        }
        Step::Push => {
            let p = merged(m.ebay_auto, &body, ebay)?;
            match api.send(Method::PUT, &format!("{BASE}/fulfillment_policy/{}", m.ebay_policy), &p).await {
                Ok(_) => {
                    db.set_shipping_ebay(m.id, &m.ebay_policy, &pushed, "")?;
                    tracing::info!("eBay: Versandrichtlinie für {} aktualisiert", m.name);
                    Ok(Some(format!("{}: bei eBay geändert", m.name)))
                }
                Err(e) => {
                    let e = deny_hint(e);
                    db.set_shipping_ebay(m.id, &m.ebay_policy, &base, &e)?;
                    Err(e)
                }
            }
        }
        Step::Pull => {
            let t = terms(ebay)?;
            db.adopt_shipping_terms(m.id, &t)?;
            let now = db.shipping_method(m.id)?.ok_or("Versandart nicht gefunden")?;
            db.set_shipping_ebay(m.id, &m.ebay_policy, &policy_body(&now, &api.s.marketplace).to_string(), "")?;
            tracing::info!("eBay: Versand von {} aus der Richtlinie übernommen", m.name);
            Ok(Some(format!("{}: von eBay übernommen", m.name)))
        }
        Step::Ask => {
            if m.ebay_error != ASK {
                db.set_shipping_ebay(m.id, &m.ebay_policy, &base, ASK)?;
            }
            Ok(None)
        }
        Step::Unfit(why) => {
            let e = if m.ebay_auto { format!("Die Richtlinie wurde bei eBay so geändert, dass Layra ihr nicht folgen kann ({why})") } else { String::new() };
            if m.ebay_error != e {
                db.set_shipping_ebay(m.id, &m.ebay_policy, &base, &e)?;
            }
            Ok(None)
        }
    }
}

pub(crate) fn deny_hint(e: String) -> String {
    let l = e.to_lowercase();
    if e.contains("403") || l.contains("insufficient") || l.contains("scope") || l.contains("access denied") {
        format!("{e} – trenne die eBay-Verbindung und verbinde neu, damit Layra Richtlinien ändern darf")
    } else {
        e
    }
}

fn path(id: &str) -> String {
    format!("{BASE}/fulfillment_policy/{}", crate::ebay::enc(id))
}

async fn list(api: &Api, kind: &str) -> DbResult<Vec<Value>> {
    let v = api.get(&format!("{BASE}/{kind}_policy?marketplace_id={}", api.s.marketplace)).await?;
    Ok(v[format!("{kind}Policies")].as_array().cloned().unwrap_or_default())
}

fn id_of<'a>(p: &'a Value, kind: &str) -> &'a str {
    p[format!("{kind}PolicyId")].as_str().unwrap_or_default()
}

fn name_of(p: &Value) -> &str {
    p["name"].as_str().unwrap_or_default()
}

fn plain(name: &str) -> String {
    name.trim().strip_prefix(PREFIX).unwrap_or(name.trim()).to_lowercase()
}

/// The policy on eBay that is meant for a method, among those no other method has.
fn suggested<'a>(m: &ShippingMethod, free: &'a [&'a Value], marketplace: &str) -> Option<&'a Value> {
    let ours = terms(&policy_body(m, marketplace)).ok();
    let own_name = format!("{PREFIX}{}", m.name.trim());
    let named = |p: &&&Value| plain(name_of(p)) == plain(&m.name);
    let alike = |p: &&&Value| matches!((&ours, terms(p)), (Some(a), Ok(b)) if a.same(&b));
    free.iter().find(|p| name_of(p) == own_name).or_else(|| free.iter().find(named)).or_else(|| free.iter().find(alike)).copied()
}

fn unused<'a>(all: &'a [Value], methods: &[ShippingMethod]) -> Vec<&'a Value> {
    all.iter().filter(|p| !methods.iter().any(|m| m.ebay_policy == id_of(p, "fulfillment"))).collect()
}

/// The policy id for a method Layra keeps itself. Makes one if there is none, but never a second
/// one beside a policy that is already there for it. `new`: the owner wants a new one all the same.
pub(crate) async fn policy_for(db: &Db, id: i64, new: bool) -> DbResult<String> {
    let _guard = LOCK.lock().await;
    let api = Api::new(db).await?;
    let method = || db.shipping_method(id)?.ok_or_else(|| "Versandart nicht gefunden".to_string());
    let m = method()?;
    if !m.ebay_policy.is_empty() {
        if let Some(p) = api.find(&path(&m.ebay_policy)).await? {
            settle(db, &api, &m, &p, None).await?;
            return Ok(m.ebay_policy);
        }
        db.set_shipping_ebay(id, "", "", "")?;
    }
    let methods = db.shipping_methods()?;
    let all = list(&api, "fulfillment").await?;
    let free = unused(&all, &methods);
    if let Some(p) = suggested(&m, &free, &api.s.marketplace).filter(|_| !new) {
        link(db, &m, p)?;
        let m = method()?;
        settle(db, &api, &m, p, None).await?;
        if method()?.ebay_error == ASK {
            // not decided yet, so it stays free
            db.set_shipping_link(id, true, "")?;
            let e = format!("Bei eBay gibt es schon die Versandrichtlinie „{}“ mit anderen Angaben. Entscheide unter Versandarten → Mit eBay abgleichen, was gilt.", name_of(p));
            db.set_shipping_ebay(id, "", "", &e)?;
            return Err(e);
        }
        return Ok(m.ebay_policy);
    }
    let body = policy_body(&m, &api.s.marketplace);
    let made = api.send(Method::POST, &format!("{BASE}/fulfillment_policy"), &body).await.map_err(deny_hint);
    let made = made.and_then(|v| Some(id_of(&v, "fulfillment").to_string()).filter(|i| !i.is_empty()).ok_or_else(|| "eBay hat keine Richtlinien-ID geliefert".to_string()));
    match made {
        Ok(pid) => {
            db.set_shipping_ebay(id, &pid, &body.to_string(), "")?;
            tracing::info!("eBay: Versandrichtlinie für {} angelegt", m.name);
            Ok(pid)
        }
        Err(e) => {
            db.set_shipping_ebay(id, "", "", &e)?;
            Err(e)
        }
    }
}

/// A policy with Layra's name for the method is Layra's, any other one keeps its name.
fn link(db: &Db, m: &ShippingMethod, p: &Value) -> DbResult<()> {
    db.set_shipping_link(m.id, name_of(p) == format!("{PREFIX}{}", m.name.trim()), id_of(p, "fulfillment"))
}

/// After a method with a policy of the owner was saved.
pub(crate) async fn follow(db: &Db, id: i64) -> DbResult<()> {
    let _guard = LOCK.lock().await;
    let api = Api::new(db).await?;
    let Some(m) = db.shipping_method(id)?.filter(|m| !m.ebay_policy.is_empty()) else { return Ok(()) };
    match api.find(&path(&m.ebay_policy)).await? {
        Some(p) => settle(db, &api, &m, &p, None).await.map(|_| ()),
        None => {
            db.set_shipping_ebay(id, &m.ebay_policy, "", GONE)?;
            Err(GONE.into())
        }
    }
}

/// Chooses the policies the settings don't name yet, where eBay has exactly one.
async fn choose(db: &Db, api: &Api) -> DbResult<Vec<String>> {
    let s = db.ebay_settings();
    let mut found = Vec::new();
    for (kind, now) in [("payment", &s.payment_policy), ("return", &s.return_policy), ("fulfillment", &s.fulfillment_policy)] {
        if !now.is_empty() {
            continue;
        }
        let all = list(api, kind).await?;
        let mut own = all.iter().filter(|p| !name_of(p).starts_with(PREFIX));
        if let (Some(p), None) = (own.next(), own.next()) {
            found.push((kind, id_of(p, kind).to_string(), name_of(p).to_string()));
        }
    }
    let mut s = db.ebay_settings();
    let mut done = Vec::new();
    for (kind, id, name) in found {
        let (field, label) = match kind {
            "payment" => (&mut s.payment_policy, "Zahlung"),
            "return" => (&mut s.return_policy, "Rücknahme"),
            _ => (&mut s.fulfillment_policy, "Standard-Versand"),
        };
        if field.is_empty() {
            *field = id;
            done.push(format!("{label}: „{name}“ ausgewählt"));
        }
    }
    if !done.is_empty() {
        db.write_ebay(&s)?;
    }
    Ok(done)
}

/// Carries over what changed on one side. Runs every ten minutes. Tells what was done.
pub async fn sync_all(db: &Db) -> DbResult<Vec<String>> {
    let _guard = LOCK.lock().await;
    let api = Api::new(db).await?;
    let mut done = choose(db, &api).await?;
    if !db.shipping_methods()?.iter().any(|m| !m.archived && !m.ebay_policy.is_empty()) {
        return Ok(done);
    }
    let all = list(&api, "fulfillment").await?;
    let ids: Vec<i64> = db.shipping_methods()?.iter().map(|m| m.id).collect();
    for id in ids {
        let Some(m) = db.shipping_method(id)?.filter(|m| !m.archived && !m.ebay_policy.is_empty()) else { continue };
        let there = match all.iter().find(|p| id_of(p, "fulfillment") == m.ebay_policy) {
            Some(p) => Some(p.clone()),
            None => api.find(&path(&m.ebay_policy)).await?,
        };
        match there {
            // an error stays with the method
            Some(p) => done.extend(settle(db, &api, &m, &p, None).await.unwrap_or_else(|e| {
                tracing::warn!("eBay: Versandart {}: {e}", m.name);
                None
            })),
            // made again as soon as an article needs it
            None if m.ebay_auto => db.set_shipping_ebay(id, "", "", "")?,
            None => db.set_shipping_ebay(id, &m.ebay_policy, "", GONE)?,
        }
    }
    Ok(done)
}

/// Methods with a problem the owner has to look at.
pub fn problems(db: &Db) -> usize {
    db.shipping_methods().unwrap_or_default().iter().filter(|m| !m.archived && !m.ebay_error.is_empty()).count()
}

// ---------- the page that compares both sides ----------

fn facts(kind: &str, p: &Value) -> Value {
    let mut v = json!({ "id": id_of(p, kind), "name": name_of(p) });
    match kind {
        "payment" => v["immediate"] = json!(p["immediatePay"] == json!(true)),
        "return" => {
            v["accepted"] = json!(p["returnsAccepted"] == json!(true));
            v["days"] = p.pointer("/returnPeriod/value").cloned().unwrap_or_default();
            v["payer"] = p["returnShippingCostPayer"].clone();
        }
        _ => match terms(p) {
            Ok(t) => v["terms"] = t.json(),
            Err(why) => v["unfit"] = json!(why),
        },
    }
    v
}

/// The seller's policies with what they say.
pub async fn overview(db: &Db) -> DbResult<Value> {
    let api = Api::new(db).await?;
    let mut out = json!({});
    for kind in ["payment", "return", "fulfillment"] {
        out[kind] = list(&api, kind).await?.iter().map(|p| facts(kind, p)).collect();
    }
    Ok(out)
}

/// Both sides next to each other. Carries over one-sided changes first.
pub async fn check(db: &Db) -> DbResult<Value> {
    let done = sync_all(db).await?;
    let api = Api::new(db).await?;
    let s = db.ebay_settings();
    let mut kinds = json!({});
    for kind in ["payment", "return"] {
        kinds[kind] = list(&api, kind).await?.iter().map(|p| facts(kind, p)).collect();
    }
    let all = list(&api, "fulfillment").await?;
    let methods = db.shipping_methods()?;
    let free = unused(&all, &methods);
    let mut shipping = Vec::new();
    for m in methods.iter().filter(|m| !m.archived) {
        let body = policy_body(m, &s.marketplace);
        let mut row = json!({ "id": m.id, "name": m.name, "error": m.ebay_error, "layra": terms(&body).map(|t| t.json()).unwrap_or_default() });
        match all.iter().find(|p| !m.ebay_policy.is_empty() && id_of(p, "fulfillment") == m.ebay_policy) {
            Some(p) => {
                row["ebay"] = facts("fulfillment", p);
                row["state"] = json!(match compare(m.ebay_auto, &body, &db.shipping_pushed(m.id), p) {
                    Step::Nothing => "same",
                    Step::Unfit(_) => "unfit",
                    _ => "differs",
                });
            }
            None => {
                row["state"] = json!("none");
                row["suggest"] = json!(suggested(m, &free, &s.marketplace).map(|p| id_of(p, "fulfillment")));
            }
        }
        shipping.push(row);
    }
    let free: Vec<Value> = free.into_iter().map(|p| facts("fulfillment", p)).collect();
    Ok(json!({
        "sandbox": s.sandbox, "done": done, "shipping": shipping, "free": free, "payment": kinds["payment"], "return": kinds["return"],
        "fulfillment": all.iter().map(|p| facts("fulfillment", p)).collect::<Vec<_>>(),
        "chosen": { "payment": s.payment_policy, "return": s.return_policy, "fulfillment": s.fulfillment_policy },
        "offers": offers(db, &api).await?.into_iter().map(|o| o.1).collect::<Vec<_>>(),
        "categories": crate::ebay_products::category_check(db).await?,
    }))
}

/// Running article listings and which of their policies are not the chosen ones: (article, row).
async fn offers(db: &Db, api: &Api) -> DbResult<Vec<(i64, Value)>> {
    let s = db.ebay_settings();
    let (products, methods) = (db.products()?, db.shipping_methods()?);
    let mut out = Vec::new();
    for e in db.ebay_products()?.into_iter().filter(|e| e.status == "aktiv") {
        // a listing with variants: all its offers share the policies, the first one tells
        let offer_id = if e.offer_id.is_empty() {
            db.variants(e.product_id)?.into_iter().map(|v| v.offer_id).find(|o| !o.is_empty()).unwrap_or_default()
        } else {
            e.offer_id.clone()
        };
        let Some(p) = products.iter().find(|p| p.id == e.product_id).filter(|_| !offer_id.is_empty()) else { continue };
        let method = p.shipping_id.and_then(|id| methods.iter().find(|m| m.id == id));
        let shipping = method.map_or(&s.fulfillment_policy, |m| &m.ebay_policy);
        let mut row = json!({ "article": p.name, "method": method.map(|m| &m.name) });
        match api.get(&format!("/sell/inventory/v1/offer/{offer_id}")).await {
            Ok(v) => {
                let has = |k: &str| v["listingPolicies"][k].as_str().unwrap_or_default().to_string();
                let wanted = [("paymentPolicyId", &s.payment_policy, "Zahlung"), ("returnPolicyId", &s.return_policy, "Rücknahme"), ("fulfillmentPolicyId", shipping, "Versand")];
                row["old"] = wanted.iter().filter(|(k, want, _)| !want.is_empty() && has(k) != **want).map(|(_, _, l)| *l).collect();
            }
            Err(e) => row["error"] = json!(e),
        }
        out.push((e.product_id, row));
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
pub struct Decision {
    pub id: i64,
    /// Whose values count.
    #[serde(default)]
    pub wins: Option<Side>,
    /// Connect the method with this policy.
    #[serde(default)]
    pub link: String,
    /// Make a new policy for it.
    #[serde(default)]
    pub create: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Decisions {
    pub methods: Vec<Decision>,
    /// Policies that become a new method.
    pub import: Vec<String>,
    pub payment: Option<String>,
    #[serde(rename = "return")]
    pub returns: Option<String>,
    pub fulfillment: Option<String>,
}

async fn decide(db: &Db, d: &Decision) -> DbResult<()> {
    if d.create {
        return policy_for(db, d.id, true).await.map(|_| ());
    }
    let _guard = LOCK.lock().await;
    let api = Api::new(db).await?;
    let method = || db.shipping_method(d.id)?.ok_or_else(|| "Versandart nicht gefunden".to_string());
    let mut m = method()?;
    let id = if d.link.is_empty() { m.ebay_policy.clone() } else { d.link.clone() };
    if id.is_empty() {
        return Err("Die Versandart hat noch keine Richtlinie".into());
    }
    let p = api.find(&path(&id)).await?.ok_or(GONE)?;
    if id != m.ebay_policy {
        if let Some(o) = db.shipping_methods()?.iter().find(|o| o.id != m.id && o.ebay_policy == id) {
            return Err(format!("Die Richtlinie gehört schon zur Versandart „{}“", o.name));
        }
        link(db, &m, &p)?;
        m = method()?;
    }
    settle(db, &api, &m, &p, d.wins).await.map(|_| ())
}

async fn import(db: &Db, id: &str) -> DbResult<()> {
    let _guard = LOCK.lock().await;
    let api = Api::new(db).await?;
    if db.shipping_methods()?.iter().any(|m| m.ebay_policy == id) {
        return Ok(());
    }
    let p = api.find(&path(id)).await?.ok_or(GONE)?;
    let t = terms(&p)?;
    let price = t.price as f64 / 100.0;
    let name = name_of(&p).trim();
    let new = db.create_shipping_method(&ShippingInput {
        name: name.strip_prefix(PREFIX).unwrap_or(name).chars().take(55).collect(),
        price,
        extra_price: t.extra.unwrap_or(0) as f64 / 100.0,
        // the owner knows better, but without it the profit would be too high
        cost: price,
        service: t.service,
        handling_days: t.days.map(|d| d.clamp(0, 30)),
        ..Default::default()
    })?;
    let m = db.shipping_method(new)?.ok_or("Versandart nicht gefunden")?;
    link(db, &m, &p)?;
    let m = db.shipping_method(new)?.ok_or("Versandart nicht gefunden")?;
    settle(db, &api, &m, &p, None).await.map(|_| ())
}

/// Carries out what the owner decided and moves running listings to their policies. Listings are
/// only changed, never ended. Tells what went wrong.
pub async fn apply(db: &Db, d: &Decisions) -> DbResult<Vec<String>> {
    let mut errors = Vec::new();
    for x in &d.methods {
        if let Err(e) = decide(db, x).await {
            let name = db.shipping_method(x.id)?.map(|m| m.name).unwrap_or_default();
            errors.push(format!("{name}: {e}"));
        }
    }
    for id in &d.import {
        if let Err(e) = import(db, id).await {
            errors.push(e);
        }
    }
    {
        let _guard = LOCK.lock().await;
        let mut s = db.ebay_settings();
        for (new, field) in [(&d.payment, &mut s.payment_policy), (&d.returns, &mut s.return_policy), (&d.fulfillment, &mut s.fulfillment_policy)] {
            if let Some(id) = new.as_ref().filter(|i| !i.is_empty()) {
                *field = id.clone();
            }
        }
        if s != db.ebay_settings() {
            db.write_ebay(&s)?;
        }
    }
    let api = Api::new(db).await?;
    for (id, row) in offers(db, &api).await? {
        if row["old"].as_array().is_some_and(|l| !l.is_empty()) {
            if let Err(e) = crate::ebay_products::sync(db, id).await {
                errors.push(format!("{}: {e}", row["article"].as_str().unwrap_or_default()));
            }
        }
    }
    Ok(errors)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Change {
    /// Returns: how many days, and who pays the parcel back ("BUYER" or "SELLER").
    pub days: Option<i64>,
    pub payer: Option<String>,
    /// Payment: the buyer pays at once.
    pub immediate: Option<bool>,
}

/// Changes a payment or return policy on eBay, for all listings that use it.
pub async fn change(db: &Db, kind: &str, id: &str, c: &Change) -> DbResult<()> {
    if !matches!(kind, "payment" | "return") {
        return Err("Diese Richtlinie lässt sich hier nicht ändern".into());
    }
    let _guard = LOCK.lock().await;
    let api = Api::new(db).await?;
    let at = format!("{BASE}/{kind}_policy/{}", crate::ebay::enc(id));
    let mut p = sendable(&api.find(&at).await?.ok_or(GONE)?);
    if kind == "payment" {
        if let Some(on) = c.immediate {
            p["immediatePay"] = json!(on);
        }
    } else {
        if let Some(d) = c.days {
            if ![14, 30, 60].contains(&d) {
                return Err("eBay erlaubt 14, 30 oder 60 Tage".into());
            }
            p["returnsAccepted"] = json!(true);
            p["returnPeriod"] = json!({ "value": d, "unit": "DAY" });
        }
        if let Some(who) = &c.payer {
            if !matches!(who.as_str(), "BUYER" | "SELLER") {
                return Err("Unbekannte Angabe zum Rückversand".into());
            }
            p["returnShippingCostPayer"] = json!(who);
        }
    }
    api.send(Method::PUT, &at, &p).await.map_err(deny_hint)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    fn policy(id: &str, name: &str, price: &str, days: i64) -> Value {
        json!({
            "fulfillmentPolicyId": id, "name": name, "description": "Versand mit DHL", "marketplaceId": "EBAY_DE",
            "categoryTypes": [{ "name": "ALL_EXCLUDING_MOTORS_VEHICLES", "default": true }],
            "handlingTime": { "value": days, "unit": "DAY" }, "shipToLocations": { "regionExcluded": [{ "regionName": "CH" }] },
            "shippingOptions": [
                { "optionType": "INTERNATIONAL", "costType": "FLAT_RATE", "shippingServices": [{ "sortOrder": 1, "shippingServiceCode": "DE_Int" }] },
                { "optionType": "DOMESTIC", "costType": "FLAT_RATE", "shippingServices": [{
                    "sortOrder": 1, "shippingServiceCode": "DE_DHLPaket", "shippingCarrierCode": "DHL",
                    "shippingCost": { "value": price, "currency": "EUR" }, "freeShipping": false
                }] }
            ]
        })
    }

    #[test]
    fn who_changed_something() {
        let mine = |price: &str| {
            let mut p = policy("", "Layra: Paket", price, 2);
            p["shippingOptions"][1]["shippingServices"][0]["additionalShippingCost"] = json!({ "value": "1.0" });
            p
        };
        let step = |mine: &Value, base: &str, ebay: &Value| compare(true, mine, base, ebay);
        let (a, b, c) = (mine("6.19"), mine("6.99"), mine("7.49"));
        assert_eq!(step(&a, "", &policy("F", "x", "6.19", 2)), Step::Nothing, "eBay is silent about further pieces");
        assert_eq!(step(&a, "", &b), Step::Ask, "first contact");
        assert_eq!(step(&b, &a.to_string(), &a), Step::Push);
        assert_eq!(step(&a, &a.to_string(), &b), Step::Pull);
        assert_eq!(step(&c, &a.to_string(), &b), Step::Ask);
        let mut renamed = a.clone();
        renamed["name"] = json!("Layra: Paket 2 kg");
        assert_eq!(step(&renamed, &a.to_string(), &a), Step::Push);
        assert_eq!(compare(false, &renamed, &a.to_string(), &a), Step::Nothing, "the owner's names stay");
        let mut calculated = a.clone();
        calculated["shippingOptions"][1]["costType"] = json!("CALCULATED");
        assert!(matches!(step(&a, &a.to_string(), &calculated), Step::Unfit(_)));
    }

    type Store = Arc<Mutex<BTreeMap<String, Value>>>;

    /// An account with the policies in `store`. The log has everything that was written.
    async fn mock(store: Store) -> Arc<Mutex<Vec<String>>> {
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let l = log.clone();
        let app = axum::Router::new().fallback(move |m: axum::http::Method, u: axum::http::Uri, body: String| {
            let path = u.path().to_string();
            let mut st = store.lock().unwrap();
            let answer = |code: u16, v: Value| (axum::http::StatusCode::from_u16(code).unwrap(), axum::Json(v));
            let r = if path.ends_with("/token") {
                answer(200, json!({ "access_token": "tok", "expires_in": 7200 }))
            } else if let Some(rest) = path.strip_prefix("/sell/account/v1/") {
                let (kind, id) = rest.split_once('/').unwrap_or((rest, ""));
                let kind = kind.trim_end_matches("_policy");
                if m == "GET" && id.is_empty() {
                    let l: Vec<Value> = st.values().filter(|p| p.get(format!("{kind}PolicyId")).is_some()).cloned().collect();
                    answer(200, json!({ format!("{kind}Policies"): l }))
                } else if m == "GET" {
                    st.get(id).map_or_else(|| answer(404, json!({})), |p| answer(200, p.clone()))
                } else {
                    l.lock().unwrap().push(format!("{m} {rest} {body}"));
                    let mut p: Value = serde_json::from_str(&body).unwrap();
                    assert!(p.get(format!("{kind}PolicyId")).is_none() && p["categoryTypes"][0].get("default").is_none(), "{p}");
                    let id = if id.is_empty() { format!("N{}", st.len()) } else { id.to_string() };
                    p[format!("{kind}PolicyId")] = json!(id);
                    st.insert(id.clone(), p);
                    answer(200, json!({ format!("{kind}PolicyId"): id }))
                }
            } else {
                answer(404, json!({}))
            };
            async move { r }
        });
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        log
    }

    /// The first contact with an account that has its own policies, then changes on both sides.
    #[tokio::test]
    async fn the_owners_policies_are_kept() {
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let store: Store = Arc::default();
        let put = |p: Value| {
            let id = ["fulfillment", "payment", "return"].iter().map(|k| id_of(&p, k)).find(|i| !i.is_empty()).unwrap().to_string();
            store.lock().unwrap().insert(id, p);
        };
        put(policy("F1", "DHL Paket", "6.19", 3));
        let cat = json!([{ "name": "ALL_EXCLUDING_MOTORS_VEHICLES", "default": true }]);
        put(json!({ "paymentPolicyId": "P1", "name": "Sofort", "immediatePay": true, "categoryTypes": cat }));
        put(json!({ "returnPolicyId": "R1", "name": "14 Tage", "returnsAccepted": true, "returnPeriod": { "value": 14, "unit": "DAY" },
            "returnShippingCostPayer": "BUYER", "returnMethod": "REPLACEMENT", "categoryTypes": cat }));
        let log = mock(store.clone()).await;
        let written = || std::mem::take(&mut *log.lock().unwrap());

        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(), ..Default::default() }).unwrap();
        let input = |name: &str, price: f64| ShippingInput { name: name.into(), price, extra_price: 1.0, service: "DE_DHLPaket".into(), ..Default::default() };
        let paket = db.create_shipping_method(&input("DHL Paket", 5.49)).unwrap();
        let tasche = db.create_shipping_method(&input("Versandtasche", 2.7)).unwrap();
        let get = |id| db.shipping_method(id).unwrap().unwrap();

        // looking writes nothing, and the only policy of each kind is chosen
        let c = check(&db).await.unwrap();
        assert_eq!((c["shipping"][0]["state"].as_str(), c["shipping"][0]["suggest"].as_str()), (Some("none"), Some("F1")));
        assert_eq!((c["shipping"][1]["suggest"].as_str(), c["free"][0]["terms"]["price"].as_f64()), (None, Some(6.19)));
        assert_eq!(c["chosen"], json!({ "payment": "P1", "return": "R1", "fulfillment": "F1" }));
        // an article that needs the method makes no second policy and changes nothing
        assert!(policy_for(&db, paket, false).await.unwrap_err().contains("„DHL Paket“"));
        assert_eq!((get(paket).ebay_policy.as_str(), get(paket).ebay_auto), ("", true));
        assert_eq!(written(), Vec::<String>::new());

        // connected: it differs, nobody wins by itself
        let one = |d: Decision| Decisions { methods: vec![d], ..Default::default() };
        let link = |id, l: &str| Decision { id, wins: None, link: l.into(), create: false };
        assert_eq!(apply(&db, &one(link(paket, "F1"))).await.unwrap(), Vec::<String>::new());
        assert!(apply(&db, &one(link(tasche, "F1"))).await.unwrap()[0].contains("gehört schon"));
        assert_eq!((get(paket).ebay_error.as_str(), get(paket).price), (ASK, 5.49));
        assert_eq!(sync_all(&db).await.unwrap(), Vec::<String>::new());
        assert_eq!(crate::shipping::ebay_policy(&db, paket).await.unwrap(), "F1", "offers can use it all the same");
        assert_eq!((problems(&db), check(&db).await.unwrap()["shipping"][0]["state"].clone()), (1, json!("differs")));
        apply(&db, &one(Decision { wins: Some(Side::Ebay), ..link(paket, "") })).await.unwrap();
        let m = get(paket);
        assert_eq!((m.price, m.handling_days, m.extra_price, m.ebay_error.as_str(), m.ebay_auto), (6.19, 3, 1.0, "", false));
        assert_eq!(written(), Vec::<String>::new());

        // changed on eBay
        put(policy("F1", "DHL Paket", "6.49", 3));
        assert_eq!(sync_all(&db).await.unwrap(), ["DHL Paket: von eBay übernommen"]);
        assert_eq!((get(paket).price, written().len()), (6.49, 0));
        // changed in Layra: the rest of the policy stays
        db.update_shipping_method(paket, &ShippingInput { handling_days: Some(3), ..input("DHL Paket", 6.99) }).unwrap();
        follow(&db, paket).await.unwrap();
        let p = store.lock().unwrap()["F1"].clone();
        assert_eq!((terms(&p).unwrap().price, name_of(&p), p["description"].as_str()), (699, "DHL Paket", Some("Versand mit DHL")));
        assert_eq!((p["shippingOptions"][0]["optionType"].as_str(), p["shipToLocations"].is_object()), (Some("INTERNATIONAL"), true));
        assert_eq!(written().len(), 1);
        // on both sides
        put(policy("F1", "DHL Paket", "7.99", 3));
        db.update_shipping_method(paket, &ShippingInput { handling_days: Some(3), ..input("DHL Paket", 7.49) }).unwrap();
        sync_all(&db).await.unwrap();
        assert_eq!((get(paket).price, get(paket).ebay_error.as_str(), written().len()), (7.49, ASK, 0));
        apply(&db, &one(Decision { wins: Some(Side::Layra), ..link(paket, "") })).await.unwrap();
        assert_eq!((terms(&store.lock().unwrap()["F1"]).unwrap().price, get(paket).ebay_error.as_str()), (749, ""));
        written();

        // nothing on eBay for the other one: Layra makes its own, and makes it again if it is deleted
        let new = policy_for(&db, tasche, false).await.unwrap();
        assert!(written()[0].starts_with("POST") && get(tasche).ebay_auto);
        store.lock().unwrap().remove(&new);
        sync_all(&db).await.unwrap();
        assert_eq!(get(tasche).ebay_policy, "");
        crate::shipping::ebay_policy(&db, tasche).await.unwrap();
        assert_eq!(written().len(), 1);

        // a policy becomes a method
        put(policy("F7", "Hermes", "4.99", 1));
        apply(&db, &Decisions { import: vec!["F7".into()], ..Default::default() }).await.unwrap();
        let m = db.shipping_methods().unwrap().into_iter().find(|m| m.name == "Hermes").unwrap();
        assert_eq!((m.price, m.cost, m.handling_days, m.ebay_policy.as_str(), m.ebay_auto), (4.99, 4.99, 1, "F7", false));
        assert_eq!(written(), Vec::<String>::new());

        // returns are changed on eBay itself
        change(&db, "return", "R1", &Change { days: Some(30), ..Default::default() }).await.unwrap();
        let r = store.lock().unwrap()["R1"].clone();
        assert_eq!((r["returnPeriod"]["value"].as_i64(), r["returnShippingCostPayer"].as_str(), r["returnMethod"].as_str()), (Some(30), Some("BUYER"), Some("REPLACEMENT")));
        assert!(change(&db, "return", "R1", &Change { days: Some(7), ..Default::default() }).await.is_err());
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
