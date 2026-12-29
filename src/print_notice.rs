//! Tells the owner by mail when a print needs a hand: it stands still, its printer is gone, it
//! failed or stopped without a word. On request also when a print is done.

use crate::db::{now, Db, DbResult, Job};
use crate::invoice_mail::{from_now, MAX_AGE_DAYS, RETRY_MINUTES};
use crate::mail::{Mail, MailSettings};
use crate::orders::order_number;
use crate::sql::params;
use crate::tracker::{Live, LivePrinter};
use chrono::{DateTime, Local};
use serde_json::Value;
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS print_notices (
    job_id   INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    kind     TEXT NOT NULL,
    reason   TEXT NOT NULL,
    status   TEXT NOT NULL,
    tries    INTEGER NOT NULL DEFAULT 0,
    next_try TEXT NOT NULL,
    created  TEXT NOT NULL,
    PRIMARY KEY (job_id, kind)
);
"#;

/// Kind in the mail log.
const KIND: &str = "druck";
/// Kinds of notices.
const PAUSED: &str = "pause";
const GONE: &str = "weg";
const FAILED: &str = "fehler";
const DONE: &str = "fertig";
/// Minutes before the mail: somebody changes the filament, or the network was gone for a moment.
/// A silent AnkerMake print is closed after 20 minutes, the mail has to go out before that.
const PAUSED_MINUTES: i64 = 5;
const GONE_MINUTES: i64 = 15;
/// A print that ended longer ago is no news, e.g. after the mails were switched on.
const JUST_ENDED_MINUTES: i64 = 60;

struct Due {
    job: Job,
    kind: String,
    /// What the printer says, may be empty.
    reason: String,
    /// Since when it stands still, or the end of the print.
    since: String,
    tries: i64,
}

/// What is wrong with a running print: nothing, or the kind of notice and the words of the printer.
/// `silent` is the time since its last message.
fn trouble(p: Option<&LivePrinter>, silent: Duration) -> Option<(&'static str, String)> {
    let Some(p) = p else { return Some((GONE, String::new())) };
    // nothing changes while a print stands still, so silence means nothing then
    if p.online && p.state.get("printState").and_then(Value::as_str) == Some("paused") {
        return Some((PAUSED, words(&p.state)));
    }
    let gone = !p.online || silent >= Duration::from_secs(GONE_MINUTES as u64 * 60);
    // switched off right after the end, only the last message got lost
    let as_good_as_done = p.state.get("progress").and_then(Value::as_f64).is_some_and(|v| v >= 99.0);
    (gone && !as_good_as_done).then(|| (GONE, String::new()))
}

/// The message of the printer, on one line.
fn words(state: &Value) -> String {
    let text = state.get("message").and_then(Value::as_str).unwrap_or("");
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(200).collect()
}

impl Db {
    fn add_print_notice(&self, job: i64, kind: &str, reason: &str, since: &str, due: &str) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO print_notices (job_id, kind, reason, status, next_try, created) VALUES (?1, ?2, ?3, 'wartet', ?4, ?5)
                 ON CONFLICT(job_id, kind) DO NOTHING",
                params![job, kind, reason, due, since],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Notes what stands still. A print that went on gets no mail, and its next pause counts as a
    /// new one. A printer that comes and goes is told once per print.
    fn queue_standing_prints(&self, live: &Live) -> DbResult<()> {
        for printer in self.printing()? {
            let Some(job) = self.running_job(&printer)? else { continue };
            let (wrong, silent) = {
                let live = live.read().unwrap_or_else(|p| p.into_inner());
                let p = live.get(&printer);
                let silent = p.map_or(Duration::ZERO, |p| p.updated.elapsed());
                (trouble(p, silent), silent)
            };
            let kind = wrong.as_ref().map_or("", |w| w.0);
            if kind != GONE {
                let sql = "DELETE FROM print_notices WHERE job_id = ?1 AND ((kind = 'weg' AND status = 'wartet') OR (kind = 'pause' AND ?2 <> 'pause'))";
                self.c().execute(sql, params![job.id, kind]).map_err(err)?;
            }
            if let Some((kind, reason)) = wrong {
                let (ago, wait) = if kind == GONE { (chrono::Duration::from_std(silent).map_err(err)?, GONE_MINUTES) } else { (chrono::Duration::zero(), PAUSED_MINUTES) };
                self.add_print_notice(job.id, kind, &reason, &from_now(-ago), &from_now(chrono::Duration::minutes(wait) - ago))?;
            }
        }
        Ok(())
    }

    /// Notes the prints that just ended in one of these ways.
    fn queue_ended_prints(&self, live: &Live, kind: &str) -> DbResult<()> {
        let how = if kind == DONE { "j.status = 'finished'" } else { "j.status IN ('failed', 'ended')" };
        let rows = self
            .c()
            .query_all(
                &format!(
                    "SELECT j.id, j.printer FROM jobs j WHERE {how} AND j.manual = 0 AND j.ended >= ?1
                     AND NOT EXISTS (SELECT 1 FROM print_notices n WHERE n.job_id = j.id AND (n.kind = ?2 OR (n.kind = 'weg' AND n.status = 'gesendet')))"
                ),
                params![from_now(-chrono::Duration::minutes(JUST_ENDED_MINUTES)), kind],
            )
            .map_err(err)?;
        for r in rows {
            let (id, printer): (i64, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
            // the printer keeps its message until the next print
            let reason = {
                let live = live.read().unwrap_or_else(|p| p.into_inner());
                let state = live.get(&printer).map(|p| &p.state).filter(|s| s.get("printState").and_then(Value::as_str) == Some("error"));
                state.filter(|_| kind == FAILED).map(words).unwrap_or_default()
            };
            self.add_print_notice(id, kind, &reason, &now(), &now())?;
        }
        Ok(())
    }

    fn print_notices_due(&self) -> DbResult<Vec<Due>> {
        let rows = self
            .c()
            .query_all(
                "SELECT job_id, kind, reason, created, tries FROM print_notices WHERE status = 'wartet' AND next_try <= ?1 AND created >= ?2 ORDER BY created, job_id",
                params![now(), from_now(-chrono::Duration::days(MAX_AGE_DAYS))],
            )
            .map_err(err)?;
        let mut due = Vec::new();
        for r in rows {
            let Some(job) = self.job(r.get(0).map_err(err)?)? else { continue };
            let mut d = Due { job, kind: r.get(1).map_err(err)?, reason: r.get(2).map_err(err)?, since: r.get(3).map_err(err)?, tries: r.get(4).map_err(err)? };
            if d.kind == FAILED || d.kind == DONE {
                d.since = d.job.ended.clone().unwrap_or(d.since);
            } else if d.job.status != "running" {
                // cancelled or gone on in the meantime
                self.set_print_notice(&d, "entfallen", 0)?;
                continue;
            }
            due.push(d);
        }
        Ok(due)
    }

    fn set_print_notice(&self, d: &Due, status: &str, wait_minutes: i64) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE print_notices SET status = ?3, tries = ?4, next_try = ?5 WHERE job_id = ?1 AND kind = ?2",
                params![d.job.id, d.kind, status, d.tries + 1, from_now(chrono::Duration::minutes(wait_minutes))],
            )
            .map(|_| ())
            .map_err(err)
    }

    /// Subject and text about one print.
    fn print_notice_text(&self, d: &Due) -> DbResult<(String, String)> {
        let printer = self.printer(&d.job.printer)?.map(|p| p.display_name.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| d.job.printer.clone());
        let file = d.job.filename.split_whitespace().collect::<Vec<_>>().join(" ");
        let (name, print) = if file.is_empty() { ("Druck", "Der Druck".to_string()) } else { (file.as_str(), format!("Der Druck „{file}“")) };
        let (since, at) = (clock(&d.since, "seit", "seit dem"), clock(&d.since, "um", "am"));
        let (subject, mut text) = match d.kind.as_str() {
            PAUSED => (format!("Druck steht: {name} auf {printer}"), format!("{print} auf {printer} ist {since} angehalten. Schau nach, ob Filament fehlt oder etwas klemmt.")),
            GONE => (
                format!("Drucker nicht erreichbar: {printer}"),
                format!("Layra hört {since} nichts mehr von {printer}, dabei läuft dort {}. Schau nach, ob der Drucker an ist. Druckt er weiter, fehlt nur die Verbindung zu Layra.", print.replacen("Der", "der", 1)),
            ),
            FAILED if d.job.status == "failed" => (format!("Druck fehlgeschlagen: {name} auf {printer}"), format!("{print} auf {printer} ist {at} fehlgeschlagen.")),
            FAILED => (
                format!("Druck unterbrochen: {name} auf {printer}"),
                format!("{print} auf {printer} ist {since} zu Ende, aber der Drucker hat nicht gemeldet, ob er fertig wurde. Vielleicht ist der Drucker zwischendurch neu gestartet."),
            ),
            _ => (format!("Druck fertig: {name} auf {printer}"), format!("{print} auf {printer} ist {since} fertig.")),
        };
        if !d.reason.is_empty() {
            text += &format!(" Der Drucker meldet: „{}“.", d.reason.trim_end_matches('.'));
        }
        if let Some(o) = self.job_order(d.job.id)?.map(|id| self.order(id)).transpose()?.flatten() {
            let title = o.title.split_whitespace().collect::<Vec<_>>().join(" ");
            text += &format!(" Er gehört zu {}{}.", order_number(o.id), if title.is_empty() { String::new() } else { format!(" ({title})") });
        }
        Ok((subject, text))
    }
}

/// "seit 14:32 Uhr", on another day "seit dem 28.12. um 14:32 Uhr".
fn clock(ts: &str, today: &str, on_day: &str) -> String {
    let t = DateTime::parse_from_rfc3339(ts).map_or_else(|_| Local::now(), |t| t.with_timezone(&Local));
    if t.date_naive() == Local::now().date_naive() {
        format!("{today} {}", t.format("%H:%M Uhr"))
    } else {
        format!("{on_day} {}", t.format("%d.%m. um %H:%M Uhr"))
    }
}

/// Looks at the prints and sends what is due, all in one mail. Returns how many notices it holds.
async fn check(db: &Db, live: &Live) -> DbResult<usize> {
    let settings: MailSettings = db.mail_settings();
    if !settings.configured() {
        return Ok(0);
    }
    if settings.notify_print {
        db.queue_standing_prints(live)?;
        db.queue_ended_prints(live, FAILED)?;
    }
    if settings.notify_done {
        db.queue_ended_prints(live, DONE)?;
    }
    let mut due = db.print_notices_due()?;
    // switched off in the meantime
    due.retain(|d| if d.kind == DONE { settings.notify_done } else { settings.notify_print });
    if due.is_empty() {
        return Ok(0);
    }
    let texts = due.iter().map(|d| db.print_notice_text(d)).collect::<DbResult<Vec<_>>>()?;
    let subject = if let [one] = &texts[..] { one.0.clone() } else { format!("Neues von {} Drucken", texts.len()) };
    let mut body = texts.into_iter().map(|t| t.1).collect::<Vec<_>>().join("\n\n");
    let link = settings.page("#printers");
    if !link.is_empty() {
        body += &format!("\n\nZu den Druckern in Layra: {link}");
    }
    body += "\n\nWann diese Mail kommt, stellst du in Layra unter Einstellungen › E-Mail ein.\n";
    let m = Mail { to: settings.owner_email_or_from(), subject, body, ..Default::default() };
    let sent = crate::mail::send_logged(db, None, KIND, m).await.is_ok();
    for d in &due {
        match RETRY_MINUTES.get(d.tries as usize) {
            _ if sent => db.set_print_notice(d, "gesendet", 0)?,
            Some(wait) => db.set_print_notice(d, "wartet", *wait)?,
            None => db.set_print_notice(d, "fehler", 0)?,
        }
    }
    Ok(if sent { due.len() } else { 0 })
}

/// Looks every minute.
pub async fn run(db: std::sync::Arc<Db>, live: Live) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let _busy = crate::tasks::busy().await;
        if let Err(e) = check(&db, &live).await {
            tracing::warn!("Hinweise auf Drucke: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{plain, smtp, use_port};
    use crate::tracker::handle_message;
    use serde_json::json;

    fn says(db: &Db, live: &Live, printer: &str, state: &str, message: &str) {
        let v = json!({ "printState": state, "filename": "vase.gcode", "available": true, "message": message, "filamentUsed": 10.0, "printDuration": 60.0 });
        handle_message(db, live, "s2m", &format!("s2m/{printer}/state"), v.to_string().as_bytes());
    }

    fn reachable(db: &Db, live: &Live, printer: &str, on: &str) {
        handle_message(db, live, "s2m", &format!("s2m/{printer}/availability"), on.as_bytes());
    }

    /// The waiting notices are that much older.
    fn later(db: &Db, minutes: i64) {
        let c = db.c();
        for r in c.query_all("SELECT job_id, kind, next_try, created FROM print_notices WHERE status = 'wartet'", []).unwrap() {
            let (job, kind, due, since): (i64, String, String, String) = (r.get(0).unwrap(), r.get(1).unwrap(), r.get(2).unwrap(), r.get(3).unwrap());
            let back = |t: &str| (DateTime::parse_from_rfc3339(t).unwrap().to_utc() - chrono::Duration::minutes(minutes)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
            c.execute("UPDATE print_notices SET next_try = ?3, created = ?4 WHERE job_id = ?1 AND kind = ?2", params![job, kind, back(&due), back(&since)]).unwrap();
        }
    }

    #[test]
    fn what_is_wrong() {
        let (short, long) = (Duration::from_secs(60), Duration::from_secs(16 * 60));
        let printer = |online: bool, state: &str| {
            let mut p = LivePrinter::new(online);
            p.state = json!({ "printState": state, "message": " Filament \n runout " });
            p
        };
        let kind = |p: Option<LivePrinter>, silent| trouble(p.as_ref(), silent).map(|t| t.0);
        assert_eq!(kind(Some(printer(true, "printing")), short), None);
        assert_eq!(kind(Some(printer(true, "printing")), long), Some(GONE));
        assert_eq!(kind(Some(printer(false, "printing")), short), Some(GONE));
        assert_eq!(kind(Some(printer(false, "paused")), short), Some(GONE));
        assert_eq!(kind(None, short), Some(GONE), "not a word since the start of Layra");
        let mut done = printer(false, "printing");
        done.state["progress"] = json!(99.6);
        assert_eq!(kind(Some(done), long), None, "switched off after the end");
        assert_eq!(trouble(Some(&printer(true, "paused")), long), Some((PAUSED, "Filament runout".into())));
    }

    #[tokio::test]
    async fn a_print_that_stands_still() {
        let (db, live) = (Db::open_memory(), Live::default());
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        says(&db, &live, "u1", "printing", "");
        assert_eq!(check(&db, &live).await.unwrap(), 0);
        says(&db, &live, "u1", "paused", "Filament runout");
        assert_eq!(check(&db, &live).await.unwrap(), 0, "maybe it goes on in a moment");
        later(&db, 6);
        says(&db, &live, "u1", "printing", "");
        assert_eq!(check(&db, &live).await.unwrap(), 0, "it did");
        for reason in ["Filament runout", ""] {
            says(&db, &live, "u1", "paused", reason);
            assert_eq!(check(&db, &live).await.unwrap(), 0);
            later(&db, 6);
            assert_eq!(check(&db, &live).await.unwrap(), 1, "every pause counts");
            let mail = plain(&rx.recv().await.unwrap());
            assert!(mail.contains("Der Druck „vase.gcode“ auf u1 ist seit") && mail.contains("To: shop@example.org"), "{mail}");
            assert_eq!(mail.contains("meldet: „Filament runout“."), !reason.is_empty(), "{mail}");
            assert_eq!(check(&db, &live).await.unwrap(), 0, "once per pause");
            // a bad connection is not a new pause
            reachable(&db, &live, "u1", "offline");
            assert_eq!(check(&db, &live).await.unwrap(), 0);
            reachable(&db, &live, "u1", "online");
            assert_eq!(check(&db, &live).await.unwrap(), 0);
            later(&db, 20);
            assert_eq!(check(&db, &live).await.unwrap(), 0);
            says(&db, &live, "u1", "printing", "");
            assert_eq!(check(&db, &live).await.unwrap(), 0);
        }

        // switched off in the middle of the print
        reachable(&db, &live, "u1", "offline");
        assert_eq!(check(&db, &live).await.unwrap(), 0);
        later(&db, 14);
        assert_eq!(check(&db, &live).await.unwrap(), 0, "not yet");
        later(&db, 2);
        assert_eq!(check(&db, &live).await.unwrap(), 1);
        assert!(plain(&rx.recv().await.unwrap()).contains("nichts mehr von u1, dabei läuft dort der Druck „vase.gcode“."));
        reachable(&db, &live, "u1", "online");
        assert_eq!(check(&db, &live).await.unwrap(), 0);
        reachable(&db, &live, "u1", "offline");
        assert_eq!(check(&db, &live).await.unwrap(), 0);
        later(&db, 16);
        assert_eq!(check(&db, &live).await.unwrap(), 0, "once per print");
        // it is on again and knows nothing of the print
        says(&db, &live, "u1", "standby", "");
        assert_eq!(db.jobs(1).unwrap()[0].status, "ended");
        assert_eq!(check(&db, &live).await.unwrap(), 0, "told already");
    }

    #[tokio::test]
    async fn prints_that_ended() {
        let (db, live) = (Db::open_memory(), Live::default());
        for (printer, end) in [("a", "error"), ("b", "complete"), ("c", "cancelled")] {
            says(&db, &live, printer, "printing", "");
            says(&db, &live, printer, end, "Lost communication with MCU.");
        }
        assert_eq!(check(&db, &live).await.unwrap(), 0, "no mail account yet");
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        assert_eq!(check(&db, &live).await.unwrap(), 1, "only the failed one");
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("auf a ist um") && mail.contains("fehlgeschlagen. Der Drucker meldet: „Lost communication with MCU“."), "{mail}");

        db.save_mail_settings(&MailSettings { notify_done: true, ..db.mail_settings() }).unwrap();
        let order = db.create_order(&crate::orders::OrderInput { title: "Vase für Max".into(), ..Default::default() }).unwrap();
        let done = db.jobs(10).unwrap().into_iter().find(|j| j.status == "finished").unwrap();
        db.c().execute("INSERT INTO order_jobs (job_id, order_id, created) VALUES (?1, ?2, ?3)", params![done.id, order, now()]).unwrap();
        says(&db, &live, "d", "printing", "");
        says(&db, &live, "d", "standby", "");
        assert_eq!(check(&db, &live).await.unwrap(), 2, "both in one mail");
        let mail = plain(&rx.recv().await.unwrap());
        assert!(mail.contains("Subject: Neues von 2 Drucken") && mail.contains("auf b ist seit") && mail.contains(&format!("Er gehört zu {} (Vase für Max).", order_number(order))), "{mail}");
        assert!(mail.contains("ob er fertig wurde"), "{mail}");
        assert_eq!(check(&db, &live).await.unwrap(), 0);

        // switched off, and prints that ended long ago or were typed in by hand
        db.save_mail_settings(&MailSettings { notify_done: false, notify_print: false, ..db.mail_settings() }).unwrap();
        for printer in ["e", "f"] {
            says(&db, &live, printer, "printing", "");
            says(&db, &live, printer, "error", "");
        }
        assert_eq!(check(&db, &live).await.unwrap(), 0);
        db.c().execute("UPDATE jobs SET ended = ?1 WHERE printer = 'e'", params![from_now(chrono::Duration::minutes(-90))]).unwrap();
        db.c().execute("UPDATE jobs SET manual = 1 WHERE printer = 'f'", params![]).unwrap();
        db.save_mail_settings(&MailSettings { notify_print: true, ..db.mail_settings() }).unwrap();
        assert_eq!(check(&db, &live).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn tries_again_when_the_mail_server_is_down() {
        let (db, live) = (Db::open_memory(), Live::default());
        use_port(&db, 1);
        says(&db, &live, "u1", "printing", "");
        says(&db, &live, "u1", "error", "");
        assert_eq!(check(&db, &live).await.unwrap(), 0);
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        assert_eq!(check(&db, &live).await.unwrap(), 0, "a break first");
        later(&db, 6);
        assert_eq!(check(&db, &live).await.unwrap(), 1);
        assert!(plain(&rx.recv().await.unwrap()).contains("fehlgeschlagen"));
    }
}
