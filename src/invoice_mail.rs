//! Sends invoices to the customers by mail. The import of eBay and Etsy orders puts an invoice into
//! the queue once the money arrived, for other orders it is queued when it is written. Every
//! invoice is queued only once.

use crate::db::{now, Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::mail::{Attachment, Draft, Mail};
use crate::orders::{order_number, Invoice};
use crate::sql::params;
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS invoice_mails (
    invoice_id INTEGER PRIMARY KEY,
    status     TEXT NOT NULL,
    tries      INTEGER NOT NULL DEFAULT 0,
    next_try   TEXT NOT NULL,
    created    TEXT NOT NULL
);
"#;

/// Minutes until the next attempt after the 1st, 2nd … failure; then Layra gives up.
pub(crate) const RETRY_MINUTES: &[i64] = &[5, 30, 120, 480];
/// Older invoices are not sent any more, e.g. when a mail account is only set up weeks later.
pub(crate) const MAX_AGE_DAYS: i64 = 3;

/// An invoice was queued.
static QUEUED: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn from_now(d: chrono::Duration) -> String {
    (chrono::Utc::now() + d).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl Db {
    /// Puts an invoice into the queue, unless it was queued or mailed before.
    pub fn queue_invoice_mail(&self, invoice_id: i64) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO invoice_mails (invoice_id, status, next_try, created) VALUES (?1, 'wartet', ?2, ?2) ON CONFLICT(invoice_id) DO NOTHING",
                params![invoice_id, now()],
            )
            .map_err(err)?;
        QUEUED.notify_one();
        Ok(())
    }

    /// The invoice went out (also by hand): the queue leaves it alone. If it is paid, the mail said
    /// so.
    pub fn invoice_mail_sent(&self, inv: &Invoice) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO invoice_mails (invoice_id, status, next_try, created) VALUES (?1, 'gesendet', ?2, ?2)
                 ON CONFLICT(invoice_id) DO UPDATE SET status = excluded.status",
                params![inv.id, now()],
            )
            .map_err(err)?;
        match inv.order_id {
            Some(o) if inv.status == "bezahlt" => self.customer_knows(o, "bezahlt"),
            _ => Ok(()),
        }
    }

    /// Of an invoice of this order: wartet, gesendet or fehler, empty if it never was in the queue.
    pub fn order_invoice_mail(&self, order_id: i64, invoice_id: i64) -> DbResult<String> {
        let sql = format!("SELECT m.invoice_id, m.status, i.order_id FROM invoice_mails m JOIN invoices i ON i.id = m.invoice_id WHERE i.order_id {IN_LIST}");
        let mails: Vec<(i64, String)> = self.select_of(Of::Order, "invoice_mail", order_id, &sql, |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(mails.into_iter().find(|m| m.0 == invoice_id).map(|m| m.1).unwrap_or_default())
    }

    /// (invoice, attempts so far)
    fn invoice_mails_due(&self) -> DbResult<Vec<(i64, i64)>> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT invoice_id, tries FROM invoice_mails WHERE status = 'wartet' AND next_try <= ?1 AND created >= ?2 ORDER BY invoice_id")
            .map_err(err)?;
        let rows = st.query_map(params![now(), from_now(-chrono::Duration::days(MAX_AGE_DAYS))], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    #[cfg(test)]
    pub fn waiting_invoice_mails(&self) -> Vec<i64> {
        self.invoice_mails_due().unwrap().into_iter().map(|x| x.0).collect()
    }

    fn invoice_mail_failed(&self, invoice_id: i64, tries: i64, retry: bool) -> DbResult<()> {
        let wait = RETRY_MINUTES.get(tries as usize).filter(|_| retry);
        self.c()
            .execute(
                "UPDATE invoice_mails SET status = ?2, tries = ?3, next_try = ?4 WHERE invoice_id = ?1",
                params![
                    invoice_id,
                    if wait.is_some() { "wartet" } else { "fehler" },
                    tries + 1,
                    from_now(chrono::Duration::minutes(wait.copied().unwrap_or(0)))
                ],
            )
            .map_err(err)?;
        Ok(())
    }
}

/// The invoice as a mail with the PDF.
pub fn with_pdf(db: &Db, inv: &Invoice, to: String, subject: String, body: String) -> DbResult<Mail> {
    let pdf = crate::invoice::render(inv, &db.company(), db.logo().as_deref())?;
    let name: String = inv.number.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    Ok(Mail {
        to,
        subject,
        body,
        reply_to: None,
        attachments: vec![Attachment { name: format!("Rechnung-{name}.pdf"), content_type: "application/pdf".into(), data: pdf }],
        to_customer: true,
        answers: None,
    })
}

/// Subject and text of the mail with an invoice. Whoever ordered in the shop or from the owner
/// also reads how it goes on, buyers of an article on eBay or Etsy only get the invoice.
pub fn draft(db: &Db, inv: &Invoice) -> DbResult<Draft> {
    let order = inv.order_id.map(|o| db.order(o)).transpose()?.flatten();
    let company = db.company();
    let Some(o) = &order else { return Ok(crate::mail::invoice_draft(&company, None, inv, "", None, "de")) };
    if matches!(o.source.as_str(), "ebay" | "etsy") {
        return Ok(crate::mail::invoice_draft(&company, None, inv, "", None, &o.language));
    }
    let n = crate::workflow::news(db, o)?;
    let status = db.shop_settings().status_url(&order_number(o.id)).filter(|_| n.asked);
    Ok(crate::mail::invoice_draft(&company, Some(o), inv, n.next, status.as_deref(), &o.language))
}

/// Whether the invoice may go out by itself: not cancelled, and paid if it was bought on eBay or Etsy.
fn ready(db: &Db, inv: &Invoice) -> DbResult<bool> {
    if inv.status != "offen" {
        return Ok(inv.status == "bezahlt");
    }
    let order = inv.order_id.map(|o| db.order(o)).transpose()?.flatten();
    Ok(match order {
        Some(o) => !crate::workflow::news(db, &o)?.sold,
        None => false,
    })
}

/// Sends the waiting invoices. Returns how many went out.
pub(crate) async fn send_due(db: &Db) -> DbResult<usize> {
    if !db.mail_settings().configured() {
        return Ok(0);
    }
    let mut sent = 0;
    for (id, tries) in db.invoice_mails_due()? {
        // cancelled or set back to open in the meantime: nothing to send
        let inv = match db.invoice(id)? {
            Some(i) if ready(db, &i)? => i,
            _ => {
                db.invoice_mail_failed(id, tries, false)?;
                continue;
            }
        };
        let Draft { subject, body } = draft(db, &inv)?;
        let to = inv.customer_email.trim().to_string();
        if to.is_empty() {
            db.log_mail(inv.order_id, "rechnung", "", &subject, Some("Die Bestellung enthält keine E-Mail-Adresse des Käufers"));
            db.invoice_mail_failed(id, tries, false)?;
            continue;
        }
        let mail = match with_pdf(db, &inv, to, subject, body) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("Rechnung {} nicht als PDF erstellt: {e}", inv.number);
                db.invoice_mail_failed(id, tries, true)?;
                continue;
            }
        };
        match crate::mail::send_logged(db, inv.order_id, "rechnung", mail).await {
            Ok(()) => {
                db.invoice_mail_sent(&inv)?;
                sent += 1;
            }
            Err(_) => db.invoice_mail_failed(id, tries, true)?,
        }
    }
    Ok(sent)
}

/// Every minute, and as soon as one is queued: invoices waiting for their mail.
pub async fn run(db: std::sync::Arc<Db>) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
            _ = QUEUED.notified() => {}
        }
        let _busy = crate::tasks::busy().await;
        if let Err(e) = send_due(&db).await {
            tracing::warn!("Rechnungsversand: {e}");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::orders::{ItemInput, OrderInput};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn paid_invoice(db: &Db, email: &str) -> (i64, i64) {
        let o = db.create_order(&OrderInput { title: "x".into(), customer_name: "Max Muster".into(), customer_email: email.into(), ..Default::default() }).unwrap();
        db.add_item(o, &ItemInput { job_id: None, description: "Vase".into(), quantity: Some(1.0), unit_price: 12.5, cost: 0.0 }).unwrap();
        let i = db.create_invoice(o, &Default::default()).unwrap();
        db.set_invoice_status(i, "bezahlt", None).unwrap();
        (o, i)
    }

    /// A mail server that hands out every message it takes.
    pub(crate) async fn smtp() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 test\r\n").await.unwrap();
                let (mut data, mut msg) = (false, String::new());
                while let Ok(Some(line)) = lines.next_line().await {
                    if data {
                        if line == "." {
                            data = false;
                            let _ = tx.send(std::mem::take(&mut msg));
                            w.write_all(b"250 ok\r\n").await.unwrap();
                        } else {
                            msg += &line;
                            msg.push('\n');
                        }
                        continue;
                    }
                    data = line == "DATA";
                    let reply: &[u8] = if data { b"354 go\r\n" } else if line == "QUIT" { b"221 bye\r\n" } else { b"250 ok\r\n" };
                    let _ = w.write_all(reply).await;
                }
            }
        });
        (port, rx)
    }

    /// A mail with the transfer encoding of its text undone.
    pub(crate) fn plain(mail: &str) -> String {
        let mail = mail.replace("=\n", "");
        let mut parts = mail.split('=');
        let mut out = parts.next().unwrap_or("").as_bytes().to_vec();
        for p in parts {
            match p.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(b) => {
                    out.push(b);
                    out.extend(&p.as_bytes()[2..]);
                }
                None => out.extend(format!("={p}").as_bytes()),
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub(crate) fn use_port(db: &Db, port: u16) {
        let s = crate::mail::MailSettings { host: "127.0.0.1".into(), port, security: "none".into(), from_email: "shop@example.org".into(), ..Default::default() };
        db.save_mail_settings(&s).unwrap();
    }

    #[tokio::test]
    async fn sends_each_paid_invoice_once() {
        let db = Db::open_memory();
        let (order, inv) = paid_invoice(&db, "max@example.org");
        db.queue_invoice_mail(inv).unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 0, "no mail account yet: it waits");
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        assert_eq!(send_due(&db).await.unwrap(), 1);
        let mail = rx.recv().await.unwrap();
        assert!(mail.contains("To: max@example.org") && mail.contains("application/pdf") && mail.contains("Rechnung-"), "{mail}");
        let log = db.mail_log(order).unwrap();
        assert_eq!((log.len(), log[0].kind.as_str(), log[0].error.as_deref()), (1, "rechnung", None));
        db.queue_invoice_mail(inv).unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 0, "never twice");

        // mailed by hand before its turn, or cancelled: not sent
        let (_, by_hand) = paid_invoice(&db, "a@example.org");
        db.queue_invoice_mail(by_hand).unwrap();
        db.invoice_mail_sent(&db.invoice(by_hand).unwrap().unwrap()).unwrap();
        let (_, cancelled) = paid_invoice(&db, "b@example.org");
        db.queue_invoice_mail(cancelled).unwrap();
        db.set_invoice_status(cancelled, "storniert", None).unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 0);

        // without an address the order says why nothing was sent
        let (order, none) = paid_invoice(&db, "");
        db.queue_invoice_mail(none).unwrap();
        assert_eq!(send_due(&db).await.unwrap(), 0);
        assert_eq!(send_due(&db).await.unwrap(), 0);
        let log = db.mail_log(order).unwrap();
        assert_eq!(log.len(), 1);
        assert!(log[0].error.is_some());
    }

    #[tokio::test]
    async fn retries_later_and_gives_up_in_the_end() {
        let db = Db::open_memory();
        // a port nobody listens on
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        use_port(&db, port);
        let (order, inv) = paid_invoice(&db, "max@example.org");
        db.queue_invoice_mail(inv).unwrap();
        for n in 1..=RETRY_MINUTES.len() + 2 {
            send_due(&db).await.unwrap();
            assert_eq!(send_due(&db).await.unwrap(), 0);
            assert_eq!(db.mail_log(order).unwrap().len(), n.min(RETRY_MINUTES.len() + 1), "one attempt, then a break");
            db.c().execute("UPDATE invoice_mails SET next_try = created", params![]).unwrap();
        }
    }
}
