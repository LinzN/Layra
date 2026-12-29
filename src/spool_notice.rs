//! Tells the owner by mail when a print runs on a spool that is almost empty: once per print and
//! spool. A spool that only lies in the stock gets no mail, Layra just marks it.

use crate::db::{now, Db, DbResult, Job, Spool};
use crate::invoice_mail::{from_now, MAX_AGE_DAYS, RETRY_MINUTES};
use crate::mail::{number, Mail};
use crate::sql::params;
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS spool_notices (
    job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    spool_id  INTEGER NOT NULL REFERENCES spools(id) ON DELETE CASCADE,
    toolhead  INTEGER NOT NULL,
    status    TEXT NOT NULL,
    tries     INTEGER NOT NULL DEFAULT 0,
    next_try  TEXT NOT NULL,
    created   TEXT NOT NULL,
    PRIMARY KEY (job_id, spool_id)
);
"#;

/// Kind in the mail log.
const KIND: &str = "spule";
/// Some printers only tell at the end what a print took, so prints that just ended count too.
const JUST_ENDED_MINUTES: i64 = 10;

struct Due {
    job_id: i64,
    spool_id: i64,
    toolhead: i64,
    tries: i64,
}

impl Db {
    /// Notes the spools with at most `limit` grams left that a print is taking filament from.
    fn queue_spool_notices(&self, limit: f64) -> DbResult<()> {
        self.c()
            .execute(
                "INSERT INTO spool_notices (job_id, spool_id, toolhead, status, next_try, created)
                 SELECT u.job_id, u.spool_id, MIN(u.toolhead), 'wartet', ?1, ?1
                 FROM job_usage u JOIN jobs j ON j.id = u.job_id JOIN spools s ON s.id = u.spool_id
                 WHERE j.manual = 0 AND (j.status = 'running' OR j.ended >= ?2)
                   AND u.grams > 0 AND s.archived = 0 AND s.initial_g - s.used_g <= ?3
                 GROUP BY u.job_id, u.spool_id
                 ON CONFLICT(job_id, spool_id) DO NOTHING",
                params![now(), from_now(-chrono::Duration::minutes(JUST_ENDED_MINUTES)), limit],
            )
            .map_err(err)?;
        Ok(())
    }

    fn spool_notices_due(&self) -> DbResult<Vec<Due>> {
        let c = self.c();
        let mut st = c
            .prepare(
                "SELECT job_id, spool_id, toolhead, tries FROM spool_notices
                 WHERE status = 'wartet' AND next_try <= ?1 AND created >= ?2 ORDER BY created, job_id, spool_id",
            )
            .map_err(err)?;
        let rows = st
            .query_map(params![now(), from_now(-chrono::Duration::days(MAX_AGE_DAYS))], |r| {
                Ok(Due { job_id: r.get(0)?, spool_id: r.get(1)?, toolhead: r.get(2)?, tries: r.get(3)? })
            })
            .map_err(err)?;
        rows.collect::<Result<_, _>>().map_err(err)
    }

    fn set_spool_notice(&self, d: &Due, status: &str, wait_minutes: i64) -> DbResult<()> {
        self.c()
            .execute(
                "UPDATE spool_notices SET status = ?3, tries = ?4, next_try = ?5 WHERE job_id = ?1 AND spool_id = ?2",
                params![d.job_id, d.spool_id, status, d.tries + 1, from_now(chrono::Duration::minutes(wait_minutes))],
            )
            .map_err(err)?;
        Ok(())
    }
}

/// Subject and text. `printer` is the name with the head, `link` the stock page or empty.
fn text(s: &Spool, job: &Job, printer: &str, link: &str) -> (String, String) {
    let left = match s.remaining_g() {
        g if g < 0.5 => "ist rechnerisch leer".to_string(),
        g => format!("hat noch {} g", number(g, 0)),
    };
    let file = job.filename.split_whitespace().collect::<Vec<_>>().join(" ");
    let print = if file.is_empty() { "Ein Druck".to_string() } else { format!("Der Druck „{file}“") };
    let running = job.status == "running";
    let mut body = format!("Die Spule {} {left}.\n\n", s.label());
    body += &if running {
        format!("{print} auf {printer} läuft gerade damit. Schau nach, ob der Rest reicht.\n")
    } else {
        format!("{print} auf {printer} lief damit und ist inzwischen zu Ende.\n")
    };
    body += &if link.is_empty() { "\nDu findest die Spule in Layra unter Lager.\n".to_string() } else { format!("\nZum Lager in Layra: {link}\n") };
    body += "Ab wie viel Gramm diese Mail kommt, stellst du in Layra unter Einstellungen › E-Mail ein.\n";
    (format!("Spule fast leer: {} {left}", s.label()), body)
}

/// Looks for spools that run low and sends the waiting mails. Returns how many went out.
async fn check(db: &Db) -> DbResult<usize> {
    let settings = db.mail_settings();
    if !settings.configured() || !settings.notify_spool {
        return Ok(0);
    }
    db.queue_spool_notices(settings.notify_spool_g)?;
    let mut sent = 0;
    for d in db.spool_notices_due()? {
        // weighed again or used up and archived in the meantime: nothing to tell
        let spool = db.spool(d.spool_id)?.filter(|s| !s.archived && s.remaining_g() <= settings.notify_spool_g);
        let (Some(s), Some(job)) = (spool, db.job(d.job_id)?) else {
            db.set_spool_notice(&d, "entfallen", 0)?;
            continue;
        };
        let name = db.printer(&job.printer)?.map(|p| p.display_name.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| job.printer.clone());
        let (subject, body) = text(&s, &job, &format!("{name} (T{})", d.toolhead + 1), &settings.page("#stock"));
        let m = Mail { to: settings.owner_email_or_from(), subject, body, ..Default::default() };
        match crate::mail::send_logged(db, None, KIND, m).await {
            Ok(()) => {
                db.set_spool_notice(&d, "gesendet", 0)?;
                sent += 1;
            }
            Err(_) => match RETRY_MINUTES.get(d.tries as usize) {
                Some(wait) => db.set_spool_notice(&d, "wartet", *wait)?,
                None => db.set_spool_notice(&d, "fehler", 0)?,
            },
        }
    }
    Ok(sent)
}

/// Looks every minute.
pub async fn run(db: std::sync::Arc<Db>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let _busy = crate::tasks::busy().await;
        if let Err(e) = check(&db).await {
            tracing::warn!("Hinweis auf fast leere Spulen: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SpoolInput;
    use crate::invoice_mail::tests::{smtp, use_port};

    fn spool(db: &Db, left: f64) -> i64 {
        db.create_spools(&SpoolInput { material: "PLA".into(), initial_g: 1000.0, price: 20.0, remaining_g: Some(left), ..Default::default() }).unwrap()[0]
    }

    fn left(db: &Db, id: i64, g: f64) {
        db.set_remaining(id, g).unwrap();
    }

    #[tokio::test]
    async fn one_mail_per_print_and_spool() {
        let db = Db::open_memory();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        let (a, _stored) = (spool(&db, 200.0), spool(&db, 23.0));
        assert_eq!(check(&db).await.unwrap(), 0, "in the stock only: no mail");

        let job = db.create_job("u1", "vase.gcode", Some(1)).unwrap();
        assert_eq!(check(&db).await.unwrap(), 0);
        db.add_usage(job, 1, Some(a), 1000.0).unwrap();
        assert_eq!(check(&db).await.unwrap(), 0, "still enough on it");
        left(&db, a, 80.0);
        assert_eq!(check(&db).await.unwrap(), 1, "exactly at the limit");
        assert!(rx.recv().await.unwrap().contains("To: shop@example.org"));
        db.add_usage(job, 1, Some(a), 1000.0).unwrap();
        assert_eq!(check(&db).await.unwrap(), 0, "once per print");
        db.finish_job(job, "finished").unwrap();
        assert_eq!(check(&db).await.unwrap(), 0);

        // the next print starts with the low spool
        let job = db.create_job("u1", "ring.gcode", Some(1)).unwrap();
        db.add_usage(job, 1, Some(a), 10.0).unwrap();
        assert_eq!(check(&db).await.unwrap(), 1);
        db.finish_job(job, "finished").unwrap();

        // switched off
        db.save_mail_settings(&crate::mail::MailSettings { notify_spool: false, ..db.mail_settings() }).unwrap();
        let job = db.create_job("u1", "dose.gcode", Some(1)).unwrap();
        db.add_usage(job, 1, Some(a), 10.0).unwrap();
        assert_eq!(check(&db).await.unwrap(), 0);
        db.delete_job(job).unwrap();
        db.delete_spool(a).unwrap();
    }

    #[tokio::test]
    async fn prints_that_ended_and_mails_that_fail() {
        let db = Db::open_memory();
        let port = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        use_port(&db, port); // nobody listens there
        let (a, b, old) = (spool(&db, 50.0), spool(&db, 50.0), spool(&db, 50.0));
        // the use is only known at the end
        for (s, ended) in [(a, None), (b, None), (old, Some("2026-01-01T00:00:00Z"))] {
            let job = db.create_job("anker", "a.gcode", Some(0)).unwrap();
            db.add_usage(job, 0, Some(s), 10.0).unwrap();
            db.finish_job(job, "finished").unwrap();
            if let Some(t) = ended {
                db.c().execute("UPDATE jobs SET ended = ?1 WHERE id = ?2", params![t, job]).unwrap();
            }
        }
        assert_eq!(check(&db).await.unwrap(), 0);
        assert!(db.spool_notices_due().unwrap().is_empty(), "a break first");
        let (port, _rx) = smtp().await;
        use_port(&db, port);
        db.c().execute("UPDATE spool_notices SET next_try = created", params![]).unwrap();
        left(&db, b, 900.0); // weighed again
        assert_eq!(check(&db).await.unwrap(), 1, "only the first: one has enough, one print ended long ago");
    }

    #[test]
    fn text_names_spool_and_print() {
        let db = Db::open_memory();
        let id = spool(&db, 61.6);
        let job = db.create_job("u1", "vase.gcode", Some(1)).unwrap();
        let show = || text(&db.spool(id).unwrap().unwrap(), &db.job(job).unwrap().unwrap(), "Snapmaker U1 (T2)", "");
        let (subject, body) = show();
        assert_eq!(subject, format!("Spule fast leer: PLA #{id} hat noch 62 g"));
        assert!(body.contains("Der Druck „vase.gcode“ auf Snapmaker U1 (T2) läuft gerade damit.") && body.contains("unter Lager"), "{body}");
        left(&db, id, 0.0);
        db.finish_job(job, "finished").unwrap();
        let (subject, body) = show();
        assert!(subject.ends_with("ist rechnerisch leer") && body.contains("inzwischen zu Ende"), "{body}");
    }
}
