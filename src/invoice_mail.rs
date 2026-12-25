//! Sends the invoices of paid eBay and Etsy orders to the buyers by mail. The import puts an
//! invoice into the queue once the money arrived; every invoice is queued only once.

use crate::db::{now, Db, DbResult};
use crate::mail::{Attachment, Mail};
use crate::orders::{Company, Invoice};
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

pub(crate) fn from_now(d: chrono::Duration) -> String {
    (chrono::Utc::now() + d).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl Db {
    /// Puts a paid invoice into the queue, unless it was queued or mailed before.
    pub fn queue_invoice_mail(&self, invoice_id: i64) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO invoice_mails (invoice_id, status, next_try, created) VALUES (?1, 'wartet', ?2, ?2) ON CONFLICT(invoice_id) DO NOTHING",
                params![invoice_id, now()],
            )
            .map_err(err)?;
        Ok(())
    }

    /// The invoice went out (also by hand): the queue leaves it alone.
    pub fn invoice_mail_sent(&self, invoice_id: i64) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO invoice_mails (invoice_id, status, next_try, created) VALUES (?1, 'gesendet', ?2, ?2)
                 ON CONFLICT(invoice_id) DO UPDATE SET status = excluded.status",
                params![invoice_id, now()],
            )
            .map_err(err)?;
        Ok(())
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
    })
}

/// Subject and text for a paid invoice, worded like the dialog "Rechnung per Mail senden".
fn text(c: &Company, inv: &Invoice, language: &str) -> (String, String) {
    let en = language == "en";
    let firm = match c.name.trim() {
        "" if en => "us",
        "" => "uns",
        n => n,
    };
    let (name, number, total, sig) = (inv.customer_name.trim(), &inv.number, crate::invoice::money(inv.total), crate::mail::signature(c));
    if en {
        (
            format!("Your invoice {number} from {firm}"),
            format!("Hello {name},\n\nplease find invoice {number} of {total} attached. The amount has already been paid, thank you!\n\nBest regards\n{sig}"),
        )
    } else {
        (
            format!("Deine Rechnung {number} von {firm}"),
            format!("Hallo {name},\n\nim Anhang findest du die Rechnung {number} über {total}. Der Betrag ist bereits bezahlt, vielen Dank!\n\nViele Grüße\n{sig}"),
        )
    }
}

/// Sends the waiting invoices. Returns how many went out.
async fn send_due(db: &Db) -> DbResult<usize> {
    if !db.mail_settings().configured() {
        return Ok(0);
    }
    let mut sent = 0;
    for (id, tries) in db.invoice_mails_due()? {
        // cancelled or set back to open in the meantime: nothing to send
        let Some(inv) = db.invoice(id)?.filter(|i| i.status == "bezahlt") else {
            db.invoice_mail_failed(id, tries, false)?;
            continue;
        };
        let order = inv.order_id.and_then(|o| db.order(o).ok().flatten());
        let (subject, body) = text(&db.company(), &inv, order.map(|o| o.language).unwrap_or_default().as_str());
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
                db.invoice_mail_sent(id)?;
                sent += 1;
            }
            Err(_) => db.invoice_mail_failed(id, tries, true)?,
        }
    }
    Ok(sent)
}

/// Every minute: invoices waiting for their mail.
pub async fn run(db: std::sync::Arc<Db>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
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
        db.invoice_mail_sent(by_hand).unwrap();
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
