//! Tells the owner by mail about new requests from the shop and new eBay and Etsy orders.
//! Orders wait in a queue, so a mail server that is down for a while loses none of them.

use crate::db::{now, Db, DbResult};
use crate::invoice::money;
use crate::invoice_mail::{from_now, MAX_AGE_DAYS, RETRY_MINUTES};
use crate::mail::{Attachment, Mail, RequestInfo};
use crate::orders::{order_number, Order};
use crate::sql::params;
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS order_notices (
    platform  TEXT NOT NULL,
    reference TEXT NOT NULL,
    order_id  INTEGER NOT NULL,
    status    TEXT NOT NULL,
    tries     INTEGER NOT NULL DEFAULT 0,
    next_try  TEXT NOT NULL,
    created   TEXT NOT NULL,
    PRIMARY KEY (platform, reference)
);
"#;

/// Kind in the mail log of the order.
const KIND: &str = "benachrichtigung";
/// Larger files are not attached, most mail servers refuse them.
const ATTACHMENT_MAX: usize = 20 * 1024 * 1024;

struct Due {
    platform: String,
    reference: String,
    order_id: i64,
    tries: i64,
}

impl Db {
    /// A new order arrived from "ebay" or "etsy" (`reference` = its number there). Every one is
    /// reported once; nothing happens when the owner switched the mails off.
    pub fn queue_order_notice(&self, platform: &str, reference: &str, order_id: i64) {
        if !self.mail_settings().notify_orders {
            return;
        }
        let r = self.c().execute(
            "INSERT INTO order_notices (platform, reference, order_id, status, next_try, created) VALUES (?1, ?2, ?3, 'wartet', ?4, ?4)
             ON CONFLICT(platform, reference) DO NOTHING",
            params![platform, reference, order_id, now()],
        );
        if let Err(e) = r {
            tracing::warn!("Hinweis auf Bestellung {reference} nicht vorgemerkt: {e}");
        }
    }

    fn order_notices_due(&self) -> DbResult<Vec<Due>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT platform, reference, order_id, tries FROM order_notices
                 WHERE status = 'wartet' AND next_try <= ?1 AND created >= ?2 ORDER BY created, reference",
            )
            .map_err(err)?;
        let rows = st
            .query_map(params![now(), from_now(-chrono::Duration::days(MAX_AGE_DAYS))], |r| {
                Ok(Due { platform: r.get(0)?, reference: r.get(1)?, order_id: r.get(2)?, tries: r.get(3)? })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    #[cfg(test)]
    pub fn waiting_order_notices(&self) -> Vec<(String, i64)> {
        self.order_notices_due().unwrap().into_iter().map(|d| (d.reference, d.order_id)).collect()
    }

    fn set_order_notice(&self, d: &Due, status: &str, wait_minutes: i64) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE order_notices SET status = ?3, tries = ?4, next_try = ?5 WHERE platform = ?1 AND reference = ?2",
                params![d.platform, d.reference, status, d.tries + 1, from_now(chrono::Duration::minutes(wait_minutes))],
            )
            .map_err(err)?;
        Ok(())
    }
}

/// Subject and text about an order from eBay or Etsy.
fn order_text(db: &Db, o: &Order, platform: &str, reference: &str) -> DbResult<(String, String)> {
    let (shop, total, paid, asked) = if platform == "etsy" {
        let e = db.etsy_order_for(o.id);
        ("Etsy", e.as_ref().map(|e| e.total), e.is_none_or(|e| e.paid), None)
    } else {
        let e = db.ebay_order_for(o.id);
        let asked = e.as_ref().and_then(|e| e.asked_by_other(&o.customer_name)).map(str::to_string);
        ("eBay", e.as_ref().map(|e| e.total), e.is_none_or(|e| e.payment == "PAID"), asked)
    };
    let number = order_number(o.id);
    let items = db.items(o.id)?;
    let total = money(total.unwrap_or_else(|| items.iter().map(|i| i.total()).sum()));
    let lines: Vec<String> = items
        .iter()
        .map(|i| {
            let text = i.description.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(", ");
            format!("- {} x {text}: {}", i.quantity.to_string().replace('.', ","), money(i.total()))
        })
        .collect();
    // one line, whatever the title holds
    let title = o.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = title.strip_prefix(&format!("{shop}: ")).unwrap_or(&title);
    let mut body = format!(
        "Neue Bestellung über {shop}\n\nAuftrag: {number}\n{shop}-Bestellung: {reference}\n\n{}\n\nGesamt: {total}\nZahlung: {}\n\nKunde:\n{}\n{}\n",
        lines.join("\n"),
        if paid { "bezahlt" } else { "noch offen, bitte erst nach Zahlungseingang verschicken" },
        o.customer_name,
        o.customer_address,
    );
    if let Some(name) = asked {
        body += &format!("\nAngefragt hatte {name}. Kennst du den Käufer nicht, brich den Kauf bei eBay ab, bevor du druckst.\n");
    }
    if !o.message.trim().is_empty() {
        body += &format!("\nNachricht:\n{}\n", o.message.trim());
    }
    let link = db.mail_settings().page(&format!("#order-{}", o.id));
    body += &if link.is_empty() { format!("\nDu findest die Bestellung in Layra unter Aufträge › {number}.\n") } else { format!("\nZur Bestellung in Layra: {link}\n") };
    Ok((format!("Neue {shop}-Bestellung {number}: {title} ({total})"), body))
}

/// Sends the waiting notices. Returns how many went out.
async fn send_due(db: &Db) -> DbResult<usize> {
    let settings = db.mail_settings();
    if !settings.configured() {
        return Ok(0);
    }
    let mut sent = 0;
    for d in db.order_notices_due()? {
        // switched off, deleted or cancelled in the meantime: nothing to tell
        let order = db.order(d.order_id)?.filter(|o| settings.notify_orders && o.status != "storniert");
        let Some(o) = order else {
            db.set_order_notice(&d, "entfallen", 0)?;
            continue;
        };
        let (subject, body) = order_text(db, &o, &d.platform, &d.reference)?;
        let m = Mail { to: settings.owner_email_or_from(), subject, body, reply_to: None, attachments: Vec::new(), to_customer: false, answers: None };
        match crate::mail::send_logged(db, Some(o.id), KIND, m).await {
            Ok(()) => {
                db.set_order_notice(&d, "gesendet", 0)?;
                sent += 1;
            }
            Err(_) => match RETRY_MINUTES.get(d.tries as usize) {
                Some(wait) => db.set_order_notice(&d, "wartet", *wait)?,
                None => db.set_order_notice(&d, "fehler", 0)?,
            },
        }
    }
    Ok(sent)
}

/// Every minute: orders the owner does not know about yet.
pub async fn run(db: std::sync::Arc<Db>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        if let Err(e) = send_due(&db).await {
            tracing::warn!("Hinweise auf neue Bestellungen: {e}");
        }
    }
}

/// Tells the owner about a request from the shop, with the customer's file (name, type, data).
/// If the mail server refuses the mail with the file, it goes out without it.
pub async fn send_request(db: &Db, o: &Order, info: &RequestInfo<'_>, file: Option<(String, String, Vec<u8>)>) {
    let (subject, body) = crate::mail::request_notification(o, info, &db.mail_settings().page(&format!("#order-{}", o.id)));
    let mail = |attachments: Vec<Attachment>, body: String| Mail {
        to: db.mail_settings().owner_email_or_from(),
        subject: subject.clone(),
        body,
        reply_to: Some(o.customer_email.clone()),
        attachments,
        to_customer: false,
        answers: None,
    };
    let without_file = format!("{body}\nDie 3D-Datei war zu groß für die Mail oder wurde vom Mailserver abgelehnt. Du findest sie in Layra beim Auftrag.\n");
    let first = match file {
        Some((_, _, data)) if data.len() > ATTACHMENT_MAX => mail(Vec::new(), without_file),
        Some((name, content_type, data)) => {
            let name = crate::workflow::tagged_name(o.id, &name);
            let m = mail(vec![Attachment { name, content_type, data }], body);
            if crate::mail::send_logged(db, Some(o.id), KIND, m).await.is_ok() {
                return;
            }
            mail(Vec::new(), without_file)
        }
        None => mail(Vec::new(), body),
    };
    let _ = crate::mail::send_logged(db, Some(o.id), KIND, first).await;
}

/// Tells the owner that somebody asked for an article in the shop.
pub async fn send_article_request(db: &Db, o: &Order) -> DbResult<()> {
    let settings = db.mail_settings();
    let d = crate::mail::article_notification(o, &db.items(o.id)?, &settings.page(&format!("#order-{}", o.id)));
    let m = Mail {
        to: settings.owner_email_or_from(),
        subject: d.subject,
        body: d.body,
        reply_to: Some(o.customer_email.clone()),
        attachments: Vec::new(),
        to_customer: false,
        answers: None,
    };
    crate::mail::send_logged(db, Some(o.id), KIND, m).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{smtp, use_port};
    use crate::orders::{ItemInput, OrderInput};

    fn order(db: &Db, source: &str, reference: &str) -> i64 {
        let input = OrderInput { title: "Etsy: Vase\nrot".into(), customer_name: "Max Muster".into(), customer_address: "Weg 1".into(), ..Default::default() };
        let id = db.create_request(&input, source, reference, "", "de").unwrap();
        db.add_item(id, &ItemInput { job_id: None, description: "Vase\nFarbe: Rot".into(), quantity: Some(2.0), unit_price: 12.5, cost: 0.0 }).unwrap();
        id
    }

    #[test]
    fn text_names_the_order() {
        let db = Db::open_memory();
        let id = order(&db, "etsy", "77");
        let (subject, body) = order_text(&db, &db.order(id).unwrap().unwrap(), "etsy", "77").unwrap();
        assert_eq!(subject, format!("Neue Etsy-Bestellung {}: Vase rot (25,00 €)", order_number(id)));
        assert!(body.contains("- 2 x Vase, Farbe: Rot: 25,00 €") && body.contains("Etsy-Bestellung: 77") && body.contains("Weg 1"), "{body}");
        // a custom order that somebody else bought
        db.c()
            .execute("INSERT INTO ebay_orders (ebay_order_id, order_id, payment, created, updated, asked_name) VALUES ('5-5', ?1, 'PAID', '', '', 'Erika')", params![id])
            .unwrap();
        let text = |name: &str| {
            db.c().execute("UPDATE orders SET customer_name = ?2 WHERE id = ?1", params![id, name]).unwrap();
            order_text(&db, &db.order(id).unwrap().unwrap(), "ebay", "5-5").unwrap().1
        };
        assert!(text("Max Muster").contains("Kunde:\nMax Muster\nWeg 1\n\nAngefragt hatte Erika. Kennst du den Käufer nicht"));
        assert!(!text("Erika Beispiel").contains("Angefragt"));
    }

    #[tokio::test]
    async fn reports_each_order_once() {
        let db = Db::open_memory();
        let id = order(&db, "etsy", "77");
        db.queue_order_notice("etsy", "77", id);
        assert_eq!(send_due(&db).await.unwrap(), 0, "no mail account yet: it waits");
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        assert_eq!(send_due(&db).await.unwrap(), 1);
        assert!(rx.recv().await.unwrap().contains("To: shop@example.org"), "without an own address it goes to the sender");
        db.queue_order_notice("etsy", "77", id);
        assert_eq!(send_due(&db).await.unwrap(), 0, "never twice");
        let log = db.mail_log(id).unwrap();
        assert_eq!((log.len(), log[0].kind.as_str(), log[0].error.as_deref()), (1, KIND, None));

        // cancelled before its turn, or switched off
        let id = order(&db, "ebay", "1-1");
        db.queue_order_notice("ebay", "1-1", id);
        db.set_order_status(id, "storniert").unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 0);
        let s = crate::mail::MailSettings { notify_orders: false, ..db.mail_settings() };
        db.save_mail_settings(&s).unwrap();
        db.queue_order_notice("ebay", "2-2", order(&db, "ebay", "2-2"));
        assert!(db.waiting_order_notices().is_empty());
    }

    #[tokio::test]
    async fn tries_again_later() {
        let db = Db::open_memory();
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        use_port(&db, port); // nobody listens there
        let id = order(&db, "ebay", "1-1");
        db.queue_order_notice("ebay", "1-1", id);
        assert_eq!(send_due(&db).await.unwrap(), 0);
        assert!(db.waiting_order_notices().is_empty(), "a break first");
        let (port, _rx) = smtp().await;
        use_port(&db, port);
        db.c().execute("UPDATE order_notices SET next_try = created", params![]).unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn request_arrives_even_with_a_huge_file() {
        let db = Db::open_memory();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        let input = OrderInput { title: "Anfrage".into(), customer_name: "Max".into(), customer_email: "max@example.org".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "", "", "de").unwrap();
        let o = db.order(id).unwrap().unwrap();
        let estimate = crate::shop::Estimate { fits: true, available: true, ..Default::default() };
        let info = RequestInfo { file_name: "a.stl", material: "PLA", color: "Rot", quality: "Fein", quantity: 1, estimate: &estimate, discount: None, status_url: None };
        let file = |n: usize| Some(("a.stl".to_string(), "model/stl".to_string(), vec![0u8; n]));
        send_request(&db, &o, &info, file(10)).await;
        assert!(rx.recv().await.unwrap().contains("model/stl"));
        send_request(&db, &o, &info, file(ATTACHMENT_MAX + 1)).await;
        assert!(!rx.recv().await.unwrap().contains("model/stl"));
        assert!(db.mail_log(id).unwrap().iter().all(|l| l.error.is_none()));
    }
}
