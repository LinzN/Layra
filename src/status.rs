//! System status for the header of the web UI: MQTT broker, shop and eBay connection.
//!
//! Every system has a level ("ok", "warn", "bad" or "off" = not set up), a short text
//! for the header and a detail line for the status dialog.

use crate::db::Db;
use crate::ebay::EbaySettings;
use serde::Serialize;
use serde_json::Value;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a shop check is reused.
const SHOP_TTL: Duration = Duration::from_secs(60);
/// How long a successful eBay check is reused (the access token is cached anyway).
const EBAY_TTL: Duration = Duration::from_secs(300);
/// eBay refresh token runs out soon: warn this many days before.
const EBAY_WARN_DAYS: i64 = 30;
/// A shop token used within this time counts as "Shop meldet sich".
const SHOP_SEEN: i64 = 24 * 3600;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct System {
    pub key: &'static str,
    pub name: &'static str,
    /// "ok", "warn", "bad" or "off".
    pub level: &'static str,
    pub text: String,
    pub detail: String,
}

pub fn sys(key: &'static str, name: &'static str, level: &'static str, text: impl Into<String>, detail: impl Into<String>) -> System {
    System { key, name, level, text: text.into(), detail: detail.into() }
}

static STARTED: Mutex<Option<String>> = Mutex::new(None);

/// Called once at start-up.
pub fn started() {
    if let Ok(mut s) = STARTED.lock() {
        *s = Some(crate::db::now());
    }
}

pub fn started_at() -> String {
    STARTED.lock().ok().and_then(|s| s.clone()).unwrap_or_default()
}

// ---------- MQTT ----------

#[derive(Default)]
struct Mqtt {
    connected: bool,
    /// Since when connected or disconnected.
    since: String,
    error: String,
    broker: String,
}

static MQTT: Mutex<Option<Mqtt>> = Mutex::new(None);

pub fn mqtt_up(broker: &str) {
    if let Ok(mut m) = MQTT.lock() {
        *m = Some(Mqtt { connected: true, since: crate::db::now(), error: String::new(), broker: broker.into() });
    }
}

pub fn mqtt_down(broker: &str, error: &str) {
    if let Ok(mut m) = MQTT.lock() {
        let since = match m.as_ref() {
            Some(old) if !old.connected && !old.since.is_empty() => old.since.clone(),
            _ => crate::db::now(),
        };
        *m = Some(Mqtt { connected: false, since, error: error.into(), broker: broker.into() });
    }
}

/// Seconds since the broker is connected.
pub fn mqtt_connected() -> Option<i64> {
    let m = MQTT.lock().ok()?;
    m.as_ref().filter(|m| m.connected).and_then(|m| age_secs(&m.since))
}

fn mqtt() -> System {
    let m = MQTT.lock().ok();
    match m.as_ref().and_then(|m| m.as_ref()) {
        None => sys("mqtt", "MQTT", "warn", "verbindet …", "Layra baut die Verbindung zum MQTT-Broker auf."),
        Some(m) if m.connected => sys("mqtt", "MQTT", "ok", "verbunden", format!("Broker {} · verbunden seit {}", m.broker, local(&m.since))),
        Some(m) => sys("mqtt", "MQTT", "bad", "getrennt", format!("Broker {} nicht erreichbar seit {}: {}", m.broker, local(&m.since), m.error)),
    }
}

// ---------- background tasks ----------

/// Tasks that crashed since Layra was started, with the time of the last crash.
static CRASHED: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());
/// How long the header shows a crash.
const CRASH_SHOWN: i64 = 24 * 3600;

pub fn crashed(task: &'static str) {
    if let Ok(mut l) = CRASHED.lock() {
        l.retain(|(t, _)| *t != task);
        l.push((task, crate::db::now()));
    }
}

fn tasks() -> Option<System> {
    let list = CRASHED.lock().ok()?;
    let recent: Vec<String> =
        list.iter().filter(|(_, at)| age_secs(at).is_some_and(|s| s < CRASH_SHOWN)).map(|(t, at)| format!("{t} ({})", local(at))).collect();
    if recent.is_empty() {
        return None;
    }
    let detail = format!("Abgestürzt und von Layra neu gestartet: {}. Einzelheiten stehen im Protokoll des Servers (journalctl -u layra).", recent.join(", "));
    Some(sys("tasks", "Hintergrund", "warn", "abgestürzt, läuft wieder", detail))
}

// ---------- shop ----------

static SHOP: Mutex<Option<(Instant, String, System)>> = Mutex::new(None);

/// Last time a shop token was used (the shop calls /api/shop/…).
fn shop_last_seen(db: &Db) -> Option<String> {
    db.api_tokens().ok()?.into_iter().filter(|t| t.scope == "shop" && t.revoked.is_none()).filter_map(|t| t.last_used).max()
}

fn age_secs(ts: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(ts).ok()?;
    Some((chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds())
}

/// RFC 3339 → "06.12.2026, 17:53" in local time.
fn local(ts: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(ts)
        .map(|t| t.with_timezone(&chrono::Local).format("%d.%m.%Y, %H:%M").to_string())
        .unwrap_or_else(|_| ts.to_string())
}

pub fn ago(secs: i64) -> String {
    match secs {
        s if s < 90 => "gerade eben".into(),
        s if s < 5400 => format!("vor {} min", s / 60),
        s if s < 2 * 86400 => format!("vor {} h", s / 3600),
        s => format!("vor {} Tagen", s / 86400),
    }
}

/// Asks the shop's health.php. `url` is the shop's address (e.g. https://www.mirras-printlab.de),
/// `sandbox` the eBay that Layra uses, if any. The shop has its own keys and has to use the same.
pub async fn check_shop(url: &str, last_seen: Option<String>, sandbox: Option<bool>) -> System {
    let seen = last_seen.as_deref().and_then(age_secs).map(|s| format!("Letzte Anfrage des Shops an Layra: {}.", ago(s)));
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() {
        return match last_seen.as_deref().and_then(age_secs) {
            Some(s) if s < SHOP_SEEN => sys("shop", "Shop", "ok", format!("meldet sich ({})", ago(s)),
                format!("{} Für eine echte Erreichbarkeitsprüfung die Shop-Adresse unter Einstellungen → Shop-Anbindung eintragen.", seen.unwrap_or_default())),
            _ => sys("shop", "Shop", "off", "nicht eingerichtet", "Shop-Adresse unter Einstellungen → Shop-Anbindung eintragen, dann prüft Layra, ob der Shop erreichbar ist."),
        };
    }
    let health = format!("{url}/health.php");
    let client = reqwest::Client::builder().timeout(Duration::from_secs(5)).build().unwrap_or_default();
    let t0 = Instant::now();
    let r = client.get(&health).header("Accept", "application/json").send().await;
    let ms = t0.elapsed().as_millis();
    let seen = seen.map(|s| format!(" {s}")).unwrap_or_default();
    let r = match r {
        Ok(r) => r,
        Err(e) => {
            let why = if e.is_timeout() { "keine Antwort nach 5 s".to_string() } else { e.to_string() };
            return sys("shop", "Shop", "bad", "nicht erreichbar", format!("{health}: {why}.{seen}"));
        }
    };
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if !status.is_success() || v.get("status").and_then(Value::as_str) != Some("ok") {
        return sys("shop", "Shop", "bad", "Fehler", format!("{health} antwortet mit HTTP {}.{seen}", status.as_u16()));
    }
    let mut notes = vec![format!("{health} antwortet in {ms} ms.")];
    let mut level = "ok";
    let mut text = "online".to_string();
    let demo = v.get("demo").and_then(Value::as_bool) == Some(true);
    if demo {
        notes.push("Shop zeigt Beispielartikel (weder Layra noch eBay angebunden).".into());
    }
    if let Some(e) = v.get("ebay").filter(|_| !demo) {
        let items = e.get("items").and_then(Value::as_u64).unwrap_or(0);
        match e.get("updated").and_then(Value::as_i64) {
            Some(ts) => {
                let s = chrono::Utc::now().timestamp() - ts;
                notes.push(format!("Artikel abgeglichen {} ({items} Artikel).", ago(s)));
                if e.get("ok").and_then(Value::as_bool) == Some(false) || s > 3 * 3600 {
                    level = "warn";
                    text = "online, Artikel-Abgleich hängt".into();
                }
            }
            None => notes.push("Artikel noch nie abgeglichen.".into()),
        }
        let shop = e.get("sandbox").and_then(Value::as_bool);
        if shop.is_some() && sandbox.is_some() && shop != sandbox {
            level = "warn";
            text = "online, anderes eBay".into();
            notes.push(if shop == Some(true) {
                "Der Shop arbeitet noch mit der eBay-Sandbox, Layra schon mit dem echten eBay. Trag in der config.php des Shops unter ebay ein: environment live, App ID und Cert ID aus dem Production-Satz und deinen Verkäufernamen.".into()
            } else {
                "Der Shop arbeitet mit dem echten eBay, Layra mit der Sandbox.".into()
            });
        }
    }
    if let Some(l) = v.get("layra").and_then(Value::as_str) {
        notes.push(
            match l {
                "online" => "Der Shop erreicht Layra.",
                "off" => "Im Shop ist Layra nicht eingeschaltet (config.php).",
                "token" => "Der Shop erreicht Layra, aber der Token wird abgelehnt.",
                _ => "Der Shop erreicht Layra nicht.",
            }
            .into(),
        );
        if l != "online" {
            level = "warn";
            text = "online, Layra-Anbindung gestört".into();
        }
    }
    if !seen.is_empty() {
        notes.push(seen.trim().to_string());
    }
    sys("shop", "Shop", level, text, notes.join(" "))
}

async fn shop(db: &Db) -> System {
    let url = db.shop_settings().url;
    if let Ok(c) = SHOP.lock() {
        if let Some((at, u, s)) = c.as_ref() {
            if *u == url && at.elapsed() < SHOP_TTL {
                return s.clone();
            }
        }
    }
    let e = db.ebay_settings();
    let s = check_shop(&url, shop_last_seen(db), e.has_keys().then_some(e.sandbox)).await;
    if let Ok(mut c) = SHOP.lock() {
        *c = Some((Instant::now(), url, s.clone()));
    }
    s
}

// ---------- eBay ----------

static EBAY: Mutex<Option<(Instant, String, System)>> = Mutex::new(None);
/// Error of the last background sync (orders/articles), cleared on success.
static EBAY_SYNC_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn ebay_sync_result(err: Option<String>) {
    if let Ok(mut e) = EBAY_SYNC_ERROR.lock() {
        *e = err;
    }
}

/// Status from the settings alone, without asking eBay. `None` = connected and not expired.
pub fn ebay_offline(s: &EbaySettings) -> Option<System> {
    let env = if s.sandbox { " (Sandbox)" } else { "" };
    if !s.has_keys() {
        return Some(sys("ebay", "eBay", "off", "nicht eingerichtet", "App ID, Cert ID und RuName unter Einstellungen → eBay eintragen."));
    }
    if !s.connected() {
        return Some(sys("ebay", "eBay", "bad", "nicht verbunden", format!("Schlüssel sind eingetragen{env}, aber Layra ist nicht mit dem eBay-Konto verbunden: Einstellungen → eBay → Mit eBay verbinden.")));
    }
    if let Some(left) = age_secs(&s.refresh_expires).map(|a| -a) {
        if left <= 0 {
            return Some(sys("ebay", "eBay", "bad", "Verbindung abgelaufen", format!("Die Freigabe des eBay-Kontos ist am {} abgelaufen. Einstellungen → eBay → Trennen, dann neu verbinden.", local(&s.refresh_expires))));
        }
    }
    None
}

async fn ebay(db: &Db) -> System {
    let s = db.ebay_settings();
    if let Some(off) = ebay_offline(&s) {
        return off;
    }
    let key = format!("{}|{}|{}", s.refresh_expires, s.client_id, s.sandbox);
    let cached = EBAY.lock().ok().and_then(|c| c.as_ref().filter(|(at, k, _)| *k == key && at.elapsed() < EBAY_TTL).map(|c| c.2.clone()));
    let base = match cached {
        Some(c) => c,
        None => {
            let env = if s.sandbox { " (Sandbox)" } else { "" };
            let r = match crate::ebay::access_token(&s).await {
                Err(e) => sys("ebay", "eBay", "bad", "Anmeldung fehlgeschlagen", format!("eBay nimmt die gespeicherte Freigabe nicht an{env}: {e}")),
                Ok(_) => {
                    let days = age_secs(&s.refresh_expires).map(|a| -a / 86400).unwrap_or(9999);
                    let until = local(&s.refresh_expires);
                    if days < EBAY_WARN_DAYS {
                        sys("ebay", "eBay", "warn", format!("läuft in {days} Tagen ab"), format!("Verbunden{env}, die Freigabe läuft am {until} ab. Rechtzeitig unter Einstellungen → eBay trennen und neu verbinden."))
                    } else {
                        sys("ebay", "eBay", "ok", "verbunden", format!("Konto verbunden{env}, Freigabe gültig bis {until}."))
                    }
                }
            };
            if let Ok(mut c) = EBAY.lock() {
                *c = Some((Instant::now(), key, r.clone()));
            }
            r
        }
    };
    let mut out = base;
    if let Some(checked) = db.setting("ebay_orders_checked").as_deref().and_then(age_secs) {
        out.detail.push_str(&format!(" Bestellungen zuletzt abgeholt {}.", ago(checked)));
    }
    if let Some(e) = EBAY_SYNC_ERROR.lock().ok().and_then(|e| e.clone()) {
        if out.level == "ok" {
            out.level = "warn";
            out.text = "verbunden, Abgleich gestört".into();
        }
        out.detail.push_str(&format!(" Letzter Abgleich fehlgeschlagen: {e}"));
    }
    out
}

// ---------- Etsy ----------

static ETSY: Mutex<Option<(Instant, String, System)>> = Mutex::new(None);
static ETSY_SYNC_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn etsy_sync_result(err: Option<String>) {
    if let Ok(mut e) = ETSY_SYNC_ERROR.lock() {
        *e = err;
    }
}

async fn etsy(db: &Db) -> System {
    let s = db.etsy_settings();
    if s.keystring.trim().is_empty() {
        return sys("etsy", "Etsy", "off", "nicht eingerichtet", "API-Key (Keystring), Shared Secret und Callback-URL unter Einstellungen → Etsy eintragen.");
    }
    if !s.connected() {
        return sys("etsy", "Etsy", "bad", "nicht verbunden", "Schlüssel sind eingetragen, aber Layra ist nicht mit dem Etsy-Shop verbunden: Einstellungen → Etsy → Mit Etsy verbinden.");
    }
    let key = format!("{}|{}", s.keystring, s.shop_id);
    let cached = ETSY.lock().ok().and_then(|c| c.as_ref().filter(|(at, k, _)| *k == key && at.elapsed() < EBAY_TTL).map(|c| c.2.clone()));
    let mut out = match cached {
        Some(c) => c,
        None => {
            let shop = if s.shop_name.is_empty() { String::new() } else { format!(" mit Shop {}", s.shop_name) };
            let r = match crate::etsy::access_token(db).await {
                Err(e) => sys("etsy", "Etsy", "bad", "Anmeldung fehlgeschlagen", format!("Etsy nimmt die gespeicherte Freigabe nicht an: {e}")),
                Ok(_) => {
                    // the refresh token is renewed with every token refresh (at least hourly while Layra polls)
                    let s = db.etsy_settings();
                    let until = if s.refresh_expires.is_empty() { String::new() } else { format!(", gültig bis {}", local(&s.refresh_expires)) };
                    sys("etsy", "Etsy", "ok", "verbunden", format!("Shop verbunden{shop}. Layra erneuert die Freigabe bei jedem Abgleich selbst{until}."))
                }
            };
            if let Ok(mut c) = ETSY.lock() {
                *c = Some((Instant::now(), key, r.clone()));
            }
            r
        }
    };
    if let Some(checked) = db.setting("etsy_orders_checked").as_deref().and_then(age_secs) {
        out.detail.push_str(&format!(" Bestellungen zuletzt abgeholt {}.", ago(checked)));
    }
    if let Some(e) = ETSY_SYNC_ERROR.lock().ok().and_then(|e| e.clone()) {
        if out.level == "ok" {
            out.level = "warn";
            out.text = "verbunden, Abgleich gestört".into();
        }
        out.detail.push_str(&format!(" Letzter Abgleich fehlgeschlagen: {e}"));
    }
    out
}

/// Status of all systems for GET /api/status. `fresh` checks shop and eBay again right away.
pub async fn all(db: &Db, fresh: bool) -> Vec<System> {
    if fresh {
        if let Ok(mut c) = SHOP.lock() {
            *c = None;
        }
        if let Ok(mut c) = EBAY.lock() {
            *c = None;
        }
        if let Ok(mut c) = ETSY.lock() {
            *c = None;
        }
    }
    let (shop, ebay, etsy) = tokio::join!(shop(db), ebay(db), etsy(db));
    [mqtt(), shop, ebay, etsy, crate::inbox::status(db), crate::backup::status(db)].into_iter().chain(tasks()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Json;
    use serde_json::json;

    async fn serve(body: Value) -> String {
        let app = axum::Router::new().route("/health.php", get(move || { let b = body.clone(); async move { Json(b) } }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        format!("http://{addr}/")
    }

    #[tokio::test]
    async fn shop_online_and_offline() {
        let now = chrono::Utc::now().timestamp();
        let url = serve(json!({ "status": "ok", "demo": false, "ebay": { "updated": now - 600, "items": 7, "ok": true }, "layra": "online" })).await;
        let s = check_shop(&url, None, None).await;
        assert_eq!(s.level, "ok", "{s:?}");
        assert!(s.detail.contains("7 Artikel"), "{}", s.detail);

        let url = serve(json!({ "status": "ok", "ebay": { "updated": now - 5 * 3600, "items": 3, "ok": true }, "layra": "online" })).await;
        assert_eq!(check_shop(&url, None, None).await.level, "warn", "stale eBay data");
        let url = serve(json!({ "status": "ok", "layra": "offline" })).await;
        assert_eq!(check_shop(&url, None, None).await.level, "warn", "shop can't reach Layra");

        let url = serve(json!({ "status": "ok", "ebay": { "updated": now - 600, "items": 0, "ok": false, "sandbox": true }, "layra": "online" })).await;
        let s = check_shop(&url, None, Some(false)).await;
        assert_eq!((s.level, s.text.as_str()), ("warn", "online, anderes eBay"));
        assert!(s.detail.contains("Der Shop arbeitet noch mit der eBay-Sandbox"), "{}", s.detail);
        for same in [Some(true), None] {
            assert_eq!(check_shop(&url, None, same).await.text, "online, Artikel-Abgleich hängt");
        }

        let s = check_shop("http://127.0.0.1:9", None, None).await;
        assert_eq!((s.level, s.text.as_str()), ("bad", "nicht erreichbar"));
        assert_eq!(check_shop("", None, None).await.level, "off");
        assert_eq!(check_shop("", Some(crate::db::now()), None).await.level, "ok", "token used recently");
    }

    #[test]
    fn ebay_states_without_network() {
        let mut s = EbaySettings::default();
        assert_eq!(ebay_offline(&s).unwrap().level, "off");
        s.client_id = "a".into();
        s.client_secret = "b".into();
        s.ru_name = "c".into();
        assert_eq!(ebay_offline(&s).unwrap().text, "nicht verbunden");
        s.refresh_token = "rt".into();
        s.refresh_expires = "2020-01-01T00:00:00Z".into();
        assert_eq!(ebay_offline(&s).unwrap().text, "Verbindung abgelaufen");
        s.refresh_expires = (chrono::Utc::now() + chrono::Duration::days(400)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        assert!(ebay_offline(&s).is_none());
    }
}
