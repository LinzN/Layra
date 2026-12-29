//! Reminds the owner by mail of what waits for them: at most once a day, and only if there is
//! something. What hurries is told the next morning, everything else every few days.

use crate::db::{Db, DbResult};
use crate::mail::Mail;
use crate::status::System;
use crate::workflow::{State, Todo};
use chrono::{DateTime, Local, NaiveDate, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Kind in the mail log.
const KIND: &str = "offen";
/// Setting in which Layra keeps what it told.
const MEMORY: &str = "reminder_memory";
/// Points in one mail.
const MAX_POINTS: usize = 25;
/// Latest hour the owner can choose for the mail. If Layra was off then, it goes out later.
pub const LAST_HOUR: u32 = 21;
/// Hours a connection has to be down: nobody wants a mail about a restart.
const DOWN_HOURS: i64 = 3;

/// Something that waits for the owner.
#[derive(Clone, Debug, Default)]
struct Point {
    /// The same as long as it is about the same thing.
    key: String,
    title: String,
    /// Order or article, may be empty.
    about: String,
    hint: String,
    /// Page of Layra, e.g. "#order-12".
    page: String,
    problem: bool,
    /// A connection of Layra, no order or article.
    system: bool,
    /// Days left, negative when it is late.
    days: Option<i64>,
    due: Option<String>,
}

fn line(s: &str, max: usize) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= max {
        return one;
    }
    format!("{} …", one.chars().take(max).collect::<String>().trim_end())
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

impl Point {
    fn of_todo(t: Todo) -> Self {
        let problem = t.state == State::Problem;
        let (id, page) = if t.order_id > 0 {
            (t.order_id.to_string(), format!("#order-{}", t.order_id))
        } else if let Some(r) = t.request_id {
            (format!("artikelanfrage-{r}"), "#orders".to_string())
        } else if let Some(m) = t.packaging_id {
            (format!("verpackung-{m}"), "#packaging".to_string())
        } else if t.material.is_some() {
            ("material".to_string(), "#settings".to_string())
        } else {
            (format!("artikel-{}-{}", t.product_id.unwrap_or(0), t.job_id.unwrap_or(0)), "#products".to_string())
        };
        let from = [t.number.as_str(), t.customer.as_str()].map(|s| line(s, 80)).into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
        let about = match (line(&t.name, 120), from) {
            (name, from) if from.is_empty() => name,
            (name, from) if name.is_empty() => from,
            (name, from) => format!("{name} ({from})"),
        };
        let warn = t.warn.map(|w| format!(" {w}.")).unwrap_or_default();
        Point {
            // a step that goes wrong is news
            key: format!("{id}/{}{}", t.key, if problem { "!" } else { "" }),
            title: t.title.to_string(),
            about,
            hint: line(&format!("{}{warn}", t.hint), 400),
            page,
            problem,
            system: false,
            days: t.days,
            due: t.due,
        }
    }

    fn of_system(s: &System) -> Self {
        Point {
            key: format!("system/{}", s.key),
            title: format!("{}: {}", s.name, s.text),
            hint: line(&s.detail, 400),
            page: "#settings".into(),
            problem: true,
            system: true,
            ..Default::default()
        }
    }

    fn hurries(&self) -> bool {
        self.problem || self.days.is_some_and(|d| d <= 1)
    }

    /// ", heute fällig"
    fn when(&self) -> String {
        match self.days {
            None => String::new(),
            Some(d) if d < -1 => format!(", {} Tage überfällig", -d),
            Some(-1) => ", seit gestern fällig".into(),
            Some(0) => ", heute fällig".into(),
            Some(1) => ", bis morgen".into(),
            Some(_) => {
                self.due.as_deref().and_then(parse_day).map(|d| format!(", bis {}", d.format("%d.%m."))).unwrap_or_default()
            }
        }
    }
}

/// All that is open.
#[derive(Default)]
struct Open {
    points: Vec<Point>,
    /// Orders that wait for the customer, and what is printed right now.
    waiting: usize,
    printing: usize,
}

fn open(db: &Db, systems: &[System]) -> DbResult<Open> {
    let mut o = Open::default();
    for t in crate::workflow::todo(db)? {
        match t.state {
            State::Waiting => o.waiting += 1,
            State::Running => o.printing += 1,
            _ => o.points.push(Point::of_todo(t)),
        }
    }
    o.points.extend(systems.iter().filter(|s| s.level == "bad").map(Point::of_system));
    Ok(o)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Seen {
    /// First seen, in seconds since 1970.
    since: i64,
    /// A mail told about it.
    told: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    /// Day (YYYY-MM-DD) of the last mail, empty if there was none.
    sent: String,
    /// Day on which Layra last decided about the mail.
    looked: String,
    open: BTreeMap<String, Seen>,
}

impl Memory {
    /// Notes what is new and forgets what is done.
    fn note(&mut self, points: &[Point], t: DateTime<Local>) {
        let old = std::mem::take(&mut self.open);
        for p in points {
            let seen = old.get(&p.key).cloned().unwrap_or(Seen { since: t.timestamp(), told: false });
            self.open.insert(p.key.clone(), seen);
        }
    }

    /// Whether today is a day for a mail. `every`: days between two mails about what can wait.
    fn wants_mail(&self, points: &[Point], every: i64, t: DateTime<Local>) -> bool {
        let days_since = |d: NaiveDate| (t.date_naive() - d).num_days();
        let sent = parse_day(&self.sent).map(days_since);
        let rested = |days: i64| sent.is_none_or(|n| n >= days);
        rested(1)
            && points.iter().any(|p| {
                let Some(seen) = self.open.get(&p.key) else { return false };
                let since = DateTime::from_timestamp(seen.since, 0).unwrap_or_default().with_timezone(&Local);
                if p.system && (t - since).num_hours() < DOWN_HOURS {
                    return false;
                }
                p.days.is_some_and(|d| (-1..=1).contains(&d)) || (p.problem && !seen.told) || (rested(every) && (p.hurries() || days_since(since.date_naive()) >= every))
            })
    }

    fn load(db: &Db) -> Self {
        db.setting_json(MEMORY).unwrap_or_default()
    }

    fn save(&self, db: &Db) -> DbResult<()> {
        db.set_setting(MEMORY, &serde_json::to_string(self).map_err(|e| e.to_string())?)
    }

    fn told(&mut self, t: DateTime<Local>) {
        self.sent = t.date_naive().to_string();
        self.open.values_mut().for_each(|s| s.told = true);
    }
}

/// Subject and text of the mail. `link` gives the address of a page of Layra, empty if unknown.
fn text(o: &Open, link: impl Fn(&str) -> String) -> (String, String) {
    let (urgent, other): (Vec<&Point>, Vec<&Point>) = o.points.iter().partition(|p| p.hurries());
    let subject = match (&o.points[..], urgent.len()) {
        ([p], _) => format!("Offen in Layra: {}{}", p.title, p.when()),
        (all, 0) => format!("Offen in Layra: {} Punkte", all.len()),
        (all, 1) => format!("Offen in Layra: {} Punkte, einer eilt", all.len()),
        (all, n) => format!("Offen in Layra: {} Punkte, {n} davon eilen", all.len()),
    };
    let show = |p: &&Point| {
        let mut s = format!("- {}{}\n", p.title, p.when());
        for l in [p.about.as_str(), p.hint.as_str(), link(&p.page).as_str()].into_iter().filter(|l| !l.is_empty()) {
            s += &format!("  {l}\n");
        }
        s
    };
    let mut body = String::from("Das wartet gerade auf dich.\n");
    let mut left = MAX_POINTS;
    for (title, list) in [("Das eilt:", &urgent), ("Außerdem offen:", &other)] {
        if list.is_empty() || left == 0 {
            continue;
        }
        if !(urgent.is_empty() || other.is_empty()) {
            body += &format!("\n{title}\n");
        }
        body += &format!("\n{}", list.iter().take(left).map(show).collect::<Vec<_>>().join("\n"));
        left -= list.len().min(left);
    }
    if o.points.len() > MAX_POINTS {
        body += &format!("\nUnd {} weitere.\n", o.points.len() - MAX_POINTS);
    }
    let count = |n: usize, one: &str, many: &str| match n {
        0 => None,
        1 => Some(one.to_string()),
        n => Some(format!("{n} {many}")),
    };
    let rest = [count(o.waiting, "ein Auftrag wartet auf den Kunden", "Aufträge warten auf den Kunden"), count(o.printing, "ein Druck läuft gerade", "Drucke laufen gerade")];
    let rest: Vec<String> = rest.into_iter().flatten().collect();
    if !rest.is_empty() {
        body += &format!("\nHier musst du nichts tun: {}.\n", rest.join(", "));
    }
    let all = link("#printers");
    body += &if all.is_empty() { "\nDie ganze Liste steht in Layra auf der Seite „Drucker“ unter „Zu tun“.\n".to_string() } else { format!("\nZur ganzen Liste: {all}\n") };
    body += "Wie oft diese Mail kommt, stellst du in Layra unter Einstellungen › E-Mail ein.\n";
    (subject, body)
}

async fn send(db: &Db, o: &Open, memory: &mut Memory, t: DateTime<Local>) -> DbResult<()> {
    let s = db.mail_settings();
    let (subject, body) = text(o, |page| s.page(page));
    let m = Mail { to: s.owner_email_or_from(), subject, body, reply_to: None, attachments: Vec::new(), to_customer: false, answers: None };
    crate::mail::send_logged(db, None, KIND, m).await?;
    memory.told(t);
    memory.save(db)
}

/// Notes what is open. Once a day, from the hour the owner chose, it also decides about the mail.
/// Returns whether one went out.
async fn check(db: &Db, systems: &[System], t: DateTime<Local>) -> DbResult<bool> {
    let s = db.mail_settings();
    let mut memory = Memory::load(db);
    let o = open(db, systems)?;
    memory.note(&o.points, t);
    memory.save(db)?;
    let today = t.date_naive().to_string();
    if t.hour() < s.remind_hour || memory.looked == today {
        return Ok(false);
    }
    let go = memory.wants_mail(&o.points, s.remind_days as i64, t);
    if go {
        // if this fails, the next hour tries again
        send(db, &o, &mut memory, t).await?;
    }
    memory.looked = today;
    memory.save(db)?;
    Ok(go)
}

/// Sends the mail right away. Returns the number of points in it, 0 if nothing is open.
pub async fn send_now(db: &Db) -> DbResult<usize> {
    let (t, systems) = (Local::now(), crate::status::all(db, false).await);
    let mut memory = Memory::load(db);
    let o = open(db, &systems)?;
    if !o.points.is_empty() {
        memory.note(&o.points, t);
        send(db, &o, &mut memory, t).await?;
    }
    Ok(o.points.len())
}

/// Looks once in every hour.
pub async fn run(db: Arc<Db>) {
    let mut last = None;
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let t = Local::now();
        let hour = (t.date_naive(), t.hour());
        let s = db.mail_settings();
        if last == Some(hour) || !s.remind_owner || !s.configured() {
            continue;
        }
        last = Some(hour);
        let _busy = crate::tasks::busy().await;
        let systems = crate::status::all(&db, false).await;
        if let Err(e) = check(&db, &systems, t).await {
            tracing::warn!("Erinnerung an offene Punkte: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{smtp, use_port};
    use crate::orders::{ItemInput, OrderInput};
    use chrono::{Duration as Days, TimeZone};

    fn at(day: u32, hour: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2027, 1, day, hour, 5, 0).unwrap()
    }

    fn point(key: &str) -> Point {
        Point { key: key.into(), title: "Drucken".into(), ..Default::default() }
    }

    /// Days on which a mail goes out, noting every hour from the 1st on and deciding at eight.
    fn mails(points: impl Fn(DateTime<Local>) -> Vec<Point>, until: u32, every: i64) -> Vec<u32> {
        let (mut m, mut out) = (Memory::default(), Vec::new());
        for (day, hour) in (1..=until).flat_map(|d| (0..24).map(move |h| (d, h))) {
            let t = at(day, hour);
            let list = points(t);
            m.note(&list, t);
            if hour == 8 && m.wants_mail(&list, every, t) {
                m.told(t);
                out.push(day);
            }
        }
        out
    }

    #[test]
    fn what_can_wait_comes_every_few_days() {
        assert!(mails(|_| Vec::new(), 10, 3).is_empty(), "nothing open, no mail");
        // open since the evening of the 1st
        let since = |t: DateTime<Local>, day, hour| t >= at(day, hour);
        assert_eq!(mails(|t| if since(t, 1, 20) { vec![point("1/drucken")] } else { Vec::new() }, 12, 3), [4, 7, 10]);
        // done in the meantime and something else is open: it gets its own days
        let two = |t: DateTime<Local>| vec![point(if since(t, 3, 12) { "2/drucken" } else { "1/drucken" })];
        assert_eq!(mails(two, 8, 3), [6]);
    }

    #[test]
    fn what_hurries_comes_the_next_morning() {
        // due on the 5th, not done until the 9th
        let due = |t: DateTime<Local>| {
            let days = (at(5, 0).date_naive() - t.date_naive()).num_days();
            vec![Point { days: Some(days), ..point("1/angebot") }]
        };
        assert_eq!(mails(due, 9, 3), [4, 5, 6, 9], "the day before, on the day, the day after, then every few days");
        // went wrong on the 2nd at noon: the next morning, then every few days
        let bad = |t: DateTime<Local>| if t >= at(2, 12) { vec![Point { problem: true, ..point("1/drucken!") }] } else { Vec::new() };
        assert_eq!(mails(bad, 8, 3), [3, 6]);
        // a connection that broke just before is no news yet
        let short = |t: DateTime<Local>| if (at(2, 7)..at(2, 11)).contains(&t) { vec![Point { problem: true, system: true, ..point("system/mqtt") }] } else { Vec::new() };
        assert!(mails(short, 5, 3).is_empty());
        let long = |t: DateTime<Local>| if t >= at(2, 7) { vec![Point { problem: true, system: true, ..point("system/mqtt") }] } else { Vec::new() };
        assert_eq!(mails(long, 5, 3), [3]);
    }

    #[test]
    fn text_says_what_and_until_when() {
        let quote = Point { key: "1/angebot".into(), title: "Angebot senden".into(), about: "Halter (A-1, Max)".into(), hint: "15,00 €".into(), page: "#order-1".into(), days: Some(0), ..Default::default() };
        let link = |p: &str| format!("https://layra.example/{p}");
        let (subject, body) = text(&Open { points: vec![quote.clone()], ..Default::default() }, link);
        assert_eq!(subject, "Offen in Layra: Angebot senden, heute fällig");
        assert!(body.contains("- Angebot senden, heute fällig\n  Halter (A-1, Max)\n  15,00 €\n  https://layra.example/#order-1\n"), "{body}");
        assert!(!body.contains("Das eilt"), "one kind needs no heading: {body}");
        let later = Point { days: Some(4), due: Some("2027-01-09".into()), ..point("2/drucken") };
        let (subject, body) = text(&Open { points: vec![quote, later], waiting: 2, printing: 1 }, |_| String::new());
        assert_eq!(subject, "Offen in Layra: 2 Punkte, einer eilt");
        assert!(body.contains("Das eilt:\n\n- Angebot") && body.contains("Außerdem offen:\n\n- Drucken, bis 09.01.\n"), "{body}");
        assert!(body.contains("nichts tun: 2 Aufträge warten auf den Kunden, ein Druck läuft gerade.") && !body.contains("http"), "{body}");
        let (_, body) = text(&Open { points: (0..30).map(|i| point(&i.to_string())).collect(), ..Default::default() }, |_| String::new());
        assert!(body.matches("- Drucken").count() == MAX_POINTS && body.contains("Und 5 weitere."), "{body}");
    }

    #[tokio::test]
    async fn mails_the_owner_what_is_open() {
        let db = Db::open_memory();
        let t = at(4, 8);
        assert!(!check(&db, &[], at(3, 8)).await.unwrap(), "nothing open");
        let input = OrderInput { title: "Halter".into(), customer_name: "Max Muster".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "r1", "", "de").unwrap();
        db.add_item(id, &ItemInput { description: "3D-Druck: Halter".into(), quantity: Some(1.0), unit_price: 15.0, ..Default::default() }).unwrap();
        db.c().execute("UPDATE orders SET created = ?1", crate::sql::params![(chrono::Utc::now() - Days::days(9)).format("%Y-%m-%dT%H:%M:%SZ").to_string()]).unwrap();
        let (port, mut rx) = smtp().await;
        use_port(&db, port);
        db.save_mail_settings(&crate::mail::MailSettings { layra_url: Some("https://layra.example".into()), ..db.mail_settings() }).unwrap();
        assert!(!check(&db, &[], at(4, 7)).await.unwrap(), "too early in the morning");
        assert!(check(&db, &[], t).await.unwrap(), "late for days");
        assert!(!check(&db, &[], at(4, 9)).await.unwrap(), "once a day");
        let mail = rx.recv().await.unwrap();
        assert!(mail.contains("To: shop@example.org"), "{mail}");
        // the owner can ask for it at any time
        assert_eq!(send_now(&db).await.unwrap(), 1);
        assert!(rx.recv().await.is_some());
        db.set_order_status(id, "storniert").unwrap();
        assert_eq!(send_now(&db).await.unwrap(), 0);
    }
}
