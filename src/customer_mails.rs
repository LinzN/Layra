//! Tells customers by mail how far their order is: paid, printing, printed, on its way. An order
//! that gets to such a point puts its mail into a queue, and the mail goes out a little later, so
//! that a wrong click can still be taken back. Every kind goes out once per order.

use crate::db::{now, Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::invoice_mail::{from_now, MAX_AGE_DAYS, RETRY_MINUTES};
use crate::mail::{Mail, MailSettings, Progress};
use crate::orders::{order_number, Order};
use crate::sql::params;
use chrono::{Duration, Local, NaiveDateTime, Timelike};
use serde::Serialize;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
-- status: wartet, gesendet, fehler or aus (not wanted, or the invoice says the same)
CREATE TABLE IF NOT EXISTS customer_mails (
    order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    kind     TEXT NOT NULL,
    status   TEXT NOT NULL,
    tries    INTEGER NOT NULL DEFAULT 0,
    next_try TEXT NOT NULL,
    created  TEXT NOT NULL,
    PRIMARY KEY (order_id, kind)
);
"#;

/// Kinds of mails, as the owner reads them.
const KINDS: &[(&str, &str)] = &[
    ("bezahlt", "Zahlung erhalten"),
    ("druck_start", "Druck läuft"),
    ("druck_fertig", "Druck fertig"),
    ("abholbereit", "Bereit zur Abholung"),
    ("versendet", "Paket unterwegs"),
];

/// Minutes a mail waits after a click of the owner, and after something a printer did.
const SOON: i64 = 1;
const PRINTER: i64 = 10;
/// Hours of the day in which mails about a print go out.
const DAY: std::ops::Range<u32> = 8..21;

/// A mail was queued or should go out right now.
static QUEUED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// How soon a mail goes out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum When {
    /// The owner clicked something, or money arrived.
    Soon,
    /// A printer did something: it may still go wrong, and nobody wants a mail at night.
    Daytime,
}

/// A mail that goes out soon or could not be sent.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Waiting {
    pub kind: String,
    pub title: &'static str,
    /// wartet or fehler
    pub status: String,
    /// When it goes out.
    pub at: String,
    pub to: String,
}

impl MailSettings {
    /// Whether customers get this kind of mail.
    fn tells(&self, kind: &str) -> bool {
        match kind {
            "bezahlt" => self.tell_paid,
            "druck_start" => self.tell_printing,
            "druck_fertig" => self.tell_printed,
            "versendet" | "abholbereit" => self.tell_shipped,
            _ => false,
        }
    }
}

impl Db {
    /// The mail an order waits for, if there is one.
    pub fn customer_mail(&self, o: &Order) -> DbResult<Option<Waiting>> {
        let sql = format!("SELECT kind, status, next_try, created, order_id FROM customer_mails WHERE order_id {IN_LIST} AND status IN ('fehler', 'wartet') ORDER BY status, created");
        let rows: Vec<(String, String, String, String)> = self.select_of(Of::Order, "customer_mail", o.id, &sql, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let oldest = from_now(-Duration::days(MAX_AGE_DAYS));
        let Some((kind, status, at, _)) = rows.into_iter().find(|(_, status, _, created)| status == "fehler" || *created >= oldest) else { return Ok(None) };
        let title = KINDS.iter().find(|(k, _)| *k == kind).map_or("", |(_, t)| t);
        Ok(Some(Waiting { kind, title, status, at, to: crate::workflow::news(self, o)?.to }))
    }

    /// The customer knows it from another mail: none about it any more.
    pub fn customer_knows(&self, order_id: i64, kind: &str) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO customer_mails (order_id, kind, status, next_try, created) VALUES (?1, ?2, 'aus', ?3, ?3)
                 ON CONFLICT(order_id, kind) DO UPDATE SET status = 'aus' WHERE customer_mails.status <> 'gesendet'",
                params![order_id, kind, now()],
            )
            .map_err(err)?;
        Ok(())
    }

    /// The order starts over, its customer hears everything again.
    pub fn forget_customer_mails(&self, order_id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM customer_mails WHERE order_id = ?1", params![order_id]).map_err(err)?;
        Ok(())
    }

    fn customer_mails_due(&self) -> DbResult<Vec<(i64, String, i64)>> {
        let rows = self
            .c()
            .query_all(
                "SELECT order_id, kind, tries FROM customer_mails WHERE status = 'wartet' AND next_try <= ?1 AND created >= ?2 ORDER BY next_try",
                params![now(), from_now(-Duration::days(MAX_AGE_DAYS))],
            )
            .map_err(err)?;
        rows.iter().map(|r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).collect::<crate::sql::Result<_>>().map_err(err)
    }

    fn set_customer_mail(&self, order_id: i64, kind: &str, status: &str, tries: i64, next_try: &str) -> DbResult<bool> {
        let n = self
            .c()
            .execute(
                "UPDATE customer_mails SET status = ?3, tries = ?4, next_try = ?5 WHERE order_id = ?1 AND kind = ?2 AND status IN ('wartet', 'fehler')",
                params![order_id, kind, status, tries, next_try],
            )
            .map_err(err)?;
        Ok(n > 0)
    }
}

/// The time itself during the day, else the next morning.
fn daytime(t: NaiveDateTime) -> NaiveDateTime {
    let day = if t.hour() >= DAY.end { t.date() + Duration::days(1) } else { t.date() };
    if DAY.contains(&t.hour()) { t } else { day.and_hms_opt(DAY.start, 0, 0).unwrap_or(t) }
}

fn next_try(when: When) -> String {
    if when == When::Soon {
        return from_now(Duration::minutes(SOON));
    }
    let t = daytime((Local::now() + Duration::minutes(PRINTER)).naive_local());
    let utc = t.and_local_timezone(Local).earliest().map(|t| t.with_timezone(&chrono::Utc));
    utc.map_or_else(|| from_now(Duration::minutes(PRINTER)), |t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// Queues the mail that fits where the order is now, and drops one that does not fit any more.
pub fn update(db: &Db, order_id: i64, when: When) {
    if let Err(e) = db.atomic(|| queue(db, order_id, when)) {
        tracing::warn!("Mail zum Stand von {}: {e}", order_number(order_id));
    }
}

fn queue(db: &Db, order_id: i64, when: When) -> DbResult<()> {
    let Some(o) = db.order(order_id)? else { return Ok(()) };
    let n = crate::workflow::news(db, &o)?;
    let kind = n.kind.unwrap_or_default();
    db.c().execute("DELETE FROM customer_mails WHERE order_id = ?1 AND status IN ('wartet', 'fehler') AND kind <> ?2", params![order_id, kind]).map_err(err)?;
    let s = db.mail_settings();
    if kind.is_empty() || n.to.is_empty() || !s.configured() || !s.tells(kind) {
        return Ok(());
    }
    // the mail with the invoice says it already
    let said = kind == "bezahlt" && (n.invoice_mail == "wartet" || n.sold && n.invoice_mail == "gesendet");
    db.c()
        .execute(
            "INSERT INTO customer_mails (order_id, kind, status, next_try, created) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(order_id, kind) DO UPDATE SET next_try = excluded.next_try WHERE customer_mails.status = 'wartet' AND excluded.next_try < customer_mails.next_try",
            params![order_id, kind, if said { "aus" } else { "wartet" }, next_try(when), now()],
        )
        .map_err(err)?;
    QUEUED.notify_one();
    Ok(())
}

/// The owner wants a waiting or failed mail to go out right now, or not at all.
pub fn decide(db: &Db, order_id: i64, kind: &str, send: bool) -> DbResult<()> {
    if !db.set_customer_mail(order_id, kind, if send { "wartet" } else { "aus" }, 0, &now())? {
        return Err("Diese E-Mail ist schon verschickt".into());
    }
    if send {
        QUEUED.notify_one();
    }
    Ok(())
}

/// Sends the mails that are due. Returns how many went out.
async fn send_due(db: &Db) -> DbResult<usize> {
    if !db.mail_settings().configured() {
        return Ok(0);
    }
    let mut sent = 0;
    for (order_id, kind, tries) in db.customer_mails_due()? {
        let Some(o) = db.order(order_id)? else { continue };
        // it may have moved on or been cancelled without a click in the flow
        let n = crate::workflow::news(db, &o)?;
        if n.kind != Some(kind.as_str()) || n.to.is_empty() {
            db.c().execute("DELETE FROM customer_mails WHERE order_id = ?1 AND kind = ?2", params![order_id, kind]).map_err(err)?;
            continue;
        }
        let s = db.mail_settings();
        let d = crate::mail::progress_draft(
            &db.company(),
            &o,
            &Progress {
                kind: &kind,
                next: n.next,
                parcel: n.parcel,
                tracking: n.tracking.as_ref().map(|(carrier, number)| (carrier.as_str(), number.as_str())),
                cash: n.invoice.as_ref().filter(|i| i.status == "offen" && i.payment == "bar").map(|i| i.total),
                status_url: db.shop_settings().status_url(&order_number(o.id)).filter(|_| n.asked),
                more: match kind.as_str() {
                    "druck_start" => s.tell_printed,
                    _ => s.tell_shipped,
                },
            },
        );
        let m = Mail { to: n.to, subject: d.subject, body: d.body, reply_to: None, attachments: Vec::new(), to_customer: true, answers: None };
        if crate::mail::send_logged(db, Some(order_id), &kind, m).await.is_ok() {
            db.set_customer_mail(order_id, &kind, "gesendet", tries + 1, &now())?;
            sent += 1;
        } else {
            let wait = RETRY_MINUTES.get(tries as usize);
            db.set_customer_mail(order_id, &kind, if wait.is_some() { "wartet" } else { "fehler" }, tries + 1, &from_now(Duration::minutes(wait.copied().unwrap_or(0))))?;
        }
    }
    Ok(sent)
}

/// Twice a minute, and as soon as something is queued.
pub async fn run(db: std::sync::Arc<Db>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
            _ = QUEUED.notified() => {}
        }
        let _busy = crate::tasks::busy().await;
        if let Err(e) = send_due(&db).await {
            tracing::warn!("Mails an Kunden: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{plain, smtp, use_port};
    use crate::orders::{InvoiceInput, ItemInput, OrderInput};
    use crate::workflow::{print_ended, print_started, tick};

    /// A request the customer agreed to: sent as a parcel or picked up.
    fn order(db: &Db, parcel: bool) -> i64 {
        let input = OrderInput { title: "Anfrage: Halter V2".into(), customer_name: "Max Muster".into(), customer_email: "max@example.org".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "r1", "", "de").unwrap();
        db.add_item(id, &ItemInput { description: "3D-Druck: Halter V2\nPLA, Schwarz".into(), quantity: Some(1.0), unit_price: 15.0, ..Default::default() }).unwrap();
        db.add_file(id, "Halter V2.stl", "model/stl", b"solid").unwrap();
        if parcel {
            db.add_item(id, &ItemInput { description: "Versand: DHL Paket".into(), quantity: Some(1.0), unit_price: 6.19, ..Default::default() }).unwrap();
        }
        tick(db, id, "kauf", true).unwrap();
        id
    }

    fn rows(db: &Db, id: i64) -> Vec<String> {
        let rows = db.c().query_all("SELECT kind, status FROM customer_mails WHERE order_id = ?1 ORDER BY kind", params![id]).unwrap();
        rows.iter().map(|r| format!("{} {}", r.get::<_, String>(0).unwrap(), r.get::<_, String>(1).unwrap())).collect()
    }

    /// Sends what waits, no matter when it is due.
    async fn send_now(db: &Db) -> usize {
        db.c().execute("UPDATE customer_mails SET next_try = created WHERE status = 'wartet'", params![]).unwrap();
        send_due(db).await.unwrap()
    }

    #[tokio::test]
    async fn tells_every_step_once() {
        let db = Db::open_memory();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        db.save_shop_settings(&crate::shop::ShopSettings { public_url: "https://shop.example.org".into(), ..Default::default() }).unwrap();
        let id = order(&db, true);
        crate::quotes::write_invoice(&db, id, &InvoiceInput { payment: "paypal".into(), ..Default::default() }).unwrap();
        assert!(rows(&db, id).is_empty(), "nothing to tell yet");

        tick(&db, id, "zahlung", true).unwrap();
        assert_eq!(rows(&db, id), ["bezahlt wartet"]);
        assert_eq!(send_due(&db).await.unwrap(), 0, "a minute to take it back");
        tick(&db, id, "zahlung", false).unwrap();
        assert!(rows(&db, id).is_empty());
        tick(&db, id, "zahlung", true).unwrap();
        decide(&db, id, "bezahlt", true).unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 1);
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("Hallo Max Muster,") && mail.contains("deine Zahlung ist angekommen") && mail.contains("Als Nächstes drucken wir „Halter V2“."), "{mail}");
        assert!(mail.contains(&format!("https://shop.example.org/status.php?nr={}", order_number(id))), "{mail}");
        assert!(decide(&db, id, "bezahlt", true).is_err(), "it is out");

        // a print that failed at once is not worth a mail
        let start = || {
            let job = db.create_job("U1", "Halter_V2_PLA_1h.gcode", None).unwrap();
            print_started(&db, job, "Halter_V2_PLA_1h.gcode");
            job
        };
        let end = |job: i64, status: &str| {
            db.finish_job(job, status).unwrap();
            print_ended(&db, job);
        };
        let job = start();
        assert_eq!(rows(&db, id), ["bezahlt gesendet", "druck_start wartet"]);
        end(job, "failed");
        assert_eq!(rows(&db, id), ["bezahlt gesendet"]);
        let job = start();
        assert_eq!(send_now(&db).await, 1);
        assert!(plain(&rx.recv().await.unwrap()).contains("wir haben angefangen, „Halter V2“ zu drucken. Sobald alles fertig ist, schreiben wir dir."));
        end(job, "finished");
        assert_eq!(db.customer_mail(&db.order(id).unwrap().unwrap()).unwrap().unwrap().title, "Druck fertig");
        assert_eq!(send_now(&db).await, 1);
        assert!(plain(&rx.recv().await.unwrap()).contains("„Halter V2“ ist fertig gedruckt. Wir prüfen jetzt alles und verpacken es für den Versand."));

        // not right after all: printed again without telling
        tick(&db, id, "nachdruck", true).unwrap();
        end(start(), "finished");
        assert_eq!(send_now(&db).await, 0);

        tick(&db, id, "packen", true).unwrap();
        db.set_order_parcel(id, "DHL", "0034 0434 1610 9400 0001").unwrap();
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(send_now(&db).await, 1);
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("wir haben dein Paket mit „Halter V2“ verschickt.") && mail.contains("Es kommt mit DHL, die Sendungsnummer ist 00340434161094000001."), "{mail}");
        assert!(mail.contains("piececode=00340434161094000001"), "{mail}");
        tick(&db, id, "versand", false).unwrap();
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(send_now(&db).await, 0, "never twice");
        let kinds: Vec<String> = db.mail_log(id).unwrap().into_iter().rev().map(|m| m.kind).collect();
        assert_eq!(kinds, ["bezahlt", "druck_start", "druck_fertig", "versendet"]);
    }

    #[tokio::test]
    async fn picked_up_and_paid_in_cash() {
        let db = Db::open_memory();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        let id = order(&db, false);
        crate::quotes::write_invoice(&db, id, &InvoiceInput { payment: "bar".into(), ..Default::default() }).unwrap();
        tick(&db, id, "drucken", true).unwrap();
        tick(&db, id, "packen", true).unwrap();
        assert_eq!(rows(&db, id), ["abholbereit wartet"], "it went on before the other mail was out");
        assert_eq!(send_now(&db).await, 1);
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("liegt zur Abholung bereit") && mail.contains("Die 15,00 € kannst du bei der Abholung bar bezahlen."), "{mail}");
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(send_now(&db).await, 0, "the customer was there");
    }

    #[tokio::test]
    async fn only_what_is_switched_on_and_never_for_the_marketplaces() {
        let db = Db::open_memory();
        let (port, _rx) = smtp().await;
        let id = order(&db, true);
        tick(&db, id, "drucken", true).unwrap();
        assert!(rows(&db, id).is_empty(), "no mail account");
        use_port(&db, port);
        tick(&db, id, "drucken", true).unwrap();
        assert_eq!(rows(&db, id), ["druck_fertig wartet"]);
        decide(&db, id, "druck_fertig", false).unwrap();
        tick(&db, id, "drucken", true).unwrap();
        assert_eq!((rows(&db, id), send_now(&db).await), (vec!["druck_fertig aus".to_string()], 0));

        let s = MailSettings { tell_shipped: false, ..db.mail_settings() };
        db.save_mail_settings(&s).unwrap();
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(rows(&db, id), ["druck_fertig aus"]);

        // cancelled before it went out
        db.save_mail_settings(&MailSettings { tell_shipped: true, ..s }).unwrap();
        let id = order(&db, true);
        tick(&db, id, "versand", true).unwrap();
        assert_eq!(rows(&db, id), ["versendet wartet"]);
        db.set_order_status(id, "storniert").unwrap();
        assert_eq!((send_now(&db).await, rows(&db, id).len()), (0, 0));

        // eBay tells its buyers itself
        let input = OrderInput { title: "eBay: Vase".into(), customer_name: "Max".into(), customer_email: "x@members.ebay.de".into(), ..Default::default() };
        let sale = db.create_request(&input, "ebay", "1-1", "", "de").unwrap();
        db.add_item(sale, &ItemInput { description: "Vase".into(), quantity: Some(1.0), unit_price: 9.0, ..Default::default() }).unwrap();
        tick(&db, sale, "versand", true).unwrap();
        assert!(rows(&db, sale).is_empty());
    }

    #[tokio::test]
    async fn a_mail_that_fails_is_up_to_the_owner_in_the_end() {
        let db = Db::open_memory();
        // a port nobody listens on
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        use_port(&db, port);
        let id = order(&db, true);
        tick(&db, id, "drucken", true).unwrap();
        for _ in 0..=RETRY_MINUTES.len() {
            assert_eq!(send_now(&db).await, 0);
        }
        let waits = || db.customer_mail(&db.order(id).unwrap().unwrap()).unwrap();
        assert_eq!(waits().map(|w| (w.status, w.to)), Some(("fehler".into(), "max@example.org".into())));
        assert_eq!(crate::workflow::todo(&db).unwrap()[0].warn.as_deref(), Some("Die E-Mail „Druck fertig“ ging nicht an den Kunden raus."));
        assert_eq!((send_now(&db).await, db.mail_log(id).unwrap().len()), (0, RETRY_MINUTES.len() + 1), "Layra gave up");
        decide(&db, id, "druck_fertig", true).unwrap();
        assert_eq!(waits().unwrap().status, "wartet");
        decide(&db, id, "druck_fertig", false).unwrap();
        assert_eq!(waits(), None);
    }

    #[test]
    fn mails_about_prints_wait_for_the_morning() {
        let at = |t: &str| daytime(NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M").unwrap()).format("%d. %H:%M").to_string();
        assert_eq!([at("2026-12-26 07:59"), at("2026-12-26 08:00"), at("2026-12-26 20:59")], ["26. 08:00", "26. 08:00", "26. 20:59"]);
        assert_eq!([at("2026-12-26 21:00"), at("2026-12-31 23:30"), at("2027-01-01 00:10")], ["27. 08:00", "01. 08:00", "01. 08:00"]);
    }
}
