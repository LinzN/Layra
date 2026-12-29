//! Mails that arrive: reads the inbox of the mail account and shows answers of customers with
//! their order. What belongs to no order is on the page "Postfach". The mailbox itself is only
//! read, everything done here (read, deleted, assigned) stays in Layra.

use crate::db::{now, Db, DbResult};
use crate::many::{Of, IN_LIST};
use crate::imap::{Account, Imap, Which};
use crate::mail::{Draft, Mail, MailSettings};
use crate::orders::{order_number, Order};
use crate::sql::{params, OptionalExtension, Row};
use crate::status::System;
use mail_parser::{Message, MessageParser, MimeHeaders, PartType};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS inbox (
    id         INTEGER PRIMARY KEY,
    message_id TEXT NOT NULL,
    order_id   INTEGER,
    kind       TEXT NOT NULL,
    from_name  TEXT NOT NULL,
    from_email TEXT NOT NULL,
    reply_to   TEXT NOT NULL,
    subject    TEXT NOT NULL,
    body       TEXT NOT NULL,
    sent       TEXT NOT NULL,
    created    TEXT NOT NULL,
    seen       INTEGER NOT NULL DEFAULT 0,
    answered   TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS inbox_order ON inbox(order_id);
CREATE TABLE IF NOT EXISTS inbox_files (
    id           INTEGER PRIMARY KEY,
    mail_id      INTEGER NOT NULL REFERENCES inbox(id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size         INTEGER NOT NULL,
    data         BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS inbox_files_mail ON inbox_files(mail_id);
"#;

/// Seconds between two looks into the mailbox.
const EVERY: u64 = 120;
/// Days the first look goes back.
const FIRST_DAYS: i64 = 30;
/// Days mails without an order are kept in Layra.
pub const KEEP_DAYS: i64 = 90;
/// Mails on the page.
const LIST_MAX: i64 = 300;
/// Longest text that is kept, in characters.
const TEXT_MAX: usize = 50_000;
const FILES_MAX: usize = 30;
/// Smaller pictures inside the text are logos of a signature.
const INLINE_MIN: usize = 20 * 1024;
/// An older mail is no news for the owner (first look, or Layra was off for long).
const NEWS_HOURS: i64 = 48;
/// A mail that cannot be fetched or kept is left out after this many tries, else all the later ones
/// would wait for it.
const TRIES: u32 = 3;
/// Kind of the owner's answers in the mail log.
pub const ANSWER: &str = "antwort";

/// "mail", "auto" (out of office and the like) or "fehler" (a mail could not be delivered).
type Kind = &'static str;

#[derive(Clone, Debug, Serialize)]
pub struct InboxFile {
    pub id: i64,
    pub name: String,
    pub size: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct InboxMail {
    pub id: i64,
    pub order_id: Option<i64>,
    pub order_number: String,
    pub kind: String,
    pub from_name: String,
    pub from_email: String,
    pub reply_to: String,
    pub subject: String,
    /// What is new in the mail.
    pub text: String,
    /// The whole text, if it also repeats earlier mails.
    pub full: Option<String>,
    pub sent: String,
    pub created: String,
    pub seen: bool,
    /// When the owner answered it here, else empty.
    pub answered: String,
    pub files: Vec<InboxFile>,
}

impl InboxMail {
    /// Who wrote it, for the owner.
    fn who(&self) -> &str {
        if self.from_name.is_empty() { &self.from_email } else { &self.from_name }
    }
}

/// How far the mailbox is read.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Progress {
    /// Mailbox the ids are from.
    account: String,
    validity: u32,
    last: u32,
    checked: String,
    error: String,
    /// The mail after `last` could not be fetched, and how often that was tried.
    stuck: u32,
    tries: u32,
}

/// A mail as it came in.
#[derive(Debug, Default)]
struct Incoming {
    message_id: String,
    /// Mails it answers.
    refers: Vec<String>,
    kind: Kind,
    from_name: String,
    from_email: String,
    reply_to: String,
    subject: String,
    body: String,
    sent: Option<chrono::DateTime<chrono::Utc>>,
    files: Vec<(String, String, Vec<u8>)>,
}

// ---------- reading a mail ----------

/// One line without control characters.
fn clean(s: &str, max: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).take(max).collect()
}

/// The ids in "<a@b> <c@d>".
fn ids(s: &str) -> Vec<String> {
    s.split('<').skip(1).filter_map(|p| p.split_once('>')).map(|(id, _)| id.trim()).filter(|id| id.contains('@') && id.len() < 400 && !id.contains(char::is_whitespace)).map(str::to_string).collect()
}

/// Text without control characters and long gaps.
fn tidy(text: &str) -> String {
    let mut out = String::new();
    let mut empty = 0;
    for l in text.lines() {
        let l: String = l.trim_end().chars().filter(|c| !c.is_control() || *c == '\t').collect();
        empty = if l.trim().is_empty() { empty + 1 } else { 0 };
        if empty < 2 {
            out += &l;
            out.push('\n');
        }
    }
    let out = out.trim();
    if out.chars().count() > TEXT_MAX { format!("{} …", out.chars().take(TEXT_MAX).collect::<String>()) } else { out.to_string() }
}

fn address(a: Option<&mail_parser::Address>) -> (String, String) {
    let a = a.and_then(|a| a.first());
    let part = |s: Option<&str>| clean(s.unwrap_or(""), 254);
    (part(a.and_then(|a| a.name())), part(a.and_then(|a| a.address())))
}

fn kind_of(m: &Message, from: &str) -> Kind {
    let raw = |h: &'static str| m.header_raw(h).unwrap_or("").trim().to_ascii_lowercase();
    let local = from.split('@').next().unwrap_or("").to_ascii_lowercase();
    if raw("Content-Type").contains("delivery-status") || matches!(local.as_str(), "mailer-daemon" | "postmaster") {
        return "fehler";
    }
    let auto = raw("Auto-Submitted");
    if auto.starts_with("auto-replied") || auto.starts_with("auto-generated") && !raw("In-Reply-To").is_empty() || !raw("X-Autoreply").is_empty() || raw("Precedence") == "auto_reply" {
        return "auto";
    }
    "mail"
}

fn read(raw: &[u8], whole: bool) -> Incoming {
    let Some(m) = MessageParser::default().parse(raw) else {
        return Incoming { kind: "mail", body: "(Layra kann diese E-Mail nicht lesen. Öffne sie im Postfach.)".into(), ..Default::default() };
    };
    let (from_name, from_email) = address(m.from().or(m.sender()));
    let kind = kind_of(&m, &from_email);
    let mut refers: Vec<String> = ["In-Reply-To", "References"].iter().flat_map(|h| ids(m.header_raw(*h).unwrap_or(""))).collect();
    if kind == "fehler" {
        // the mail that did not arrive is somewhere inside
        refers.extend(ids(&String::from_utf8_lossy(raw)).into_iter().take(200));
    }
    let mut body = tidy(&m.body_text(0).unwrap_or_default());
    if !whole {
        body = "(Diese E-Mail ist zu groß für Layra. Öffne sie im Postfach.)".into();
    }
    let mut files = Vec::new();
    for p in m.attachments().take(FILES_MAX) {
        let data = match &p.body {
            PartType::Message(inner) => inner.raw_message(),
            _ => p.contents(),
        };
        let content_type = p.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")).to_ascii_lowercase()).unwrap_or_else(|| "application/octet-stream".into());
        let picture = content_type.starts_with("image/");
        let inside = p.content_id().is_some() || p.content_disposition().is_some_and(|d| d.ctype().eq_ignore_ascii_case("inline"));
        if data.is_empty() || (picture && inside && data.len() < INLINE_MIN) {
            continue;
        }
        let name = p.attachment_name().map(|n| clean(n, 150)).filter(|n| !n.is_empty()).unwrap_or_else(|| {
            let end = match content_type.as_str() {
                "message/rfc822" => "eml",
                "text/plain" => "txt",
                "text/html" => "html",
                t if picture => t.trim_start_matches("image/"),
                _ => "bin",
            };
            format!("anhang-{}.{end}", files.len() + 1)
        });
        files.push((name, content_type, data.to_vec()));
    }
    Incoming {
        message_id: ids(m.header_raw("Message-ID").unwrap_or("")).into_iter().next().unwrap_or_default(),
        refers,
        kind,
        reply_to: address(m.reply_to()).1,
        from_name,
        from_email,
        subject: clean(m.subject().unwrap_or(""), 300),
        body,
        sent: m.date().and_then(|d| chrono::DateTime::from_timestamp(d.to_timestamp(), 0)),
        files,
    }
}

/// Order numbers in a text ("A-20261225-48213").
fn numbers(text: &str) -> Vec<i64> {
    let mut list = Vec::new();
    for part in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        let digits = part.strip_prefix("A-").or(part.strip_prefix("a-"));
        if let Some(id) = digits.and_then(crate::orders::parse_order_number).filter(|id| *id > 0 && !list.contains(id)) {
            list.push(id);
        }
    }
    list
}

/// Cuts off the earlier mails a mail program repeats below an answer. None if there are none, or
/// if the answer stands between or below them.
fn new_part(body: &str) -> Option<String> {
    let lines: Vec<&str> = body.lines().map(str::trim).collect();
    let quote = |i: usize| {
        let l = lines[i];
        let near = |n: usize| lines[i..(i + n).min(lines.len())].join(" ");
        let wrote = ["Am ", "On ", "Le "].iter().any(|s| l.starts_with(s)) && {
            // the line may be broken
            let end = (1..=3).map(near).find(|t| t.ends_with(':'));
            end.is_some_and(|t| t.contains("schrieb") || t.contains("wrote") || t.contains("écrit"))
        };
        let head = ["Von:", "From:", "*Von:*", "*From:*"].iter().any(|s| l.starts_with(s)) && {
            let t = near(5);
            ["Gesendet:", "Datum:", "Sent:", "Date:"].iter().any(|s| t.contains(s)) && ["An:", "To:", "Betreff:", "Subject:"].iter().any(|s| t.contains(s))
        };
        let line = l.starts_with("-----") && ["rsprüngliche Nachricht", "riginal Message", "riginal-Nachricht", "eitergeleitete Nachricht"].iter().any(|s| l.contains(s));
        l.starts_with('>') || wrote || head || line || (l.len() >= 20 && l.chars().all(|c| c == '_'))
    };
    let at = (0..lines.len()).find(|i| quote(*i))?;
    // answers between the quoted lines
    let marks: Vec<usize> = (at..lines.len()).filter(|i| lines[*i].starts_with('>')).collect();
    if let (Some(first), Some(last)) = (marks.first(), marks.last()) {
        if lines[*first..].iter().enumerate().any(|(i, l)| !l.is_empty() && !l.starts_with('>') && (first + i < *last || !l.starts_with("--"))) {
            return None;
        }
    }
    let text = body.lines().take(at).collect::<Vec<_>>().join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

// ---------- database ----------

const COLS: &str = "id, order_id, kind, from_name, from_email, reply_to, subject, body, sent, created, seen, answered";

fn row(r: &Row) -> crate::sql::Result<InboxMail> {
    let (order_id, body): (Option<i64>, String) = (r.get(1)?, r.get(7)?);
    let (text, full) = match new_part(&body) {
        Some(t) => (t, Some(body)),
        None => (body, None),
    };
    Ok(InboxMail {
        id: r.get(0)?,
        order_id,
        order_number: order_id.map(order_number).unwrap_or_default(),
        kind: r.get(2)?,
        from_name: r.get(3)?,
        from_email: r.get(4)?,
        reply_to: r.get(5)?,
        subject: r.get(6)?,
        text,
        full,
        sent: r.get(8)?,
        created: r.get(9)?,
        seen: r.get::<_, i64>(10)? != 0,
        answered: r.get(11)?,
        files: Vec::new(),
    })
}

impl Db {
    fn inbox_where(&self, rest: &str, p: impl crate::sql::Params) -> DbResult<Vec<InboxMail>> {
        let rows = self.c().query_all(&format!("SELECT {COLS} FROM inbox {rest}"), p).map_err(err)?;
        let mut list: Vec<InboxMail> = rows.iter().map(row).collect::<Result<_, _>>().map_err(err)?;
        let ids = || list.iter().map(|m| m.id);
        let (Some(from), Some(to)) = (ids().min(), ids().max()) else { return Ok(list) };
        let files = self.c().query_all("SELECT mail_id, id, name, size FROM inbox_files WHERE mail_id BETWEEN ?1 AND ?2 ORDER BY id", params![from, to]).map_err(err)?;
        for r in &files {
            let mail: i64 = r.get(0).map_err(err)?;
            if let Some(m) = list.iter_mut().find(|m| m.id == mail) {
                m.files.push(InboxFile { id: r.get(1).map_err(err)?, name: r.get(2).map_err(err)?, size: r.get(3).map_err(err)? });
            }
        }
        Ok(list)
    }

    /// Newest first.
    pub fn inbox(&self) -> DbResult<Vec<InboxMail>> {
        self.inbox_where("ORDER BY sent DESC, id DESC LIMIT ?1", params![LIST_MAX])
    }

    pub fn order_inbox(&self, order_id: i64) -> DbResult<Vec<InboxMail>> {
        self.inbox_where("WHERE order_id = ?1 ORDER BY sent DESC, id DESC", params![order_id])
    }

    /// Mails of orders that wait for the owner, newest first.
    pub fn unread_answers(&self) -> DbResult<Vec<InboxMail>> {
        self.inbox_where("WHERE order_id IS NOT NULL AND seen = 0 ORDER BY sent DESC, id DESC", params![])
    }

    pub fn inbox_mail(&self, id: i64) -> DbResult<InboxMail> {
        self.inbox_where("WHERE id = ?1", params![id])?.pop().ok_or("Die E-Mail gibt es nicht mehr".into())
    }

    pub fn inbox_unread(&self) -> DbResult<i64> {
        self.c().query_row("SELECT COUNT(*) FROM inbox WHERE seen = 0", [], |r| r.get(0)).map_err(err)
    }

    /// When the customer of an order last wrote.
    pub fn last_answer(&self, order_id: i64) -> DbResult<Option<String>> {
        let sql = format!("SELECT MAX(sent), order_id FROM inbox WHERE order_id {IN_LIST} AND kind = 'mail' GROUP BY order_id");
        Ok(self.select_of(Of::Order, "last_answer", order_id, &sql, |r| r.get(0))?.pop())
    }

    pub fn set_inbox_seen(&self, id: i64, seen: bool) -> DbResult<()> {
        self.c().execute("UPDATE inbox SET seen = ?2 WHERE id = ?1", params![id, seen as i64]).map_err(err).map(|_| ())
    }

    /// Puts a mail to an order, None takes it away again.
    pub fn set_inbox_order(&self, id: i64, order_id: Option<i64>) -> DbResult<()> {
        self.inbox_mail(id)?;
        if let Some(o) = order_id {
            self.order(o)?.ok_or("Auftrag nicht gefunden")?;
        }
        self.c().execute("UPDATE inbox SET order_id = ?2 WHERE id = ?1", params![id, order_id]).map_err(err).map(|_| ())
    }

    pub fn delete_inbox_mail(&self, id: i64) -> DbResult<()> {
        self.c().execute("DELETE FROM inbox WHERE id = ?1", params![id]).map_err(err).map(|_| ())
    }

    /// File of a mail: name, type and content.
    pub fn inbox_file(&self, id: i64) -> DbResult<Option<(String, String, Vec<u8>)>> {
        self.c()
            .query_row("SELECT name, content_type, data FROM inbox_files WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(err)
    }

    /// Copies a file of a mail to the files of its order.
    pub fn inbox_file_to_order(&self, id: i64) -> DbResult<i64> {
        let order: Option<Option<i64>> = self
            .c()
            .query_row("SELECT m.order_id FROM inbox_files f JOIN inbox m ON m.id = f.mail_id WHERE f.id = ?1", params![id], |r| r.get(0))
            .optional()
            .map_err(err)?;
        let order = order.flatten().ok_or("Ordne die E-Mail zuerst einem Auftrag zu")?;
        let (name, content_type, data) = self.inbox_file(id)?.ok_or("Datei nicht gefunden")?;
        self.add_file(order, &name, &content_type, &data)
    }

    fn inbox_progress(&self) -> Progress {
        self.setting_json("inbox_progress").unwrap_or_default()
    }

    fn save_inbox_progress(&self, p: &Progress) -> DbResult<()> {
        self.set_setting("inbox_progress", &serde_json::to_string(p).map_err(err)?)
    }

    /// Order of a mail Layra sent, by the id it gave the mail. The outer None: not from Layra.
    fn sent_mail(&self, message_id: &str) -> DbResult<Option<Option<i64>>> {
        self.c().query_row("SELECT order_id FROM mail_log WHERE message_id = ?1", params![message_id], |r| r.get(0)).optional().map_err(err)
    }

    /// Whether Layra sent this mail itself: copies and notices to the owner come back to the inbox.
    fn own_mail(&self, m: &Incoming, own: &str) -> DbResult<bool> {
        if !m.message_id.is_empty() && self.sent_mail(&m.message_id)?.is_some() {
            return Ok(true);
        }
        if !m.from_email.eq_ignore_ascii_case(own) {
            return Ok(false);
        }
        // sent before Layra kept the ids
        let rows = self.c().query_all("SELECT subject FROM mail_log WHERE message_id = ''", []).map_err(err)?;
        Ok(rows.iter().any(|r| r.get::<_, String>(0).is_ok_and(|s| clean(&s, 300) == m.subject)))
    }

    /// The order a mail is about: it answers a mail of the order, names its number, or comes from
    /// the address of a customer (then the newest one).
    fn order_for_mail(&self, m: &Incoming) -> DbResult<Option<i64>> {
        for id in &m.refers {
            if let Some(o) = self.sent_mail(id)?.flatten() {
                if self.order(o)?.is_some() {
                    return Ok(Some(o));
                }
            }
        }
        let senders = [m.from_email.as_str(), m.reply_to.as_str()];
        let from = |o: &Order| senders.iter().any(|s| !s.is_empty() && s.eq_ignore_ascii_case(o.customer_email.trim()));
        for text in [&m.subject, &m.body] {
            for id in numbers(text) {
                // anybody may write "A-4", nobody guesses the longer ones
                if let Some(o) = self.order(id)?.filter(|o| id >= 100_000 || from(o)) {
                    return Ok(Some(o.id));
                }
            }
        }
        if m.kind == "fehler" {
            return Ok(None);
        }
        let mut mine: Vec<Order> = self.orders()?.into_iter().filter(from).collect();
        mine.sort_by(|a, b| (a.status != "storniert", &a.created).cmp(&(b.status != "storniert", &b.created)));
        Ok(mine.pop().map(|o| o.id))
    }

    /// Keeps a mail. None if it is known already or from Layra itself.
    fn take_mail(&self, m: &Incoming, own: &str) -> DbResult<Option<i64>> {
        if !m.message_id.is_empty() {
            let known = self.c().query_row("SELECT id FROM inbox WHERE message_id = ?1", params![m.message_id], |r| r.get::<_, i64>(0)).optional().map_err(err)?;
            if known.is_some() {
                return Ok(None);
            }
        }
        if self.own_mail(m, own)? {
            return Ok(None);
        }
        let order = self.order_for_mail(m)?;
        let sent = m.sent.map_or(chrono::Utc::now(), |t| t.min(chrono::Utc::now())).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let mut c = self.c();
        let tx = c.transaction().map_err(err)?;
        tx.execute(
            "INSERT INTO inbox (message_id, order_id, kind, from_name, from_email, reply_to, subject, body, sent, created, seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![m.message_id, order, m.kind, m.from_name, m.from_email, m.reply_to, m.subject, m.body, sent, now(), (m.kind == "auto") as i64],
        )
        .map_err(err)?;
        let id = tx.last_insert_rowid();
        for (name, content_type, data) in &m.files {
            tx.execute(
                "INSERT INTO inbox_files (mail_id, name, content_type, size, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, name, content_type, data.len() as i64, data],
            )
            .map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(Some(id))
    }
}

// ---------- looking into the mailbox ----------

/// One look at a time.
static LOOKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Fetches what is new. Returns how many mails that were.
pub async fn fetch(db: &Db) -> DbResult<usize> {
    let s = db.mail_settings();
    let Some(a) = s.inbox() else { return Err("Das Postfach ist noch nicht eingerichtet (Einstellungen → E-Mail)".into()) };
    let _one = LOOKING.lock().await;
    let r = look(db, &s, &a).await;
    let mut p = db.inbox_progress();
    if r.is_ok() {
        p.checked = now();
    }
    p.error = r.as_ref().err().cloned().unwrap_or_default();
    db.save_inbox_progress(&p)?;
    r
}

async fn look(db: &Db, s: &MailSettings, a: &Account) -> DbResult<usize> {
    let (mut c, b) = Imap::open(a).await?;
    let mut p = db.inbox_progress();
    let account = format!("{}@{}", a.username, a.host);
    let which = if p.account == account && p.validity == b.validity {
        Which::After(p.last)
    } else {
        Which::Since((chrono::Local::now() - chrono::Duration::days(FIRST_DAYS)).date_naive())
    };
    let first = matches!(which, Which::Since(_));
    let list = c.search(which).await?;
    if first {
        // older mails stay out for good
        let before = match list.first() {
            Some(uid) => uid - 1,
            None if b.next > 0 => b.next - 1,
            None => c.search(Which::All).await?.last().copied().unwrap_or(0),
        };
        p = Progress { account, validity: b.validity, last: before, ..p };
        db.save_inbox_progress(&p)?;
    }
    let mut found = 0;
    for uid in list {
        match take_one(db, s, &mut c, uid).await {
            Ok(new) => found += new as usize,
            Err(e) => {
                p.tries = if p.stuck == uid { p.tries + 1 } else { 1 };
                p.stuck = uid;
                if p.tries >= TRIES {
                    tracing::warn!("Postfach: E-Mail {uid} ausgelassen: {e}");
                    let m = Incoming {
                        kind: "mail",
                        from_name: "Postfach".into(),
                        subject: "Eine E-Mail fehlt hier".into(),
                        body: format!("Layra konnte eine E-Mail nicht aus dem Postfach holen: {}. Schau dort nach, ob eine Antwort eines Kunden dabei ist.", e.trim_end_matches('.')),
                        ..Default::default()
                    };
                    db.take_mail(&m, s.from_email.trim())?;
                    p.last = uid;
                }
                db.save_inbox_progress(&p)?;
                // nobody knows what the server is up to now, the next look starts afresh
                return Err(e);
            }
        }
        p.last = uid;
        db.save_inbox_progress(&p)?;
    }
    c.close().await;
    Ok(found)
}

/// Fetches and keeps one mail. False if there was nothing new in it.
async fn take_one(db: &Db, s: &MailSettings, c: &mut Imap, uid: u32) -> DbResult<bool> {
    let Some((raw, whole)) = c.fetch(uid).await? else { return Ok(false) };
    let m = tokio::task::spawn_blocking(move || read(&raw, whole)).await.unwrap_or_else(|_| read(b"", true));
    let Some(id) = db.take_mail(&m, s.from_email.trim())? else { return Ok(false) };
    tell_owner(db, s, id, &m).await;
    Ok(true)
}

/// Tells the owner that a customer wrote, if they get their notices somewhere else than in the
/// mailbox the answer is in anyway.
async fn tell_owner(db: &Db, s: &MailSettings, id: i64, m: &Incoming) {
    let to = s.owner_email_or_from();
    let elsewhere = ![s.from_email.trim(), s.username.trim()].iter().any(|a| a.eq_ignore_ascii_case(&to));
    let fresh = m.sent.is_none_or(|t| chrono::Utc::now() - t < chrono::Duration::hours(NEWS_HOURS));
    if !s.notify_replies || !elsewhere || !fresh || m.kind == "auto" || m.from_email.eq_ignore_ascii_case(&to) {
        return;
    }
    let Ok(mail) = db.inbox_mail(id) else { return };
    let Some(order) = mail.order_id else { return };
    let number = &mail.order_number;
    let subject = if m.kind == "fehler" { format!("E-Mail zu {number} kam nicht an") } else { format!("Antwort zu {number} von {}", mail.who()) };
    let files = if mail.files.is_empty() { String::new() } else { format!("\n\nAnhänge: {}", mail.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")) };
    let link = s.page(&format!("#order-{order}"));
    let place = if link.is_empty() { format!("Du findest sie in Layra unter Aufträge › {number}.") } else { format!("In Layra ansehen und beantworten: {link}") };
    let body = format!("{} <{}> schreibt zu Auftrag {number}:\n\nBetreff: {}\n\n{}{files}\n\n{place}\n", mail.who(), mail.from_email, mail.subject, mail.text);
    let _ = crate::mail::send_logged(db, Some(order), "benachrichtigung", Mail { to, subject, body, to_customer: false, ..Default::default() }).await;
}

fn clean_up(db: &Db, now: chrono::DateTime<chrono::Utc>) -> DbResult<usize> {
    let before = (now - chrono::Duration::days(KEEP_DAYS)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    db.c().execute("DELETE FROM inbox WHERE order_id IS NULL AND created < ?1", params![before]).map_err(err)
}

pub async fn run(db: Arc<Db>) {
    let mut last = String::new();
    loop {
        tokio::time::sleep(Duration::from_secs(EVERY)).await;
        if let Err(e) = clean_up(&db, chrono::Utc::now()) {
            tracing::warn!("Alte E-Mails löschen: {e}");
        }
        if db.mail_settings().inbox().is_none() {
            continue;
        }
        let _busy = crate::tasks::busy().await;
        let e = fetch(&db).await.err().unwrap_or_default();
        if !e.is_empty() && e != last {
            tracing::warn!("Postfach: {e}");
        }
        last = e;
    }
}

/// For the header.
pub fn status(db: &Db) -> System {
    let sys = |level, text: &str, detail: String| crate::status::sys("inbox", "Postfach", level, text, detail);
    let Some(a) = db.mail_settings().inbox() else {
        return sys("off", "nicht eingerichtet", "Damit Layra die Antworten deiner Kunden zeigt, trag unter Einstellungen → E-Mail den IMAP-Server ein.".into());
    };
    let p = db.inbox_progress();
    if !p.error.is_empty() {
        return sys("bad", "nicht erreichbar", format!("{}. Neue Antworten von Kunden fehlen in Layra, bis es wieder geht.", p.error.trim_end_matches('.')));
    }
    if p.checked.is_empty() {
        return sys("warn", "verbindet …", format!("Layra holt gleich zum ersten Mal E-Mails von {}.", a.host));
    }
    sys("ok", "verbunden", format!("Layra holt neue E-Mails alle {} Minuten von {}.", EVERY / 60, a.host))
}

// ---------- answering ----------

/// Address an answer goes to.
fn answer_to(m: &InboxMail) -> &str {
    if m.reply_to.is_empty() { &m.from_email } else { &m.reply_to }
}

/// The answer to a mail, with a gap for the text and the mail below.
pub fn draft(db: &Db, id: i64) -> DbResult<(String, Draft)> {
    let m = db.inbox_mail(id)?;
    let order = m.order_id.map(|o| db.order(o)).transpose()?.flatten();
    let en = order.as_ref().is_some_and(|o| o.language == "en");
    let customer = order.as_ref().filter(|o| o.customer_email.trim().eq_ignore_ascii_case(&m.from_email)).map(|o| o.customer_name.as_str());
    let name = crate::mail::plain_name(customer.unwrap_or(&m.from_name)).map(|n| format!(" {n}")).unwrap_or_default();
    let day = chrono::DateTime::parse_from_rfc3339(&m.sent).map(|t| t.with_timezone(&chrono::Local)).ok();
    let wrote = match (en, day) {
        (true, Some(d)) => format!("On {} {} wrote:", d.format("%d %B %Y"), m.who()),
        (true, None) => format!("{} wrote:", m.who()),
        (false, Some(d)) => format!("Am {} schrieb {}:", d.format("%d.%m.%Y um %H:%M"), m.who()),
        (false, None) => format!("{} schrieb:", m.who()),
    };
    let quote = m.text.lines().map(|l| format!("> {l}").trim_end().to_string()).collect::<Vec<_>>().join("\n");
    let (hello, bye) = if en { ("Hello", "Best regards") } else { ("Hallo", "Viele Grüße") };
    let subject = if ["re:", "aw:"].iter().any(|p| m.subject.to_lowercase().starts_with(p)) { m.subject.clone() } else { format!("Re: {}", m.subject) };
    let body = format!("{hello}{name},\n\n\n\n{bye}\n{}\n\n{wrote}\n{quote}\n", crate::mail::signature(&db.company()));
    Ok((answer_to(&m).to_string(), Draft { subject: subject.trim().to_string(), body }))
}

/// Sends an answer. The mail counts as done then.
pub async fn answer(db: &Db, id: i64, t: crate::quotes::MailText) -> DbResult<()> {
    let m = db.inbox_mail(id)?;
    if t.subject.trim().is_empty() || t.body.trim().is_empty() {
        return Err("Betreff und Text dürfen nicht leer sein".into());
    }
    let to = if t.to.trim().is_empty() { answer_to(&m).to_string() } else { t.to.trim().to_string() };
    let message_id: String = db.c().query_row("SELECT message_id FROM inbox WHERE id = ?1", params![id], |r| r.get(0)).map_err(err)?;
    let mail = Mail { to, subject: t.subject, body: t.body, answers: Some(message_id).filter(|i| !i.is_empty()), to_customer: true, ..Default::default() };
    crate::mail::send_logged(db, m.order_id, ANSWER, mail).await?;
    db.c().execute("UPDATE inbox SET seen = 1, answered = ?2 WHERE id = ?1", params![id, now()]).map_err(err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoice_mail::tests::{plain, smtp, use_port};
    use crate::orders::OrderInput;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn order(db: &Db, email: &str) -> i64 {
        let input = OrderInput { title: "Halter".into(), customer_name: "Max Muster".into(), customer_email: email.into(), ..Default::default() };
        db.create_request(&input, "shop", "", "", "de").unwrap()
    }

    fn mail(head: &str, body: &str) -> Vec<u8> {
        format!("Date: Sun, 27 Dec 2026 10:00:00 +0100\r\n{head}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes()
    }

    type Box_ = Arc<Mutex<Vec<(u32, Vec<u8>)>>>;

    /// A mailbox: enough of IMAP for one that reads it.
    async fn imap(mails: Box_) -> u16 {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((s, _)) = l.accept().await {
                let (r, mut w) = s.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"* OK ready\r\n").await.unwrap();
                while let Ok(Some(line)) = lines.next_line().await {
                    let (tag, cmd) = line.split_once(' ').unwrap();
                    let all = mails.lock().unwrap().clone();
                    let mut out = Vec::new();
                    let mut end = "OK done";
                    if cmd.starts_with("LOGIN") {
                        if cmd != r#"LOGIN "shop" "a\"b""# {
                            end = "NO wrong password";
                        }
                    } else if cmd == "EXAMINE INBOX" {
                        let next = all.last().map_or(1, |m| m.0 + 1);
                        out = format!("* {} EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT {next}] ok\r\n", all.len()).into_bytes();
                    } else if let Some(q) = cmd.strip_prefix("UID SEARCH ") {
                        // like a real one: "9:*" always finds the newest
                        let from: u32 = q.strip_prefix("UID ").map_or(0, |r| r.trim_end_matches(":*").parse().unwrap());
                        let last = all.last().map_or(0, |m| m.0);
                        let ids: Vec<String> = all.iter().filter(|m| m.0 >= from.min(last)).map(|m| m.0.to_string()).collect();
                        out = format!("* SEARCH {}\r\n", ids.join(" ")).into_bytes();
                    } else if let Some(q) = cmd.strip_prefix("UID FETCH ") {
                        let (uid, what) = q.split_once(' ').unwrap();
                        let m = &all.iter().find(|m| m.0.to_string() == uid).unwrap().1;
                        if m == b"broken" {
                            end = "NO this mail cannot be read";
                        } else if what.contains("BODY") {
                            assert!(what.contains("PEEK"), "the mail stays unread");
                            out = format!("* 1 FETCH (UID {uid} BODY[] {{{}}}\r\n", m.len()).into_bytes();
                            out.extend(m);
                            out.extend(b")\r\n");
                        } else {
                            out = format!("* 1 FETCH (RFC822.SIZE {} UID {uid})\r\n", m.len()).into_bytes();
                        }
                    }
                    out.extend(format!("{tag} {end}\r\n").bytes());
                    w.write_all(&out).await.unwrap();
                }
            }
        });
        port
    }

    fn set_up(db: &Db, smtp: u16, imap: u16) {
        use_port(db, smtp);
        let s = MailSettings {
            imap_host: "127.0.0.1".into(), imap_port: imap, imap_security: "none".into(), imap_username: "shop".into(), imap_password: "a\"b".into(),
            owner_email: "niklas@example.net".into(), ..db.mail_settings()
        };
        db.save_mail_settings(&s).unwrap();
    }

    #[tokio::test]
    async fn answers_find_their_order() {
        let db = Db::open_memory();
        let (port, mut rx) = smtp().await;
        let mails: Box_ = Default::default();
        set_up(&db, port, imap(mails.clone()).await);
        let put = |uid: u32, raw: Vec<u8>| mails.lock().unwrap().push((uid, raw));
        assert_eq!(fetch(&db).await.unwrap(), 0, "an empty mailbox");

        let id = order(&db, "max@example.org");
        let q = |body: &str| crate::quotes::MailText { subject: "Rückfrage".into(), body: body.into(), ..Default::default() };
        crate::quotes::message(&db, id, "rueckfrage", q("Welche Farbe?"), true).await.unwrap();
        let sent = rx.recv().await.unwrap();
        let asked = ids(sent.lines().find(|l| l.starts_with("Message-ID:")).unwrap()).remove(0);

        let date = chrono::Utc::now().to_rfc2822();
        put(3, format!("Date: {date}\r\nMessage-ID: <1@x.de>\r\nIn-Reply-To: <{asked}>\r\nFrom: Max Privat <privat@x.de>\r\nSubject: Aw: Rueckfrage\r\n\r\nBitte in Rot.\r\n\r\nAm 27.12.2026 um 10:00 schrieb PrintLab:\r\n> Welche Farbe?\r\n").into_bytes());
        put(4, mail("Message-ID: <2@x.de>\r\nFrom: news@shop.example\r\nSubject: =?utf-8?q?Gro=C3=9Fer_Verkauf?=", "Kauf das!"));
        put(5, sent.replace('\n', "\r\n").into_bytes()); // the copy to the owner
        assert_eq!(fetch(&db).await.unwrap(), 2);
        let list = db.order_inbox(id).unwrap();
        assert_eq!((list.len(), list[0].text.as_str(), list[0].seen), (1, "Bitte in Rot.", false));
        assert!(list[0].full.as_ref().unwrap().contains("> Welche Farbe?"));
        let other = db.inbox().unwrap().into_iter().find(|m| m.order_id.is_none()).unwrap();
        assert_eq!((other.subject.as_str(), db.inbox_unread().unwrap()), ("Großer Verkauf", 2));
        let notice = plain(&rx.recv().await.unwrap());
        assert!(notice.contains("Bitte in Rot.") && notice.contains("Max Privat"), "{notice}");

        // the question is answered, the owner has something to read
        let o = db.order(id).unwrap().unwrap();
        let flow = crate::workflow::flow(&db, &o).unwrap();
        assert_eq!(flow.steps.iter().find(|s| s.key == "antwort").unwrap().state, crate::workflow::State::Done);
        let todo = crate::workflow::todo(&db).unwrap();
        assert_eq!((todo.len(), todo[0].key, todo[0].hint.as_str()), (1, "mail", "„Bitte in Rot.“"));

        // the answer of the owner
        let (to, d) = draft(&db, list[0].id).unwrap();
        assert_eq!((to.as_str(), d.subject.as_str()), ("privat@x.de", "Aw: Rueckfrage"));
        assert!(d.body.starts_with("Hallo Max Privat,\n\n\n\nViele Grüße") && d.body.ends_with("schrieb Max Privat:\n> Bitte in Rot.\n"), "{}", d.body);
        answer(&db, list[0].id, crate::quotes::MailText { subject: d.subject, body: "Gern!".into(), ..Default::default() }).await.unwrap();
        let sent = rx.recv().await.unwrap();
        assert!(sent.contains("In-Reply-To: <1@x.de>") && sent.contains("To: privat@x.de"), "{sent}");
        assert_ne!(crate::workflow::todo(&db).unwrap()[0].key, "mail");

        assert_eq!(fetch(&db).await.unwrap(), 0, "nothing twice");
        assert!(rx.try_recv().is_err(), "no notice about the newsletter");
        db.delete_order(id).unwrap();
        assert_eq!(db.inbox().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_broken_mail_does_not_hold_up_the_others() {
        let db = Db::open_memory();
        let mails: Box_ = Default::default();
        set_up(&db, 1, imap(mails.clone()).await);
        assert_eq!(fetch(&db).await.unwrap(), 0);
        for (uid, raw) in [(3, mail("Message-ID: <3@x.de>\r\nFrom: a@x.de\r\nSubject: Eins", "1")), (4, b"broken".to_vec()), (5, mail("Message-ID: <5@x.de>\r\nFrom: a@x.de\r\nSubject: Zwei", "2"))] {
            mails.lock().unwrap().push((uid, raw));
        }
        let subjects = |db: &Db| {
            let mut l: Vec<String> = db.inbox().unwrap().into_iter().map(|m| m.subject).collect();
            l.sort();
            l
        };
        for _ in 0..TRIES {
            assert!(fetch(&db).await.unwrap_err().contains("cannot be read"));
        }
        assert_eq!(subjects(&db), ["Eine E-Mail fehlt hier", "Eins"], "the owner knows that one is missing");
        assert_eq!(fetch(&db).await.unwrap(), 1);
        assert_eq!((subjects(&db).len(), status(&db).level), (3, "ok"));
        assert_eq!(fetch(&db).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn says_what_is_wrong() {
        let db = Db::open_memory();
        assert_eq!(status(&db).level, "off");
        set_up(&db, 1, imap(Default::default()).await);
        db.save_mail_settings(&MailSettings { imap_password: "falsch".into(), ..db.mail_settings() }).unwrap();
        assert!(fetch(&db).await.unwrap_err().contains("wrong password"));
        assert_eq!(status(&db).level, "bad");
        let own = MailSettings { username: "a".into(), password: "b".into(), imap_username: String::new(), ..db.mail_settings() }.inbox().unwrap();
        assert_eq!((own.username.as_str(), own.password.as_str()), ("a", "b"), "without an own user the one for sending");
    }

    #[test]
    fn order_by_number_or_address() {
        let db = Db::open_memory();
        let (old, new) = (order(&db, "max@example.org"), order(&db, "Max@Example.org"));
        db.c().execute("UPDATE orders SET created = '2020-01-01T00:00:00Z' WHERE id = ?1", params![old]).unwrap();
        let erika = order(&db, "erika@example.org");
        db.c().execute("UPDATE orders SET id = 4 WHERE id = ?1", params![erika]).unwrap();
        let find = |head: &str, body: &str| db.order_for_mail(&read(&mail(head, body), true)).unwrap();
        assert_eq!(find("From: max@example.org\r\nSubject: Hallo", "Wie weit?"), Some(new));
        assert_eq!(find("From: max@example.org\r\nSubject: Hallo", &format!("Es geht um {}.", order_number(old))), Some(old));
        assert_eq!(find(&format!("From: x@y.de\r\nSubject: Re: Angebot {}", order_number(old)), ""), Some(old));
        assert_eq!(find("From: x@y.de\r\nSubject: Papier A-4", ""), None, "that is a size of paper");
        assert_eq!(find("From: erika@example.org\r\nSubject: A-4", ""), Some(4));
        assert_eq!(find("From: formular@y.de\r\nReply-To: erika@example.org\r\nSubject: Hallo", ""), Some(4));

        db.log_sent(Some(old), "angebot", "max@example.org", "Angebot", None, "weg@example.org");
        let lost = read(&mail("From: MAILER-DAEMON@x.de\r\nSubject: Undelivered", "Unknown user\n\nMessage-ID: <weg@example.org>"), true);
        assert_eq!((lost.kind, db.order_for_mail(&lost).unwrap()), ("fehler", Some(old)));
        let away = read(&mail("From: max@example.org\r\nAuto-Submitted: auto-replied\r\nSubject: Urlaub", "Bin weg"), true);
        assert_eq!(away.kind, "auto");
        let id = db.take_mail(&away, "shop@example.org").unwrap().unwrap();
        assert!(db.inbox_mail(id).unwrap().seen && db.last_answer(new).unwrap().is_none());
    }

    #[test]
    fn files_and_pages() {
        let db = Db::open_memory();
        let id = order(&db, "max@example.org");
        let raw = b"From: max@example.org\r\nSubject: Foto\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>Hier <b>das</b> Foto</p><script>alert(1)</script>\r\n--b\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\nContent-Disposition: inline; filename=logo.png\r\nContent-Transfer-Encoding: base64\r\n\r\nQUJD\r\n--b\r\nContent-Type: model/stl; name=\"a/b.stl\"\r\nContent-Disposition: attachment; filename=\"a/b.stl\"\r\nContent-Transfer-Encoding: base64\r\n\r\nQUJD\r\n--b--\r\n";
        let m = db.take_mail(&read(raw, true), "shop@example.org").unwrap().unwrap();
        let m = db.inbox_mail(m).unwrap();
        assert!(m.text.contains("Hier das Foto") && !m.text.contains('<') && !m.text.contains("alert"), "{}", m.text);
        assert_eq!(m.files.len(), 1, "not the logo of the signature");
        assert!(db.files(id).unwrap().is_empty(), "only on request, files of an order may go to eBay");
        db.inbox_file_to_order(m.files[0].id).unwrap();
        assert_eq!(db.files(id).unwrap()[0].name, "b.stl");
        db.set_inbox_order(m.id, None).unwrap();
        assert!(db.inbox_file_to_order(m.files[0].id).is_err());
        assert_eq!(clean_up(&db, chrono::Utc::now()).unwrap(), 0);
        assert_eq!(clean_up(&db, chrono::Utc::now() + chrono::Duration::days(KEEP_DAYS + 1)).unwrap(), 1);
        assert!(db.inbox_file(m.files[0].id).unwrap().is_none());
        assert_eq!(read(b"", true).kind, "mail");
        assert_eq!(read(&[0xff, 0, 10, 13], true).kind, "mail");
    }

    #[test]
    fn only_what_is_new() {
        let new = |s: &str| new_part(s);
        assert_eq!(new("Rot bitte\n\nVon: PrintLab <a@b.de>\nGesendet: Sonntag\nAn: Max\nBetreff: Frage\n\nWelche Farbe?").as_deref(), Some("Rot bitte"));
        assert_eq!(new("Rot\n\nAm So., 27. Dez. 2026 um 10:00 Uhr schrieb Mirra's PrintLab <\nshop@printlab.de>:\n\n> Farbe?").as_deref(), Some("Rot"));
        assert_eq!(new("Red\n\nOn 27 Dec 2026 PrintLab wrote:\n> Colour?\n> Bye").as_deref(), Some("Red"));
        assert_eq!(new("Hallo\n\n> Farbe?\nRot\n> Größe?\nEgal"), None, "answers between the lines");
        assert_eq!(new("> Farbe?\n\nRot"), None);
        assert_eq!(new("Am Montag passt es mir gut."), None);
    }
}
