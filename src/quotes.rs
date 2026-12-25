//! Quotes: sent with one click (eBay listing, PDF and mail), questions and refusals before that,
//! a reminder when nobody buys, and the end of a quote that ran out.

use crate::db::{Db, DbResult};
use crate::ebay::Listing;
use crate::mail::{Attachment, Draft, Mail, MailLog, EBAY_PLACEHOLDER};
use crate::orders::{order_number, Order, OrderInput};
use chrono::Timelike;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// A mail as the owner wrote it.
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct MailText {
    /// Empty: the address of the customer.
    pub to: String,
    pub subject: String,
    pub body: String,
    /// Quote only: list the order on eBay and put the link where the body says {eBay-Link}.
    pub ebay: bool,
    /// Quote only: change to this shipping method first (0 = picked up).
    pub shipping_id: Option<i64>,
}

/// What went out with a quote.
#[derive(Debug, Serialize)]
pub struct Sent {
    pub mailed: bool,
    pub to: String,
    pub listing: Option<Listing>,
}

fn is_shipping(description: &str) -> bool {
    crate::discounts::is_shipping(description)
}

/// Bought on eBay or Etsy: the price is settled, a refusal has to go through the marketplace.
fn sold(db: &Db, order_id: i64) -> bool {
    db.ebay_order_for(order_id).is_some_and(|e| !e.cancelled)
        || db.etsy_order_for(order_id).is_some_and(|e| !e.cancelled)
        || db.ebay_listing(order_id).is_some_and(|l| l.status == "verkauft")
}

/// After the quote the order shows "Angebot verschickt", also from "offen", unless it was
/// already bought (eBay/Etsy), has an invoice or is further on (in Arbeit, fertig …).
fn moves_status(db: &Db, o: &Order) -> bool {
    matches!(o.status.as_str(), "anfrage" | "offen")
        && !sold(db, o.id)
        && !db.invoices().unwrap_or_default().iter().any(|i| i.order_id == Some(o.id) && i.status != "storniert")
}

/// The mail Layra suggests: "angebot", "rueckfrage" or "absage". With `method` the quote is
/// written for this shipping method (0 = picked up) instead of the one in the order.
pub fn draft(db: &Db, o: &Order, kind: &str, listed: bool, method: Option<i64>) -> DbResult<Draft> {
    let c = db.company();
    match kind {
        "angebot" => {
            let q = db.quote(o.id)?;
            let now: f64 = q.items.iter().filter(|i| is_shipping(&i.description)).map(|i| i.total).sum();
            let shipping = match method {
                Some(0) => 0.0,
                Some(m) => db.shipping_method(m)?.ok_or("Versandart nicht gefunden")?.price,
                None => now,
            };
            Ok(crate::mail::quote_draft(&c, o, q.total - now + shipping, shipping, &q.due_date, listed))
        }
        "rueckfrage" => Ok(crate::mail::question_draft(&c, o, "")),
        "absage" => Ok(crate::mail::decline_draft(&c, o, "")),
        _ => Err("Diese E-Mail gibt es nicht".into()),
    }
}

fn recipient(o: &Order, to: &str) -> DbResult<String> {
    let to = if to.trim().is_empty() { o.customer_email.trim() } else { to.trim() };
    if to.is_empty() {
        return Err("Der Auftrag hat keine E-Mail-Adresse".into());
    }
    Ok(to.to_string())
}

/// Sends the quote as a mail with the PDF, on request with a link to a new eBay listing.
pub async fn send(db: &Db, order_id: i64, t: MailText) -> DbResult<Sent> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    if let Some(m) = t.shipping_id {
        change_shipping(db, order_id, m, t.ebay).await?;
    }
    let q = db.quote(order_id)?;
    let pdf = crate::invoice::render_doc(&q, &db.company(), db.logo().as_deref(), crate::invoice::Kind::Quote)?;
    let to = recipient(&o, &t.to)?;
    let mut listing = None;
    let body = if t.ebay {
        let l = crate::ebay::create_listing(db, order_id).await?;
        let body = if t.body.contains(EBAY_PLACEHOLDER) {
            t.body.replace(EBAY_PLACEHOLDER, &l.url)
        } else {
            crate::mail::with_ebay_link(&t.body, &l.url, &o.language, None)
        };
        listing = Some(l);
        body
    } else {
        // drop the line with the placeholder
        t.body.lines().filter(|l| !l.contains(EBAY_PLACEHOLDER)).collect::<Vec<_>>().join("\n")
    };
    let m = Mail {
        to: to.clone(),
        subject: t.subject,
        body,
        reply_to: None,
        attachments: vec![Attachment { name: format!("Angebot-{}.pdf", order_number(order_id)), content_type: "application/pdf".into(), data: pdf }],
        to_customer: true,
    };
    if let Err(e) = crate::mail::send_logged(db, Some(order_id), "angebot", m).await {
        return Err(if listing.is_some() { format!("Das Angebot steht bei eBay, aber die E-Mail ging nicht raus: {e}") } else { e });
    }
    if moves_status(db, &o) {
        db.set_order_status(order_id, "angebot")?;
    }
    Ok(Sent { mailed: true, to, listing })
}

/// Sets the shipping of an order to this method (0 = the customer picks it up).
async fn change_shipping(db: &Db, order_id: i64, method: i64, ebay: bool) -> DbResult<()> {
    let has: Vec<i64> = db.items(order_id)?.iter().filter(|i| !i.discount && is_shipping(&i.description)).map(|i| i.id).collect();
    let same = if method > 0 { !has.is_empty() && db.order_shipping(order_id) == Some(method) } else { has.is_empty() };
    if same {
        return Ok(());
    }
    if method > 0 {
        db.set_order_shipping_item(order_id, method)?;
    } else {
        for i in has {
            db.delete_item(i)?;
        }
        db.set_order_shipping(order_id, None)?;
    }
    // a running listing still has the old shipping
    if ebay && db.ebay_listing(order_id).is_some_and(|l| l.status == "aktiv") {
        crate::ebay::end_listing(db, order_id).await?;
    }
    Ok(())
}

/// The quote with one click: chooses the shipping, lists the order on eBay and mails Layra's
/// own text. Without a mail address (or account) there is only the listing.
pub async fn send_now(db: &Db, order_id: i64, ebay: bool, shipping: Option<i64>) -> DbResult<Sent> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    if o.status == "storniert" {
        return Err("Der Auftrag ist storniert".into());
    }
    if sold(db, order_id) {
        return Err("Der Auftrag ist schon gekauft".into());
    }
    if let Some(m) = shipping {
        change_shipping(db, order_id, m, ebay).await?;
    }
    if db.items(order_id)?.iter().filter(|i| !is_shipping(&i.description)).map(|i| i.total()).sum::<f64>() <= 0.0 {
        return Err("Trag zuerst einen Preis ein".into());
    }
    if db.mail_settings().configured() && !o.customer_email.trim().is_empty() {
        let d = draft(db, &o, "angebot", ebay, None)?;
        return send(db, order_id, MailText { subject: d.subject, body: d.body, ebay, ..Default::default() }).await;
    }
    if !ebay {
        return Err("Für ein Angebot per E-Mail fehlt die Adresse des Kunden oder dein E-Mail-Konto (Einstellungen → E-Mail)".into());
    }
    let listing = crate::ebay::create_listing(db, order_id).await?;
    if moves_status(db, &o) {
        db.set_order_status(order_id, "angebot")?;
    }
    Ok(Sent { mailed: false, to: String::new(), listing: Some(listing) })
}

/// A question to the customer ("rueckfrage") or a refusal ("absage"). A refusal ends the eBay
/// listing first, so nobody can buy it any more, and cancels the order. `mail` false: no mail.
pub async fn message(db: &Db, order_id: i64, kind: &str, t: MailText, mail: bool) -> DbResult<()> {
    let o = db.order(order_id)?.ok_or("Auftrag nicht gefunden")?;
    let decline = kind == "absage";
    if !decline && kind != "rueckfrage" {
        return Err("Diese E-Mail gibt es nicht".into());
    }
    let to = if mail || !decline { recipient(&o, &t.to)? } else { String::new() };
    if !to.is_empty() && (t.subject.trim().is_empty() || t.body.trim().is_empty()) {
        return Err("Betreff und Text dürfen nicht leer sein".into());
    }
    if decline && sold(db, order_id) {
        return Err("Der Auftrag ist schon gekauft. Brich den Kauf bei eBay ab, Layra übernimmt den Storno dann von selbst.".into());
    }
    let mut ended = false;
    if decline && db.ebay_listing(order_id).is_some_and(|l| l.status == "aktiv") {
        crate::ebay::end_listing(db, order_id).await.map_err(|e| format!("Das eBay-Angebot ließ sich nicht beenden, die Absage ging noch nicht raus: {e}"))?;
        ended = true;
    }
    if !to.is_empty() {
        let m = Mail { to, subject: t.subject, body: t.body, reply_to: None, attachments: Vec::new(), to_customer: true };
        crate::mail::send_logged(db, Some(order_id), kind, m)
            .await
            .map_err(|e| if ended { format!("Das eBay-Angebot ist beendet, aber die E-Mail ging nicht raus: {e}") } else { e })?;
    }
    if decline {
        db.set_order_status(order_id, "storniert")?;
    }
    Ok(())
}

// ---------- reminder and end ----------

/// When the quote went out and until when it is valid.
pub fn period(db: &Db, sent: &str) -> Option<(chrono::NaiveDate, chrono::NaiveDate)> {
    let day = chrono::DateTime::parse_from_rfc3339(sent).ok()?.with_timezone(&chrono::Local).date_naive();
    Some((day, day + chrono::Duration::days(db.company().quote_days as i64)))
}

/// When the latest quote went out: the mail (`mails` newest first), or the eBay listing without
/// one. None if the listing is gone since or the mail could not be sent.
pub fn sent_at<'a>(mails: &'a [MailLog], listing: Option<&'a Listing>) -> Option<&'a str> {
    let last = mails.iter().find(|m| m.kind == "angebot");
    let mail = last.filter(|m| m.error.is_none()).map(|m| m.created.as_str());
    match listing {
        Some(l) if matches!(l.status.as_str(), "aktiv" | "verkauft") => mail.or(last.is_none().then_some(l.created.as_str())),
        Some(l) => mail.filter(|t| *t > l.checked.as_str()),
        None => mail,
    }
}

fn add_note(db: &Db, o: &Order, status: &str, line: &str) -> DbResult<()> {
    let note = [o.note.trim_end(), line].iter().filter(|l| !l.is_empty()).copied().collect::<Vec<_>>().join("\n");
    db.update_order(
        o.id,
        &OrderInput {
            title: o.title.clone(),
            customer_name: o.customer_name.clone(),
            customer_address: o.customer_address.clone(),
            customer_email: o.customer_email.clone(),
            status: Some(status.into()),
            note,
        },
    )
}

/// One open quote: ends it when it ran out, else reminds the customer once. Returns whether
/// something happened.
async fn follow_up(db: &Db, o: &Order, sent: &str, today: chrono::NaiveDate) -> DbResult<bool> {
    let auto = db.automation();
    let Some((day, until)) = period(db, sent) else { return Ok(false) };
    let over = auto.end_quotes && today > until;
    let mails = db.mail_log(o.id)?;
    // one reminder per quote, none while a question is open
    let asked = mails.iter().any(|m| matches!(m.kind.as_str(), "erinnerung" | "rueckfrage") && m.created.as_str() > sent);
    let remind = auto.remind_after > 0
        && !asked
        && (today - day).num_days() >= auto.remind_after as i64
        && until > today
        && !o.customer_email.trim().is_empty()
        && db.mail_settings().configured();
    if !over && !remind {
        return Ok(false);
    }
    // bought in the meantime?
    let listing = crate::ebay::refresh(db, o.id).await?;
    if sold(db, o.id) {
        return Ok(true);
    }
    let active = listing.filter(|l| l.status == "aktiv");
    if over {
        if active.is_some() {
            crate::ebay::end_listing(db, o.id).await?;
        }
        add_note(db, o, "storniert", &format!("Das Angebot ist am {} abgelaufen.", until.format("%d.%m.%Y")))?;
        tracing::info!("Angebot zu {} ist abgelaufen", order_number(o.id));
        return Ok(true);
    }
    let q = db.quote(o.id)?;
    let d = crate::mail::reminder_draft(&db.company(), o, q.total, &until.to_string(), active.as_ref().map(|l| l.url.as_str()));
    let m = Mail { to: o.customer_email.trim().to_string(), subject: d.subject, body: d.body, reply_to: None, attachments: Vec::new(), to_customer: true };
    crate::mail::send_logged(db, Some(o.id), "erinnerung", m).await?;
    Ok(true)
}

/// Whether Layra ends the quote sent then when it runs out. Else the owner has to look at it.
pub fn ends_by_itself(db: &Db, sent: &str) -> bool {
    db.automation().end_quotes && db.setting("quotes_since").is_none_or(|t| sent >= t.as_str())
}

/// Looks after all open quotes. Only those sent since Layra does this: nobody gets a reminder
/// for an old quote because of an update.
pub async fn check(db: &Db, today: chrono::NaiveDate) -> DbResult<usize> {
    let since = crate::workflow::since(db)?;
    let mut done = 0;
    for o in db.orders()?.into_iter().filter(|o| o.status == "angebot") {
        let (mails, listing) = (db.mail_log(o.id)?, db.ebay_listing(o.id));
        let Some(sent) = sent_at(&mails, listing.as_ref()).filter(|t| *t >= since.as_str()) else { continue };
        match follow_up(db, &o, sent, today).await {
            Ok(true) => done += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!("Angebot zu {}: {e}", order_number(o.id)),
        }
    }
    Ok(done)
}

/// Every hour, but only during the day: nobody wants a mail at night.
pub async fn run(db: Arc<Db>) {
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        let t = chrono::Local::now();
        if (9..19).contains(&t.hour()) {
            if let Err(e) = check(&db, t.date_naive()).await {
                tracing::warn!("Angebote nachfassen: {e}");
            }
        }
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{smtp, use_port};
    use crate::orders::{InvoiceInput, ItemInput};
    use serde_json::{json, Value};
    use std::sync::Mutex;

    fn request(db: &Db) -> i64 {
        let input = OrderInput { title: "Anfrage: Halter.stl".into(), customer_name: "Max Muster".into(), customer_email: "max@example.org".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "r1", "", "de").unwrap();
        db.add_item(id, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: 15.0, ..Default::default() }).unwrap();
        db.add_file(id, "foto.gif", "image/gif", b"GIF89a").unwrap();
        id
    }

    /// Mock eBay that takes everything and counts what was sold.
    async fn ebay() -> (tokio::sync::MutexGuard<'static, ()>, Arc<Mutex<(Vec<String>, i64)>>) {
        use axum::http::{Method, Uri};
        let state: Arc<Mutex<(Vec<String>, i64)>> = Arc::default();
        let st = state.clone();
        let app = axum::Router::new().fallback(move |m: Method, u: Uri| {
            let st = st.clone();
            async move {
                let mut st = st.lock().unwrap();
                st.0.push(format!("{m} {}", u.path()));
                axum::Json(match u.path() {
                    "/identity/v1/oauth2/token" => json!({ "access_token": "tok", "expires_in": 7200 }),
                    p if p.ends_with("create_image_from_file") => json!({ "imageUrl": "https://i.ebayimg.com/1" }),
                    p if p.ends_with("/publish") => json!({ "listingId": "777" }),
                    p if m == Method::GET && p.contains("/offer/") => json!({ "listing": { "soldQuantity": st.1, "listingStatus": "ACTIVE" } }),
                    p if p.ends_with("/offer") => json!({ "offerId": "O1" }),
                    p if p.ends_with("/fulfillment_policy/") || p.ends_with("/fulfillment_policy") => json!({ "fulfillmentPolicyId": "F2" }),
                    _ => json!({}),
                })
            }
        });
        let guard = crate::ebay::TEST_LOCK.lock().await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", l.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        (guard, state)
    }

    fn connected() -> Db {
        let db = Db::open_memory();
        db.write_ebay(&crate::ebay::EbaySettings {
            client_id: "app".into(), client_secret: "sec".into(), ru_name: "ru".into(), refresh_token: "rt".into(),
            category_id: "29511".into(), payment_policy: "P".into(), return_policy: "R".into(), fulfillment_policy: "F".into(),
            postal_code: "10115".into(), country: "DE".into(), marketplace: "EBAY_DE".into(), ..Default::default()
        })
        .unwrap();
        db
    }

    /// Text of a mail without the line breaks of the transfer encoding.
    fn plain(mail: &str) -> String {
        mail.replace("=\n", "").replace("=C3=BC", "ü").replace("=E2=82=AC", "€").replace("=3D", "=")
    }

    #[test]
    fn quote_moves_open_orders_only() {
        let db = Db::open_memory();
        let o = db.create_order(&OrderInput { title: "Test".into(), customer_name: "Max Muster".into(), status: Some("offen".into()), ..Default::default() }).unwrap();
        db.add_item(o, &ItemInput { description: "Druck".into(), quantity: Some(1.0), unit_price: 10.0, ..Default::default() }).unwrap();
        assert!(moves_status(&db, &db.order(o).unwrap().unwrap()), "offen → angebot");
        db.set_order_status(o, "in_arbeit").unwrap();
        assert!(!moves_status(&db, &db.order(o).unwrap().unwrap()), "in Arbeit stays");
        db.set_order_status(o, "offen").unwrap();
        db.create_invoice(o, &InvoiceInput::default()).unwrap();
        assert!(!moves_status(&db, &db.order(o).unwrap().unwrap()), "with an invoice it stays");
    }

    #[tokio::test]
    async fn one_click_then_reminder_then_the_end() {
        let (_guard, ebay) = ebay().await;
        let db = connected();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        let small = db.create_shipping_method(&crate::shipping::ShippingInput { name: "DHL Päckchen M".into(), price: 5.49, service: "DE_DHLPaket".into(), ..Default::default() }).unwrap();
        let id = request(&db);
        check(&db, chrono::Local::now().date_naive()).await.unwrap();

        let sent = send_now(&db, id, true, Some(small)).await.unwrap();
        assert!(sent.mailed && sent.to == "max@example.org" && sent.listing.is_some());
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("20,49 €, darin sind 5,49 € Versand enthalten") && mail.contains("https://www.ebay.de/itm/777") && mail.contains("Angebot-A-"), "{mail}");
        assert_eq!(db.order(id).unwrap().unwrap().status, "angebot");
        assert_eq!(db.ebay_listing(id).unwrap().price, 15.0, "eBay adds the shipping itself");
        // picked up: the text already says so before the order changes, then no shipping position any more
        let text = draft(&db, &db.order(id).unwrap().unwrap(), "angebot", true, Some(0)).unwrap();
        assert!(text.body.contains("über 15,00 €."));
        assert_eq!(db.items(id).unwrap().len(), 2);
        send(&db, id, MailText { subject: text.subject, body: text.body, ebay: true, shipping_id: Some(0), ..Default::default() }).await.unwrap();
        assert!(plain(&rx.recv().await.unwrap()).contains("über 15,00 €."));
        assert_eq!((db.items(id).unwrap().len(), db.order_shipping(id)), (1, None));

        // reminded once, with the link, never before its time
        let day = |n: i64| chrono::Local::now().date_naive() + chrono::Duration::days(n);
        assert_eq!(check(&db, day(6)).await.unwrap(), 0);
        assert_eq!(check(&db, day(7)).await.unwrap(), 1);
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("ist noch offen") && mail.contains("https://www.ebay.de/itm/777"), "{mail}");
        db.c().execute("UPDATE mail_log SET created = '2999-01-01T00:00:00Z' WHERE kind = 'erinnerung'", []).unwrap();
        assert_eq!(check(&db, day(8)).await.unwrap(), 0);
        // valid for 30 days, then the listing ends and the order is closed
        assert_eq!(check(&db, day(30)).await.unwrap(), 0);
        db.save_automation(&crate::workflow::Automation { end_quotes: false, ..Default::default() }).unwrap();
        assert_eq!(check(&db, day(31)).await.unwrap(), 0, "switched off");
        db.save_automation(&Default::default()).unwrap();
        ebay.lock().unwrap().0.clear();
        assert_eq!(check(&db, day(31)).await.unwrap(), 1);
        assert!(ebay.lock().unwrap().0.contains(&"POST /sell/inventory/v1/offer/O1/withdraw".to_string()));
        let o = db.order(id).unwrap().unwrap();
        assert_eq!((o.status.as_str(), db.ebay_listing(id).unwrap().status.as_str()), ("storniert", "beendet"));
        assert!(o.note.contains("Das Angebot ist am") && o.note.contains("abgelaufen"));

        // bought just before the end: nothing is ended
        let id = request(&db);
        send_now(&db, id, true, None).await.unwrap();
        ebay.lock().unwrap().1 = 1;
        assert_eq!(check(&db, day(31)).await.unwrap(), 1);
        assert_eq!((db.order(id).unwrap().unwrap().status.as_str(), db.ebay_listing(id).unwrap().status.as_str()), ("offen", "verkauft"));
        assert!(send_now(&db, id, true, None).await.unwrap_err().contains("schon gekauft"));
        assert!(message(&db, id, "absage", MailText::default(), false).await.unwrap_err().contains("Brich den Kauf bei eBay ab"));
        std::env::remove_var("LAYRA_EBAY_API");
    }

    #[tokio::test]
    async fn refusal_ends_the_listing() {
        let (_guard, ebay) = ebay().await;
        let db = connected();
        let id = request(&db);
        // no mail account: only the listing
        let sent = send_now(&db, id, true, None).await.unwrap();
        assert_eq!((sent.mailed, db.order(id).unwrap().unwrap().status.as_str()), (false, "angebot"));
        assert!(send_now(&db, id, false, None).await.unwrap_err().contains("fehlt die Adresse"));
        let text = |kind: &str| {
            let d = draft(&db, &db.order(id).unwrap().unwrap(), kind, false, None).unwrap();
            MailText { subject: d.subject, body: d.body, ..Default::default() }
        };
        // the mail does not go out: the order stays, but nobody can buy it any more
        assert!(message(&db, id, "absage", text("absage"), true).await.unwrap_err().starts_with("Das eBay-Angebot ist beendet, aber"));
        assert_eq!(db.order(id).unwrap().unwrap().status, "angebot");
        assert!(ebay.lock().unwrap().0.iter().any(|c| c.ends_with("/withdraw")));
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        assert!(message(&db, id, "rueckfrage", MailText::default(), true).await.is_err(), "an empty question");
        message(&db, id, "rueckfrage", text("rueckfrage"), true).await.unwrap();
        assert!(rx.recv().await.unwrap().contains("To: max@example.org"));
        assert_eq!(db.order(id).unwrap().unwrap().status, "angebot");
        message(&db, id, "absage", text("absage"), true).await.unwrap();
        assert!(plain(&rx.recv().await.unwrap()).contains("nnen wir sie nicht umsetzen"));
        assert_eq!(db.order(id).unwrap().unwrap().status, "storniert");
        assert!(message(&db, id, "liebesbrief", text("absage"), true).await.is_err());
        let kinds: Vec<Value> = db.mail_log(id).unwrap().iter().map(|m| json!([m.kind, m.error.is_none()])).collect();
        assert_eq!(kinds, [json!(["absage", true]), json!(["rueckfrage", true]), json!(["absage", false])]);
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
