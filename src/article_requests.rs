//! Requests from the shop for an article that is only offered on request. They are no orders:
//! when the owner confirms one, the article goes to eBay (see `shop_articles`) and the customer
//! gets the link by mail. The order comes with the purchase, as for every article on eBay.

use crate::db::{now, Db, DbResult};
use crate::invoice::money;
use crate::mail::{greet, sign_off, Draft, Mail};
use crate::orders::{round2, Order, Product};
use crate::shop::{clean_line, clean_text};
use crate::shop_articles::{end_of, parse, put_online, stamp, stays, DAYS, MAX_QUANTITY};
use crate::sql::{params, OptionalExtension, Row};
use crate::variants::Variant;
use crate::workflow::Todo;
use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS article_requests (
    id           INTEGER PRIMARY KEY,
    created      TEXT NOT NULL,
    product_id   INTEGER NOT NULL,
    variant_id   INTEGER NOT NULL DEFAULT 0,
    title        TEXT NOT NULL,
    choice       TEXT NOT NULL DEFAULT '',
    custom_color INTEGER NOT NULL DEFAULT 0,
    quantity     INTEGER NOT NULL DEFAULT 1,
    name         TEXT NOT NULL DEFAULT '',
    email        TEXT NOT NULL,
    message      TEXT NOT NULL DEFAULT '',
    language     TEXT NOT NULL DEFAULT 'de',
    reference    TEXT NOT NULL DEFAULT '',
    status       TEXT NOT NULL DEFAULT 'neu',
    asked        TEXT NOT NULL DEFAULT '',
    answered     TEXT NOT NULL DEFAULT ''
);
"#;

const NEW: &str = "neu";
const CONFIRMED: &str = "bestaetigt";
const DECLINED: &str = "abgesagt";

/// Two clicks must not send two mails.
static ANSWERING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug, Serialize)]
pub struct ArticleRequest {
    pub id: i64,
    pub created: String,
    pub product_id: i64,
    /// 0 without variants.
    pub variant_id: i64,
    /// Name of the article and "Farbe: Rot" at the time of the request.
    pub title: String,
    pub choice: String,
    /// The customer wants another color, it is in the message. `variant_id` is what has to be
    /// chosen on eBay for it.
    pub custom_color: bool,
    pub quantity: i64,
    /// May be empty.
    pub name: String,
    pub email: String,
    pub message: String,
    pub language: String,
    /// "neu", "bestaetigt" or "abgesagt".
    pub status: String,
    /// When the owner last asked something back.
    pub asked: String,
    pub answered: String,
}

const COLS: &str = "id, created, product_id, variant_id, title, choice, custom_color, quantity, name, email, message, language, status, asked, answered";

fn row(r: &Row) -> crate::sql::Result<ArticleRequest> {
    Ok(ArticleRequest {
        id: r.get(0)?,
        created: r.get(1)?,
        product_id: r.get(2)?,
        variant_id: r.get(3)?,
        title: r.get(4)?,
        choice: r.get(5)?,
        custom_color: r.get::<_, i64>(6)? != 0,
        quantity: r.get(7)?,
        name: r.get(8)?,
        email: r.get(9)?,
        message: r.get(10)?,
        language: r.get(11)?,
        status: r.get(12)?,
        asked: r.get(13)?,
        answered: r.get(14)?,
    })
}

impl ArticleRequest {
    fn english(&self) -> bool {
        self.language == "en"
    }

    /// "Farbe: Rot", or for a color of the customer's own "Wunschfarbe, Größe: M".
    fn wanted(&self, attrs: &[String]) -> String {
        if !self.custom_color {
            return self.choice.clone();
        }
        let color = crate::shop_articles::color_attr(attrs).map(|a| format!("{a}: "));
        let own = if self.english() { "custom colour" } else { "Wunschfarbe" };
        let rest = self.choice.split(", ").filter(|p| !p.is_empty() && !color.as_ref().is_some_and(|c| p.starts_with(c.as_str())));
        std::iter::once(own).chain(rest).collect::<Vec<_>>().join(", ")
    }
}

impl Db {
    fn article_requests(&self) -> DbResult<Vec<ArticleRequest>> {
        self.once("article_requests", "", || {
            let rows = self.c().query_all(&format!("SELECT {COLS} FROM article_requests ORDER BY created, id"), []).map_err(err)?;
            rows.iter().map(|r| row(r).map_err(err)).collect()
        })
    }

    fn article_request(&self, id: i64) -> DbResult<ArticleRequest> {
        self.c()
            .query_row(&format!("SELECT {COLS} FROM article_requests WHERE id = ?1"), params![id], row)
            .optional()
            .map_err(err)?
            .ok_or_else(|| "Die Anfrage gibt es nicht mehr".into())
    }

    fn set_request_status(&self, id: i64, status: &str) -> DbResult<()> {
        self.c().execute("UPDATE article_requests SET status = ?2, answered = ?3 WHERE id = ?1", params![id, status, now()]).map_err(err)?;
        Ok(())
    }
}

// ---------- from the shop ----------

#[derive(Clone, Deserialize, Default)]
#[serde(default)]
pub struct RequestInput {
    pub product_id: i64,
    pub variant_id: Option<i64>,
    /// Another color than the ones on offer. `variant_id` is one with the other properties.
    pub custom_color: bool,
    pub quantity: i64,
    pub name: String,
    pub email: String,
    pub message: String,
    pub language: String,
    pub reference: String,
}

/// Article and variant as they are now.
fn ware(db: &Db, product_id: i64, variant_id: Option<i64>) -> DbResult<(Product, Option<Variant>)> {
    let p = db.product(product_id)?.filter(|p| p.on_request && !p.archived).ok_or("Den Artikel gibt es im Shop nicht mehr")?;
    let variants = db.variants(p.id)?;
    let variant = match variant_id {
        Some(v) => Some(variants.into_iter().find(|x| x.id == v).ok_or("Die Variante gibt es nicht mehr")?),
        None if !variants.is_empty() => return Err("Die Variante fehlt".into()),
        None => None,
    };
    if variant.as_ref().map_or(p.price, |v| v.price_or(p.price)) <= 0.0 {
        return Err("Der Artikel hat noch keinen Preis".into());
    }
    Ok((p, variant))
}

/// Stores a request. The second value is false if it was there already (sent twice).
pub fn create(db: &Db, r: &RequestInput) -> DbResult<(ArticleRequest, bool)> {
    let (email, message, reference) = (r.email.trim(), clean_text(&r.message, 5000), clean_line(&r.reference, 60));
    if email.len() > 254 || email.parse::<lettre::Address>().is_err() {
        return Err("Die E-Mail-Adresse des Kunden fehlt oder ist ungültig".into());
    }
    if !(1..=MAX_QUANTITY).contains(&r.quantity) {
        return Err(format!("Es lassen sich 1 bis {MAX_QUANTITY} Stück anfragen"));
    }
    let (p, variant) = ware(db, r.product_id, r.variant_id)?;
    let attrs = db.variant_attrs(p.id);
    if r.custom_color && (variant.is_none() || crate::shop_articles::color_attr(&attrs).is_none()) {
        return Err("Den Artikel gibt es nicht in einer Wunschfarbe".into());
    }
    if r.custom_color && message.trim().is_empty() {
        return Err("Bei einer Wunschfarbe fehlt die Nachricht".into());
    }
    let known: Option<i64> = if reference.is_empty() {
        None
    } else {
        db.c().query_row("SELECT id FROM article_requests WHERE reference = ?1", params![reference], |r| r.get(0)).optional().map_err(err)?
    };
    if let Some(id) = known {
        return Ok((db.article_request(id)?, false));
    }
    let id = {
        let c = db.c();
        c.execute(
            "INSERT INTO article_requests (created, product_id, variant_id, title, choice, custom_color, quantity, name, email, message, language, reference)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                now(),
                p.id,
                variant.as_ref().map_or(0, |v| v.id),
                p.name,
                variant.as_ref().map(|v| v.label(&attrs)).unwrap_or_default(),
                r.custom_color as i64,
                r.quantity,
                clean_line(&r.name, 120),
                email,
                message.trim(),
                if r.language == "en" { "en" } else { "de" },
                reference
            ],
        )
        .map_err(err)?;
        c.last_insert_rowid()
    };
    Ok((db.article_request(id)?, true))
}

/// Tells customer and owner about a new request.
pub async fn notify(db: &Db, r: &ArticleRequest, customer: bool, owner: bool) {
    let (Ok(confirmation), Ok(notice)) = (confirmation(db, r), notification(db, r)) else { return };
    if customer {
        let _ = send(db, r, "bestaetigung", confirmation).await;
    }
    if owner {
        let to = db.mail_settings().owner_email_or_from();
        let m = Mail { to, subject: notice.subject, body: notice.body, reply_to: Some(r.email.clone()), attachments: Vec::new(), to_customer: false, answers: None };
        let _ = crate::mail::send_logged(db, None, "anfrage", m).await;
    }
}

async fn send(db: &Db, r: &ArticleRequest, kind: &str, d: Draft) -> DbResult<()> {
    let m = Mail { to: r.email.clone(), subject: d.subject, body: d.body, reply_to: None, attachments: Vec::new(), to_customer: true, answers: None };
    crate::mail::send_logged(db, None, kind, m).await
}

// ---------- texts ----------

struct Price {
    goods: f64,
    /// More pieces cost more shipping, as on eBay.
    shipping: f64,
}

fn price(db: &Db, r: &ArticleRequest) -> DbResult<Price> {
    let (p, variant) = ware(db, r.product_id, Some(r.variant_id).filter(|v| *v > 0))?;
    let method = p.shipping_id.map(|s| db.shipping_method(s)).transpose()?.flatten();
    let shipping = method.filter(|m| m.price > 0.0).map_or(0.0, |m| round2(m.price + m.extra_price * (r.quantity - 1) as f64));
    Ok(Price { goods: round2(variant.map_or(p.price, |v| v.price_or(p.price)) * r.quantity as f64), shipping })
}

/// "2 × Halter, Farbe: Rot" with price, shipping and sum below.
fn sum(db: &Db, r: &ArticleRequest, english: bool) -> DbResult<String> {
    let p = price(db, r)?;
    let what = [r.title.clone(), r.wanted(&db.variant_attrs(r.product_id))].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
    let total = p.goods + p.shipping;
    Ok(if english {
        let shipping = if p.shipping > 0.0 { format!("Shipping: €{:.2}", p.shipping) } else { "Free shipping".into() };
        format!("{} × {what}\nPrice: €{:.2}\n{shipping}\nTotal: €{total:.2}", r.quantity, p.goods)
    } else {
        let shipping = if p.shipping > 0.0 { format!("Versand: {}", money(p.shipping)) } else { "Kostenloser Versand".into() };
        format!("{} × {what}\nPreis: {}\n{shipping}\nZusammen: {}", r.quantity, money(p.goods), money(total))
    })
}

/// To the customer right after the request.
fn confirmation(db: &Db, r: &ArticleRequest) -> DbResult<Draft> {
    let (c, en) = (db.company(), r.english());
    let quote = crate::mail::quoted_message(&r.message);
    let firm = crate::mail::company_name(&c, en);
    let (subject, thanks, message, next) = if en {
        (
            format!("Your request to {firm}: {}", r.title),
            "thank you for your request! This is what you asked for:",
            quote.map(|m| format!("Your message to us:\n{m}")),
            "We will have a look and then send you the link to buy it on eBay. Your request is not a purchase yet.",
        )
    } else {
        (
            format!("Deine Anfrage bei {firm}: {}", r.title),
            "vielen Dank für deine Anfrage! Das hast du angefragt:",
            quote.map(|m| format!("Deine Nachricht an uns:\n{m}")),
            "Wir sehen uns die Anfrage an und schicken dir dann den Link zum Kauf bei eBay. Mit der Anfrage hast du noch nichts gekauft.",
        )
    };
    let parts = [Some(greet(&r.name, en)), Some(thanks.into()), Some(sum(db, r, en)?), message, Some(next.into()), Some(sign_off(&c, en))];
    Ok(Draft { subject, body: parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n") })
}

fn who(r: &ArticleRequest) -> &str {
    if r.name.is_empty() { &r.email } else { &r.name }
}

/// To the owner.
fn notification(db: &Db, r: &ArticleRequest) -> DbResult<Draft> {
    let german = ArticleRequest { language: "de".into(), ..r.clone() };
    let link = db.mail_settings().page("#orders");
    let body = format!(
        "Jemand möchte einen Artikel aus dem Shop\n\n{}\n\nKunde: {}\nNachricht: {}\n\nBestätigst du die Anfrage, stellt Layra den Artikel bei eBay ein und schickt dem Kunden den Link zum Kaufen.\n{}",
        sum(db, &german, false)?,
        if r.name.is_empty() { r.email.clone() } else { format!("{} <{}>", r.name, r.email) },
        if r.message.is_empty() { "–" } else { &r.message },
        if link.is_empty() { "Du findest sie in Layra unter Aufträge.\n".to_string() } else { format!("{link}\n") },
    );
    Ok(Draft { subject: format!("Neue Artikelanfrage: {} ({})", r.title, who(r)), body })
}

/// The link to buy the article, with what has to be chosen there.
fn offer(db: &Db, r: &ArticleRequest, url: &str, ends: &str) -> DbResult<Draft> {
    let (c, en) = (db.company(), r.english());
    // eBay shows the end to the minute, the customer gets the last full day
    let until = parse(ends).map(|t| t.with_timezone(&Local).date_naive() - Duration::days(1));
    let choice = Some(r.choice.as_str()).filter(|s| !s.is_empty());
    let (subject, first, pick, color, last);
    if en {
        subject = format!("You can buy it now: {}", r.title);
        first = format!("your article is ready for you to buy on eBay:\n{url}");
        pick = match (choice, r.quantity > 1) {
            (None, false) => None,
            (None, true) => Some(format!("Please choose a quantity of {} there.", r.quantity)),
            (Some(c), false) => Some(format!("Please choose “{c}” there.")),
            (Some(c), true) => Some(format!("Please choose “{c}” and a quantity of {} there.", r.quantity)),
        };
        color = "We will print the article in the colour you asked for. eBay does not list it, so please name it again in the message to the seller when you buy.";
        last = until.map(|d| format!("The offer is online until {}.", d.format("%d %B %Y")));
    } else {
        subject = format!("Jetzt bei eBay: {}", r.title);
        first = format!("du kannst deinen Artikel jetzt bei eBay kaufen:\n{url}");
        pick = match (choice, r.quantity > 1) {
            (None, false) => None,
            (None, true) => Some(format!("Wähl dort bitte {} Stück.", r.quantity)),
            (Some(c), false) => Some(format!("Wähl dort bitte „{c}“.")),
            (Some(c), true) => Some(format!("Wähl dort bitte „{c}“ und {} Stück.", r.quantity)),
        };
        color = "Wir drucken den Artikel in deiner Wunschfarbe. Bei eBay steht sie nicht zur Auswahl, nenn sie uns deshalb beim Kauf bitte noch einmal in der Nachricht an den Verkäufer.";
        last = until.map(|d| format!("Das Angebot ist bis zum {} online.", d.format("%d.%m.%Y")));
    }
    let color = r.custom_color.then(|| color.to_string());
    let parts = [Some(greet(&r.name, en)), Some(first), Some(sum(db, r, en)?), pick, color, last, Some(sign_off(&c, en))];
    Ok(Draft { subject, body: parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n") })
}

/// Suggested text for a question ("rueckfrage") or a refusal ("absage").
pub fn message(db: &Db, id: i64, kind: &str) -> DbResult<Value> {
    let r = db.article_request(id)?;
    let (c, en, t) = (db.company(), r.english(), &r.title);
    let (subject, parts) = match (kind, en) {
        ("absage", true) => (
            format!("Your request: {t}"),
            vec![format!("thank you for your request for “{t}”. Unfortunately we cannot offer it at the moment."), "If you like another article in our shop, feel free to send us a new request.".into()],
        ),
        ("absage", false) => (
            format!("Deine Anfrage: {t}"),
            vec![format!("danke für deine Anfrage zu „{t}“. Leider können wir dir den Artikel gerade nicht anbieten."), "Wenn dir etwas anderes aus unserem Shop gefällt, schick uns gern eine neue Anfrage.".into()],
        ),
        ("rueckfrage", true) => (
            format!("A question about your request: {t}"),
            vec![format!("thank you for your request for “{t}”. Before we can send you the link to buy it, we have a question:"), String::new(), "Simply reply to this email.".into()],
        ),
        ("rueckfrage", false) => (
            format!("Rückfrage zu deiner Anfrage: {t}"),
            vec![format!("danke für deine Anfrage zu „{t}“. Bevor wir dir den Link zum Kaufen schicken können, haben wir noch eine Frage:"), String::new(), "Antworte einfach auf diese E-Mail.".into()],
        ),
        _ => return Err("Unbekannte Nachricht".into()),
    };
    let body = std::iter::once(greet(&r.name, en)).chain(parts).chain([sign_off(&c, en)]).collect::<Vec<_>>().join("\n\n");
    Ok(json!({ "to": r.email, "subject": subject, "body": body }))
}

// ---------- the owner answers ----------

fn open(db: &Db, id: i64) -> DbResult<ArticleRequest> {
    let r = db.article_request(id)?;
    if r.status != NEW {
        return Err("Die Anfrage ist schon beantwortet, lade die Seite neu".into());
    }
    Ok(r)
}

/// Puts the article on eBay, or keeps the listing that is there, and sends the link to the
/// customer. Returns the link.
pub async fn confirm(db: &Db, id: i64) -> DbResult<String> {
    let _guard = ANSWERING.lock().await;
    let r = open(db, id)?;
    ware(db, r.product_id, Some(r.variant_id).filter(|v| *v > 0))?;
    // first what can be told without paying a fee
    if !db.mail_settings().configured() {
        return Err("Richte zuerst unter Einstellungen → E-Mail dein E-Mail-Konto ein, sonst bekommt der Kunde den Link nicht.".into());
    }
    if !db.ebay_settings().connected() {
        return Err("Verbinde zuerst unter Einstellungen → eBay dein Konto.".into());
    }
    let e = put_online(db, r.product_id, r.quantity).await?;
    let d = offer(db, &r, &e.url, &e.ends)?;
    send(db, &r, "angebot", d).await.map_err(|e| format!("Der Artikel steht bei eBay, aber die E-Mail ging nicht raus: {e}"))?;
    db.set_request_status(id, CONFIRMED)?;
    Ok(e.url)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Answer {
    /// "rueckfrage" or "absage".
    pub kind: String,
    /// False: say no without a mail.
    pub mail: bool,
    pub to: String,
    pub subject: String,
    pub body: String,
}

pub async fn answer(db: &Db, id: i64, a: &Answer) -> DbResult<()> {
    let _guard = ANSWERING.lock().await;
    let r = open(db, id)?;
    let decline = match a.kind.as_str() {
        "absage" => true,
        "rueckfrage" if a.mail => false,
        _ => return Err("Unbekannte Nachricht".into()),
    };
    if a.mail {
        let to = a.to.trim();
        if a.subject.trim().is_empty() || a.body.trim().is_empty() {
            return Err("Betreff oder Text fehlt".into());
        }
        let r = ArticleRequest { email: if to.is_empty() { r.email.clone() } else { to.to_string() }, ..r };
        send(db, &r, &a.kind, Draft { subject: clean_line(&a.subject, 200), body: a.body.clone() }).await?;
    }
    if decline {
        return db.set_request_status(id, DECLINED);
    }
    db.c().execute("UPDATE article_requests SET asked = ?2 WHERE id = ?1", params![id, now()]).map_err(err)?;
    Ok(())
}

// ---------- in Layra ----------

/// For the page "Aufträge": requests that wait, and the ones answered in the last weeks.
pub fn overview(db: &Db) -> DbResult<Value> {
    let since = stamp(Utc::now() - Duration::days(DAYS));
    let day = |t: DateTime<Utc>| t.with_timezone(&Local).date_naive().to_string();
    let (mut waiting, mut answered) = (Vec::new(), Vec::new());
    for r in db.article_requests()?.into_iter().filter(|r| r.status == NEW || r.answered >= since) {
        let price = price(db, &r);
        let e = db.ebay_product(r.product_id)?;
        let online = e.as_ref().filter(|e| stays(e));
        let mut v = json!(r);
        v["wanted"] = json!(ArticleRequest { language: "de".into(), ..r.clone() }.wanted(&db.variant_attrs(r.product_id)));
        v["images"] = json!(db.product_images(r.product_id)?.iter().map(|i| i.id).collect::<Vec<_>>());
        v["model"] = json!(db.product_model(r.product_id)?.is_some());
        v["online"] = json!(online.is_some());
        v["ends"] = json!(match online {
            Some(e) => parse(&e.ends).map(day),
            None => Some(day(end_of(Utc::now()))),
        });
        v["url"] = json!(online.map(|e| e.url.as_str()));
        match price {
            Ok(p) => (v["price"], v["shipping"]) = (json!(p.goods), json!(p.shipping)),
            Err(e) => v["problem"] = json!(e),
        }
        if r.status == NEW { &mut waiting } else { &mut answered }.push(v);
    }
    answered.reverse();
    Ok(json!({ "waiting": waiting, "answered": answered, "mail_ready": db.mail_settings().configured(), "ebay_ready": db.ebay_settings().connected() }))
}

pub fn todo(db: &Db) -> DbResult<Vec<Todo>> {
    let list = db.article_requests()?.into_iter().filter(|r| r.status == NEW);
    Ok(list
        .map(|r| Todo {
            request_id: Some(r.id),
            key: "artikelanfrage",
            title: "Artikelanfrage beantworten",
            hint: if !r.asked.is_empty() {
                "Du hast eine Rückfrage gestellt.".into()
            } else if r.custom_color {
                "Der Kunde möchte eine Wunschfarbe.".into()
            } else {
                "Bestätigst du sie, geht der Artikel zu eBay.".into()
            },
            customer: who(&r).to_string(),
            name: r.title,
            source: "shop".into(),
            ..Default::default()
        })
        .collect())
}

/// Requests for a color of the customer's own that may belong to this purchase: eBay does not know
/// about the color, only the variant the customer was sent to.
pub fn wishes(db: &Db, o: &Order) -> DbResult<Vec<ArticleRequest>> {
    if o.source != "ebay" || matches!(o.status.as_str(), "abgerechnet" | "storniert") {
        return Ok(Vec::new());
    }
    let mut list = db.article_requests()?;
    list.retain(|r| {
        let late = parse(&r.answered).is_none_or(|t| parse(&o.created).is_none_or(|c| c - t > Duration::days(DAYS)));
        r.custom_color && r.status == CONFIRMED && r.answered <= o.created && !late
    });
    if list.is_empty() {
        return Ok(list);
    }
    let bought: Vec<_> = db.items(o.id)?.iter().map(|i| (i.product_id, i.variant_id)).collect();
    list.retain(|r| {
        let ware = db.single((r.product_id, Some(r.variant_id))).map_or((r.product_id, Some(r.variant_id)), |s| s.0);
        bought.contains(&(Some(ware.0), ware.1))
    });
    Ok(list)
}

/// Deletes old requests, the privacy policy of the shop promises that.
pub fn clean_up(db: &Db, now: DateTime<Utc>) -> DbResult<usize> {
    let days = db.automation().delete_requests_after;
    if days == 0 {
        return Ok(0);
    }
    let before = stamp(now - Duration::days(days.max(crate::retention::MIN_DAYS) as i64));
    let n = db.c().execute("DELETE FROM article_requests WHERE created < ?1", params![before]).map_err(err)?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{plain, smtp, use_port};
    use crate::quotes::tests::{connected, ebay};
    use crate::shop_articles::{catalog, end_due, image, settle, tests::article};
    use crate::variants::{VariantInput, VariantsInput};

    fn ask(p: i64, quantity: i64) -> RequestInput {
        RequestInput { product_id: p, quantity, email: "max@example.org".into(), message: "Geht das bis Montag?".into(), ..Default::default() }
    }

    #[tokio::test]
    async fn confirmed_request_puts_the_article_on_ebay_for_28_days() {
        let (_guard, api) = ebay().await;
        let db = connected();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        let p = article(&db);
        let shown = catalog(&db).unwrap()["items"][0].clone();
        assert_eq!((&shown["title"], &shown["price"], &shown["shipping"], &shown["ebay_url"]), (&json!("Kabelhalter"), &json!(6.5), &json!(4.0), &Value::Null));
        assert_eq!(shown["custom_color"], Value::Null, "no colors to choose from");
        assert!(image(&db, p, shown["images"][0].as_str().unwrap()).await.unwrap().is_some());

        for bad in [ask(p, 0), ask(p, 51), ask(p + 1, 1), RequestInput { email: "x".into(), ..ask(p, 1) }, RequestInput { variant_id: Some(1), ..ask(p, 1) }, RequestInput { custom_color: true, ..ask(p, 1) }] {
            assert!(create(&db, &bad).is_err());
        }
        let twice = RequestInput { reference: "r1".into(), ..ask(p, 2) };
        let (r, new) = create(&db, &twice).unwrap();
        assert!(new && !create(&db, &twice).unwrap().1);
        assert!(api.lock().unwrap().0.is_empty(), "nothing on eBay before the owner says so");
        let list = overview(&db).unwrap();
        assert_eq!((&list["waiting"][0]["price"], &list["waiting"][0]["shipping"]), (&json!(13.0), &json!(5.0)), "two pieces cost more shipping");
        assert_eq!(crate::workflow::todo(&db).unwrap()[0].request_id, Some(r.id));
        notify(&db, &r, true, true).await;
        let (first, second) = (plain(&rx.recv().await.unwrap()), plain(&rx.recv().await.unwrap()));
        assert!(first.contains("Hallo,") && first.contains("2 × Kabelhalter\nPreis: 13,00 €") && first.contains("Zusammen: 18,00 €"), "{first}");
        assert!(second.contains("Geht das bis Montag?") && second.contains("max@example.org"), "{second}");

        assert_eq!(confirm(&db, r.id).await.unwrap(), "https://www.ebay.de/itm/777");
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("https://www.ebay.de/itm/777") && mail.contains("Wähl dort bitte 2 Stück."), "{mail}");
        assert!(db.orders().unwrap().is_empty() && crate::workflow::todo(&db).unwrap().is_empty(), "the order comes with the purchase");
        assert!(confirm(&db, r.id).await.is_err(), "only once");
        let e = db.ebay_product(p).unwrap().unwrap();
        let left = parse(&e.ends).unwrap() - Utc::now();
        assert!(e.enabled && e.on_demand == 2 && left < Duration::days(DAYS) && left > Duration::days(DAYS - 1));
        assert_eq!(catalog(&db).unwrap()["items"][0]["ebay_url"], json!("https://www.ebay.de/itm/777"));

        // the next customer gets the same listing with the same end, it is paid already
        let next = || create(&db, &ask(p, 1)).unwrap().0.id;
        api.lock().unwrap().0.clear();
        confirm(&db, next()).await.unwrap();
        assert_eq!(db.ebay_product(p).unwrap().unwrap().ends, e.ends);
        assert!(!api.lock().unwrap().0.iter().any(|c| c.ends_with("/publish")));

        // saving the article keeps the end, afterwards it leaves eBay and does not come back
        settle(&db, p).unwrap();
        assert_eq!(end_due(&db).await.unwrap(), 0);
        db.set_ebay_end(p, true, "2020-01-01T00:00:00Z").unwrap();
        assert_eq!(end_due(&db).await.unwrap(), 1);
        assert!(api.lock().unwrap().0.iter().any(|c| c.ends_with("/offer/O1/withdraw")));
        let e = db.ebay_product(p).unwrap().unwrap();
        assert_eq!((e.enabled, e.status.as_str(), e.ends.as_str()), (false, "beendet", ""));
        api.lock().unwrap().0.clear();
        crate::ebay_products::refresh_all(&db).await.unwrap();
        assert!(!api.lock().unwrap().0.iter().any(|c| c.ends_with("/publish")));
        assert_eq!(catalog(&db).unwrap()["items"][0]["ebay_url"], Value::Null, "to be asked for again");

        // hardly any time left: the next customer gets a new listing
        confirm(&db, next()).await.unwrap();
        db.set_ebay_end(p, true, &stamp(Utc::now() + Duration::days(1))).unwrap();
        api.lock().unwrap().0.clear();
        confirm(&db, next()).await.unwrap();
        let calls = api.lock().unwrap().0.clone();
        assert!(calls.iter().any(|c| c.ends_with("/withdraw")) && calls.iter().any(|c| c.ends_with("/publish")));
    }

    #[test]
    fn color_of_the_customers_own() {
        let db = Db::open_memory();
        let p = article(&db);
        let row = |color: &str, size: &str| VariantInput { values: vec![color.into(), size.into()], stock: Some(1), ..Default::default() };
        db.set_variants(p, &VariantsInput { attrs: "Farbe, Größe".into(), variants: vec![row("Rot", "S"), row("Rot", "M")] }).unwrap();
        assert_eq!(catalog(&db).unwrap()["items"][0]["custom_color"], json!("Farbe"));
        let v = db.variants(p).unwrap().into_iter().find(|v| v.values[1] == "M").unwrap().id;
        let wish = RequestInput { variant_id: Some(v), custom_color: true, message: "Bitte in Türkis".into(), ..ask(p, 1) };
        assert!(create(&db, &RequestInput { message: "  ".into(), ..wish.clone() }).is_err(), "nobody could tell the color");
        let r = create(&db, &wish).unwrap().0;
        assert!(confirmation(&db, &r).unwrap().body.contains("1 × Kabelhalter, Wunschfarbe, Größe: M"));
        let mail = offer(&db, &r, "https://e/1", "2027-01-26T10:00:00Z").unwrap().body;
        assert!(mail.contains("Wähl dort bitte „Farbe: Rot, Größe: M“.") && mail.contains("in deiner Wunschfarbe") && mail.contains("bis zum 25.01.2027"), "{mail}");
        db.set_request_status(r.id, CONFIRMED).unwrap();

        let buy = |id: &str, variant: i64| {
            let o = json!({
                "orderId": id, "orderPaymentStatus": "PAID", "orderFulfillmentStatus": "NOT_STARTED", "buyer": { "username": "k" },
                "pricingSummary": { "total": { "value": "6.50" } },
                "lineItems": [{ "lineItemId": "L1", "sku": format!("LAYRA-P{p}-V{variant}"), "title": "Kabelhalter", "quantity": 1, "lineItemCost": { "value": "6.50" } }]
            });
            let id = crate::ebay_orders::import(&db, &o).unwrap().unwrap();
            wishes(&db, &db.order(id).unwrap().unwrap()).unwrap().len()
        };
        assert_eq!((buy("1-1", v), buy("1-2", v - 1)), (1, 0), "the owner sees it with the order");
        assert!(crate::workflow::todo(&db).unwrap().iter().any(|t| t.warn.as_deref().is_some_and(|w| w.contains("Wunschfarbe"))));

        // as promised to the customers
        assert_eq!(clean_up(&db, Utc::now()).unwrap(), 0);
        assert_eq!(clean_up(&db, Utc::now() + Duration::days(181)).unwrap(), 1);
    }
}
