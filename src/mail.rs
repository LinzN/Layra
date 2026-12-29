//! E-mail over SMTP: confirmation of shop requests, quotes and invoices as PDF.

use crate::db::Db;
use crate::invoice::money;
use crate::orders::{order_number, Company, Order};
use crate::shop::Estimate;
use lettre::message::header::ContentType;
use lettre::message::{Attachment as MailAttachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use crate::sql::params;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// SMTP account and what is sent automatically (Einstellungen → E-Mail).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MailSettings {
    pub host: String,
    pub port: u16,
    /// "starttls" (port 587), "tls" (port 465) or "none".
    pub security: String,
    pub username: String,
    pub password: String,
    pub from_name: String,
    pub from_email: String,
    /// Where notifications about new requests and orders go (default: from_email).
    pub owner_email: String,
    /// Send yourself a copy (BCC) of every mail to a customer.
    pub bcc_self: bool,
    /// Confirm shop requests to the customer with the non-binding price.
    pub confirm_requests: bool,
    /// Tell the customer how far the order is: paid, printing, printed, on its way (or ready).
    pub tell_paid: bool,
    pub tell_printing: bool,
    pub tell_printed: bool,
    pub tell_shipped: bool,
    /// Tell the owner about new shop requests (with the 3D file attached).
    pub notify_owner: bool,
    /// Tell the owner about new eBay and Etsy orders.
    pub notify_orders: bool,
    /// Tell the owner when a print runs on a spool with at most this many grams left.
    pub notify_spool: bool,
    pub notify_spool_g: f64,
    /// Read the inbox and show what customers answer. Empty = off.
    pub imap_host: String,
    pub imap_port: u16,
    /// "tls" (port 993), "starttls" (port 143) or "none".
    pub imap_security: String,
    /// Sign-in for the inbox, empty = the one for sending.
    pub imap_username: String,
    pub imap_password: String,
    /// Tell the owner when a customer answers.
    pub notify_replies: bool,
    /// Remind the owner of what waits for them.
    pub remind_owner: bool,
    /// Days between two reminders of things that can wait.
    pub remind_days: u32,
    /// Hour of the day from which the reminder may go out.
    pub remind_hour: u32,
    /// Address of Layra for links in the mails to the owner. None = never set, empty = no links.
    pub layra_url: Option<String>,
}

impl Default for MailSettings {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 587,
            security: "starttls".into(),
            username: String::new(),
            password: String::new(),
            from_name: String::new(),
            from_email: String::new(),
            owner_email: String::new(),
            bcc_self: false,
            confirm_requests: true,
            tell_paid: true,
            tell_printing: true,
            tell_printed: true,
            tell_shipped: true,
            notify_owner: true,
            notify_orders: true,
            notify_spool: true,
            notify_spool_g: 80.0,
            imap_host: String::new(),
            imap_port: 993,
            imap_security: "tls".into(),
            imap_username: String::new(),
            imap_password: String::new(),
            notify_replies: true,
            remind_owner: true,
            remind_days: 3,
            remind_hour: 8,
            layra_url: None,
        }
    }
}

impl MailSettings {
    pub fn configured(&self) -> bool {
        !self.host.trim().is_empty() && !self.from_email.trim().is_empty()
    }

    /// The inbox to read, None if it is not set up.
    pub fn inbox(&self) -> Option<crate::imap::Account> {
        // its own password only counts together with its own user
        let own = !self.imap_username.trim().is_empty();
        (self.configured() && !self.imap_host.trim().is_empty()).then(|| crate::imap::Account {
            host: self.imap_host.trim().to_string(),
            port: self.imap_port,
            security: self.imap_security.clone(),
            username: if own { &self.imap_username } else { &self.username }.trim().to_string(),
            password: if own && !self.imap_password.is_empty() { &self.imap_password } else { &self.password }.clone(),
        })
    }

    pub fn owner_email_or_from(&self) -> String {
        if self.owner_email.trim().is_empty() { self.from_email.trim() } else { self.owner_email.trim() }.to_string()
    }

    /// Address of a page of Layra ("#order-12"), empty if Layra's own address is not known.
    pub fn page(&self, page: &str) -> String {
        self.layra_url.as_deref().filter(|u| !u.is_empty()).map(|u| format!("{u}/{page}")).unwrap_or_default()
    }

    /// Checks what was typed in.
    pub fn check(&mut self) -> Result<(), String> {
        if let Some(url) = &self.layra_url {
            let url = url.trim().split(['#', '?']).next().unwrap_or("").trim_end_matches('/').to_string();
            let host = url.strip_prefix("https://").or(url.strip_prefix("http://"));
            if !url.is_empty() && host.is_none_or(|h| h.is_empty() || h.contains(char::is_whitespace)) {
                return Err("Die Adresse von Layra fängt mit https:// oder http:// an".into());
            }
            self.layra_url = Some(url);
        }
        self.imap_host = self.imap_host.trim().to_string();
        if !matches!(self.imap_security.as_str(), "tls" | "starttls" | "none") {
            return Err("Unbekannte Verschlüsselung für das Postfach".into());
        }
        self.notify_spool_g = self.notify_spool_g.clamp(1.0, 5000.0);
        self.remind_days = self.remind_days.clamp(1, 60);
        self.remind_hour = self.remind_hour.min(crate::reminder::LAST_HOUR);
        Ok(())
    }
}

pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Mail {
    pub to: String,
    pub subject: String,
    pub body: String,
    pub reply_to: Option<String>,
    pub attachments: Vec<Attachment>,
    /// Copy to the sender if bcc_self is set (mails to customers).
    pub to_customer: bool,
    /// Message-ID of the mail this one answers.
    pub answers: Option<String>,
}

fn mailbox(name: &str, email: &str) -> Result<Mailbox, String> {
    let addr = email.trim().parse().map_err(|_| format!("Ungültige E-Mail-Adresse: {email}"))?;
    Ok(Mailbox::new((!name.trim().is_empty()).then(|| name.trim().to_string()), addr))
}

/// Sends a mail and returns the Message-ID it got.
pub async fn send(s: &MailSettings, m: Mail) -> Result<String, String> {
    if !s.configured() {
        return Err("Kein E-Mail-Konto eingerichtet (Einstellungen → E-Mail)".into());
    }
    let from = mailbox(&s.from_name, &s.from_email)?;
    let mut b = Message::builder().from(from.clone()).to(mailbox("", &m.to)?).subject(m.subject);
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let domain = from.email.domain().to_string();
    let id = format!("{}@{domain}", random.iter().map(|b| format!("{b:02x}")).collect::<String>());
    b = b.message_id(Some(format!("<{id}>")));
    if let Some(a) = &m.answers {
        b = b.in_reply_to(format!("<{a}>")).references(format!("<{a}>"));
    }
    if let Some(r) = m.reply_to.as_deref().filter(|r| !r.trim().is_empty()) {
        b = b.reply_to(mailbox("", r)?);
    }
    if m.to_customer && s.bcc_self {
        b = b.bcc(from);
    }
    let mut parts = MultiPart::mixed().singlepart(SinglePart::plain(m.body));
    for a in m.attachments {
        let ct = ContentType::parse(&a.content_type).unwrap_or(ContentType::parse("application/octet-stream").unwrap());
        parts = parts.singlepart(MailAttachment::new(a.name).body(a.data, ct));
    }
    let msg = b.multipart(parts).map_err(|e| format!("E-Mail konnte nicht erstellt werden: {e}"))?;

    let host = s.host.trim();
    let builder = match s.security.as_str() {
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(host),
        "none" => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)),
        _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host),
    }
    .map_err(|e| format!("SMTP-Server: {e}"))?;
    let mut builder = builder.port(s.port).timeout(Some(Duration::from_secs(30)));
    if !s.username.is_empty() {
        builder = builder.credentials(Credentials::new(s.username.clone(), s.password.clone()));
    }
    builder.build().send(msg).await.map_err(|e| format!("Versand fehlgeschlagen: {e}"))?;
    Ok(id)
}

/// A sent (or failed) mail, shown with the order.
#[derive(Clone, Debug, Serialize)]
pub struct MailLog {
    pub id: i64,
    pub order_id: Option<i64>,
    pub kind: String,
    pub recipient: String,
    pub subject: String,
    pub error: Option<String>,
    pub created: String,
}

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mail_log (
    id        INTEGER PRIMARY KEY,
    order_id  INTEGER,
    kind      TEXT NOT NULL,
    recipient TEXT NOT NULL,
    subject   TEXT NOT NULL,
    error     TEXT,
    created   TEXT NOT NULL,
    message_id TEXT NOT NULL DEFAULT ''
);
"#;

impl Db {
    pub fn mail_settings(&self) -> MailSettings {
        self.setting_json("mail").unwrap_or_default()
    }

    pub fn save_mail_settings(&self, s: &MailSettings) -> Result<(), String> {
        self.set_setting("mail", &serde_json::to_string(s).map_err(|e| e.to_string())?)
    }

    pub fn log_mail(&self, order_id: Option<i64>, kind: &str, to: &str, subject: &str, error: Option<&str>) {
        self.log_sent(order_id, kind, to, subject, error, "");
    }

    pub(crate) fn log_sent(&self, order_id: Option<i64>, kind: &str, to: &str, subject: &str, error: Option<&str>, message_id: &str) {
        let _ = self.c().execute(
            "INSERT INTO mail_log (order_id, kind, recipient, subject, error, created, message_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![order_id, kind, to, subject, error, crate::db::now(), message_id],
        );
    }

    pub fn mail_log(&self, order_id: i64) -> Result<Vec<MailLog>, String> {
        let c = self.c();
        let mut st = c
            .prepare("SELECT id, order_id, kind, recipient, subject, error, created FROM mail_log WHERE order_id = ?1 ORDER BY id DESC")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map(params![order_id], |r| {
                Ok(MailLog {
                    id: r.get(0)?,
                    order_id: r.get(1)?,
                    kind: r.get(2)?,
                    recipient: r.get(3)?,
                    subject: r.get(4)?,
                    error: r.get(5)?,
                    created: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
    }
}

/// Send and record the result.
pub async fn send_logged(db: &Db, order_id: Option<i64>, kind: &str, m: Mail) -> Result<(), String> {
    let (to, subject) = (m.to.clone(), m.subject.clone());
    let r = send(&db.mail_settings(), m).await;
    db.log_sent(order_id, kind, &to, &subject, r.as_ref().err().map(String::as_str), r.as_deref().unwrap_or(""));
    if let Err(e) = &r {
        tracing::warn!("Mail an {to} ({kind}): {e}");
    }
    r.map(|_| ())
}

pub(crate) fn signature(c: &Company) -> String {
    [c.owner.trim(), c.name.trim(), c.website.trim()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("\n")
}

pub fn number(v: f64, digits: usize) -> String {
    format!("{v:.digits$}").replace('.', ",")
}

/// What the customer asked for, for the mails.
pub struct RequestInfo<'a> {
    pub file_name: &'a str,
    pub material: &'a str,
    pub color: &'a str,
    pub quality: &'a str,
    pub quantity: u32,
    pub estimate: &'a Estimate,
    /// Discount code used in the request; the price range already has it taken off.
    pub discount: Option<&'a crate::discounts::DiscountCode>,
    /// Page where the customer sees how far the request is.
    pub status_url: Option<String>,
}

/// Adds the eBay link to a mail body, before the greeting at the end.
/// With a price (shop request at the guide price) the line says so.
/// `reserved`: the listing was made for this customer.
pub fn with_ebay_link(body: &str, url: &str, language: &str, price: Option<f64>, reserved: bool) -> String {
    let text = match (language == "en", price) {
        (true, None) if !reserved => format!("You can buy and pay for it directly on eBay: {url}"),
        (false, None) if !reserved => format!("Kaufen und bezahlen kannst du es direkt bei eBay: {url}"),
        (true, Some(p)) => format!("If you want to order right away at the estimated price of €{p:.2}, you can buy it directly on eBay (reserved for you): {url}"),
        (true, None) => format!("You can buy and pay for it directly on eBay, where it is reserved for you: {url}"),
        (false, Some(p)) => format!("Wenn du gleich zum voraussichtlichen Preis von {} bestellen möchtest, kannst du direkt auf eBay kaufen (für dich reserviert): {url}", money(p)),
        (false, None) => format!("Kaufen und bezahlen kannst du es direkt bei eBay, dort ist es für dich reserviert: {url}"),
    };
    let marks = ["\nViele Grüße", "\nBest regards"];
    match marks.iter().filter_map(|m| body.rfind(m)).max() {
        Some(i) => format!("{}\n{text}\n{}", body[..i].trim_end_matches('\n').to_string() + "\n", &body[i..]),
        None => format!("{}\n\n{text}\n", body.trim_end()),
    }
}

/// The customer's name if it looks like one. The confirmation goes to an address that nobody has
/// checked: without this, anyone could send texts and links to strangers in the name field.
pub fn plain_name(name: &str) -> Option<&str> {
    let name = name.trim();
    let letters = name.chars().all(|c| c.is_alphabetic() || " .-'’&".contains(c));
    let address = name.split(' ').any(|w| w.trim_end_matches('.').contains('.'));
    (!name.is_empty() && name.chars().count() <= 60 && letters && !address).then_some(name)
}

/// Longest part of the customer's message repeated in the confirmation.
const MESSAGE_MAX: usize = 1000;

/// The customer's message as a quote for the confirmation. Nothing in it may become a link,
/// for the same reason as in `plain_name`; the words themselves stay readable.
fn quoted_message(message: &str) -> Option<String> {
    let message = message.trim();
    if message.is_empty() {
        return None;
    }
    let cut = message.chars().count() > MESSAGE_MAX;
    let short: String = message.chars().take(MESSAGE_MAX).collect();
    let mut text = String::new();
    let mut chars = short.trim_end().chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        match c {
            '@' => text += " (at) ",
            ':' if next == Some('/') => text += ": ",
            '.' | '\u{ff0e}' | '\u{3002}' | '\u{ff61}' if next.is_some_and(char::is_alphabetic) => text += ". ",
            _ => text.push(c),
        }
    }
    if cut {
        text += " …";
    }
    Some(text.lines().map(|l| format!("> {l}").trim_end().to_string()).collect::<Vec<_>>().join("\n"))
}

/// Confirmation to the customer with the non-binding price.
pub fn request_confirmation(c: &Company, o: &Order, r: &RequestInfo) -> (String, String) {
    let name = if c.name.is_empty() { "uns" } else { &c.name };
    let mut e = r.estimate.clone();
    if let Some(d) = r.discount {
        e.low = crate::orders::round2(e.low - d.amount(e.low));
        e.high = crate::orders::round2(e.high - d.amount(e.high));
    }
    let e = &e;
    let greeting = plain_name(&o.customer_name).map(|n| format!(" {n}")).unwrap_or_default();
    let file = r.file_name.replace(' ', "_"); // no part of it may look like a web address
    let message = quoted_message(&o.message);
    let range = if (e.high - e.low).abs() < 0.01 { money(e.low) } else { format!("{} – {}", money(e.low), money(e.high)) };
    if o.language == "en" {
        let en_money = |v: f64| format!("€{v:.2}");
        let range = if (e.high - e.low).abs() < 0.01 { en_money(e.low) } else { format!("{} – {}", en_money(e.low), en_money(e.high)) };
        let color = r.color.replace(crate::shop::COLOR_OPEN, "to be agreed");
        let subject = format!("Your request {} at {}", crate::orders::order_number(o.id), if c.name.is_empty() { "our shop" } else { &c.name });
        let mut body = format!(
            "Hello{},\n\nthank you for your request! We received it as number {}.\n\nFile: {}\nMaterial: {}, colour: {}, quality: {}, quantity: {}\nEstimate: about {:.0} g and {:.1} h printing time per piece\n\nEstimated price: {} (non-binding, total, plus shipping)\n",
            greeting, crate::orders::order_number(o.id), file, r.material, color, r.quality, r.quantity, e.grams, e.hours, range
        );
        if let Some(d) = r.discount {
            body += &format!("Discount code {} ({}) is already deducted.\n", d.code, d.short().replace(',', "."));
        }
        if c.small_business {
            body += "No VAT is charged (small business, § 19 UStG).\n";
        }
        if !e.fits {
            body += "\nNote: the model is larger than our build volume. We will contact you about options.\n";
        }
        if let Some(m) = &message {
            body += &format!("\nYour message to us:\n{m}\n");
        }
        body += "\nThe price is an automatic estimate. We will check your model and send you a binding quote. You can then buy and pay on eBay.\n";
        if let Some(url) = &r.status_url {
            body += &format!("\nYou can check the status of your request here at any time: {url}\n");
        }
        body += &format!("\nBest regards\n{}\n", signature(c));
        return (subject, body);
    }
    let subject = format!("Deine Anfrage {} bei {}", crate::orders::order_number(o.id), name);
    let mut body = format!(
        "Hallo{},\n\nvielen Dank für deine Anfrage! Wir haben sie unter der Nummer {} erhalten.\n\nDatei: {}\nMaterial: {}, Farbe: {}, Qualität: {}, Stückzahl: {}\nGeschätzt: ca. {} g und {} h Druckzeit pro Stück\n\nVoraussichtlicher Preis: {} (unverbindlich, gesamt, zzgl. Versand)\n",
        greeting, crate::orders::order_number(o.id), file, r.material, r.color, r.quality, r.quantity, number(e.grams, 0), number(e.hours, 1), range
    );
    if let Some(d) = r.discount {
        body += &format!("Rabattcode {} ({}) ist bereits abgezogen.\n", d.code, d.short());
    }
    if c.small_business {
        body += "Gemäß § 19 UStG wird keine Umsatzsteuer berechnet.\n";
    }
    if !e.fits {
        body += "\nHinweis: Das Modell ist größer als unser Bauraum. Wir melden uns mit Möglichkeiten bei dir.\n";
    }
    if let Some(m) = &message {
        body += &format!("\nDeine Nachricht an uns:\n{m}\n");
    }
    body += "\nDer Preis ist eine automatische Schätzung. Wir prüfen dein Modell und schicken dir ein verbindliches Angebot. Kaufen und bezahlen kannst du dann bei eBay.\n";
    if let Some(url) = &r.status_url {
        body += &format!("\nWie weit deine Anfrage ist, siehst du jederzeit hier: {url}\n");
    }
    body += &format!("\nViele Grüße\n{}\n", signature(c));
    (subject, body)
}

/// The lines of a request for an article: "2 × Halter, Farbe: Rot" and what it costs.
fn article_lines(db_items: &[crate::orders::Item], english: bool) -> (Vec<String>, f64, f64) {
    let shipping: f64 = db_items.iter().filter(|i| crate::discounts::is_shipping(&i.description)).map(|i| i.total()).sum();
    let goods: Vec<_> = db_items.iter().filter(|i| !crate::discounts::is_shipping(&i.description)).collect();
    let show = |v: f64| if english { format!("€{v:.2}") } else { money(v) };
    let lines = goods
        .iter()
        .map(|i| {
            // name and variant, not the details of the article below them
            let text = i.description.lines().map(str::trim).filter(|l| !l.is_empty()).take(1 + i.variant_id.is_some() as usize).collect::<Vec<_>>().join(", ");
            format!("{} × {text}: {}", number(i.quantity, 0), show(i.total()))
        })
        .collect();
    (lines, goods.iter().map(|i| i.total()).sum(), shipping)
}

/// Confirmation to the customer who asked for an article in the shop.
pub fn article_confirmation(c: &Company, o: &Order, items: &[crate::orders::Item], status_url: Option<&str>) -> Draft {
    let en = o.language == "en";
    let number = crate::orders::order_number(o.id);
    let greeting = plain_name(&o.customer_name).map(|n| format!(" {n}")).unwrap_or_default();
    let (lines, goods, shipping) = article_lines(items, en);
    let mut parts = Vec::new();
    let subject;
    if en {
        subject = format!("Your request {number} at {}", if c.name.is_empty() { "our shop" } else { &c.name });
        let postage = if shipping > 0.0 { format!("Shipping: €{shipping:.2}") } else { "Free shipping".into() };
        let vat = if c.small_business { "\nNo VAT is charged (small business, § 19 UStG)." } else { "" };
        parts.push(format!("Hello{greeting},"));
        parts.push(format!("thank you for your request! We received it as number {number}."));
        parts.push(format!("{}\n{postage}\nTotal: €{:.2}{vat}", lines.join("\n"), goods + shipping));
        parts.extend(quoted_message(&o.message).map(|m| format!("Your message to us:\n{m}")));
        parts.push("We will have a look and send you an offer by email with the link to buy it on eBay. Your request is not a purchase yet.".into());
        parts.extend(status_url.map(|u| format!("You can check the status of your request here at any time: {u}")));
        parts.push(format!("Best regards\n{}\n", signature(c)));
    } else {
        subject = format!("Deine Anfrage {number} bei {}", if c.name.is_empty() { "uns" } else { &c.name });
        let postage = if shipping > 0.0 { format!("Versand: {}", money(shipping)) } else { "Kostenloser Versand".into() };
        let vat = if c.small_business { "\nGemäß § 19 UStG wird keine Umsatzsteuer berechnet." } else { "" };
        parts.push(format!("Hallo{greeting},"));
        parts.push(format!("vielen Dank für deine Anfrage! Wir haben sie unter der Nummer {number} erhalten."));
        parts.push(format!("{}\n{postage}\nZusammen: {}{vat}", lines.join("\n"), money(goods + shipping)));
        parts.extend(quoted_message(&o.message).map(|m| format!("Deine Nachricht an uns:\n{m}")));
        parts.push("Wir sehen uns die Anfrage an und schicken dir dann per E-Mail ein Angebot mit dem Link zum Kauf bei eBay. Mit der Anfrage hast du noch nichts gekauft.".into());
        parts.extend(status_url.map(|u| format!("Wie weit deine Anfrage ist, siehst du jederzeit hier: {u}")));
        parts.push(format!("Viele Grüße\n{}\n", signature(c)));
    }
    Draft { subject, body: parts.join("\n\n") }
}

/// Notification to the owner about a request for an article. `link`: its page in Layra.
pub fn article_notification(o: &Order, items: &[crate::orders::Item], link: &str) -> Draft {
    let number = crate::orders::order_number(o.id);
    let (lines, goods, shipping) = article_lines(items, false);
    let title = o.title.trim_start_matches("Anfrage:").trim();
    let message = if o.message.trim().is_empty() { "–" } else { o.message.trim() };
    let body = format!(
        "Jemand möchte einen Artikel aus dem Shop\n\nAuftrag: {number}\nKunde: {} <{}>\n\n{}\nVersand: {}\nZusammen: {}\n\nNachricht:\n{message}\n\nBestätigst du die Anfrage in Layra, stellt Layra den Artikel bei eBay ein und schickt dem Kunden den Link.\n{}",
        o.customer_name,
        o.customer_email,
        lines.join("\n"),
        money(shipping),
        money(goods + shipping),
        if link.is_empty() { format!("Du findest sie unter Aufträge › {number}.\n") } else { format!("{link}\n") },
    );
    Draft { subject: format!("Neue Anfrage {number}: {title} ({})", o.customer_name), body }
}

/// Notification to the owner about a new request.
/// `link`: page of the order in Layra, may be empty.
pub fn request_notification(o: &Order, r: &RequestInfo, link: &str) -> (String, String) {
    let e = r.estimate;
    let subject = format!("Neue Anfrage {}: {} ({})", crate::orders::order_number(o.id), r.file_name, o.customer_name);
    let body = format!(
        "Neue Anfrage aus dem Shop\n\nAuftrag: {}\nKunde: {} <{}>\n{}\n\nDatei: {}\nMaterial: {}, Farbe: {}, Qualität: {}, Stückzahl: {}\nSchätzung: {} g, {} h pro Stück, Richtpreis {} ({} – {}){}{}{}\n\nNachricht:\n{}\n\nIn Layra unter Aufträge › {} prüfen, slicen, Preis anpassen und das Angebot schicken.\n{}",
        crate::orders::order_number(o.id),
        o.customer_name,
        o.customer_email,
        o.customer_address,
        r.file_name,
        r.material,
        r.color,
        r.quality,
        r.quantity,
        number(e.grams, 0),
        number(e.hours, 1),
        money(e.price),
        money(e.low),
        money(e.high),
        if e.fits { "" } else { "\nACHTUNG: passt nicht in den Bauraum" },
        if e.available { "" } else { "\nACHTUNG: Filament nicht ausreichend auf Lager" },
        r.discount.map(|d| format!("\nRabattcode: {} ({})", d.code, d.short())).unwrap_or_default(),
        if o.message.trim().is_empty() { "–" } else { o.message.trim() },
        crate::orders::order_number(o.id),
        if link.is_empty() { String::new() } else { format!("{link}\n") }
    );
    (subject, body)
}

// ---------- mails the owner sends himself ----------

/// Where the link to the eBay listing goes in the text of a quote.
pub const EBAY_PLACEHOLDER: &str = "{eBay-Link}";

/// Subject and text of a mail, to be looked at and changed before it goes out.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Draft {
    pub subject: String,
    pub body: String,
}

pub(crate) fn hello(o: &Order) -> String {
    let name = plain_name(&o.customer_name).map(|n| format!(" {n}")).unwrap_or_default();
    if o.language == "en" { format!("Hello{name},") } else { format!("Hallo{name},") }
}

pub(crate) fn bye(c: &Company, o: &Order) -> String {
    format!("{}\n{}", if o.language == "en" { "Best regards" } else { "Viele Grüße" }, signature(c))
}

fn company_name(c: &Company, english: bool) -> &str {
    match c.name.trim() {
        "" if english => "us",
        "" => "uns",
        n => n,
    }
}

/// The line of a quote about buying on eBay: with the link, or that it follows.
pub fn ebay_line(english: bool, listed: bool) -> String {
    match (english, listed) {
        (true, true) => format!("You can buy and pay for it directly on eBay, where it is reserved for you: {EBAY_PLACEHOLDER}"),
        (true, false) => "You can buy and pay for it on eBay. We will send you the link to your listing in a separate email.".into(),
        (false, true) => format!("Kaufen und bezahlen kannst du es direkt bei eBay, dort ist es für dich reserviert: {EBAY_PLACEHOLDER}"),
        (false, false) => "Kaufen und bezahlen kannst du es bei eBay. Den Link zu deinem Angebot schicken wir dir in einer eigenen E-Mail.".into(),
    }
}

/// The same for an article that everybody can buy there: what to choose.
pub fn article_line(english: bool, choice: &str, quantity: i64) -> String {
    let choice = choice.trim();
    if english {
        let pick = match (choice.is_empty(), quantity > 1) {
            (true, false) => String::new(),
            (true, true) => format!(" Please choose a quantity of {quantity} there."),
            (false, false) => format!(" Please choose “{choice}” there."),
            (false, true) => format!(" Please choose “{choice}” and a quantity of {quantity} there."),
        };
        return format!("You can buy and pay for it directly on eBay: {EBAY_PLACEHOLDER}{pick}");
    }
    let pick = match (choice.is_empty(), quantity > 1) {
        (true, false) => String::new(),
        (true, true) => format!(" Wähl dort bitte {quantity} Stück."),
        (false, false) => format!(" Wähl dort bitte „{choice}“."),
        (false, true) => format!(" Wähl dort bitte „{choice}“ und {quantity} Stück."),
    };
    format!("Kaufen und bezahlen kannst du es direkt bei eBay: {EBAY_PLACEHOLDER}{pick}")
}

/// The quote as a mail; the PDF with the positions is attached. `ebay`: the line about buying.
pub fn quote_draft(c: &Company, o: &Order, total: f64, shipping: f64, valid_until: &str, ebay: &str) -> Draft {
    let en = o.language == "en";
    let number = crate::orders::order_number(o.id);
    let firm = company_name(c, en);
    let valid = chrono::NaiveDate::parse_from_str(valid_until, "%Y-%m-%d");
    let (subject, first, until) = if en {
        let with = if shipping > 0.0 { format!(", including €{shipping:.2} for shipping") } else { String::new() };
        (
            format!("Your quote {number} from {firm}"),
            format!("thank you for your request. Please find our quote of €{total:.2}{with} attached."),
            valid.map(|d| format!("The quote is valid until {}.", d.format("%d %B %Y"))),
        )
    } else {
        let with = if shipping > 0.0 { format!(", darin sind {} Versand enthalten", money(shipping)) } else { String::new() };
        (
            format!("Dein Angebot {number} von {firm}"),
            format!("vielen Dank für deine Anfrage. Im Anhang findest du unser Angebot über {}{with}.", money(total)),
            valid.map(|d| format!("Das Angebot gilt bis zum {}.", d.format("%d.%m.%Y"))),
        )
    };
    let parts = [hello(o), first, ebay.to_string(), until.unwrap_or_default(), bye(c, o)];
    Draft { subject, body: parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n") }
}

/// Reminder that a quote is still open. It goes out once, `url` is the eBay listing, `reserved`
/// if it was made for this customer.
pub fn reminder_draft(c: &Company, o: &Order, total: f64, valid_until: &str, url: Option<&str>, reserved: bool) -> Draft {
    let en = o.language == "en";
    let number = crate::orders::order_number(o.id);
    let date = chrono::NaiveDate::parse_from_str(valid_until, "%Y-%m-%d").ok();
    let (subject, first, link, last) = if en {
        let until = date.map(|d| format!(" It is valid until {}.", d.format("%d %B %Y"))).unwrap_or_default();
        (
            format!("Your quote {number} from {} is still open", company_name(c, true)),
            format!("we sent you our quote {number} of €{total:.2} a few days ago.{until}"),
            url.map(|u| if reserved { format!("On eBay it is still reserved for you: {u}") } else { format!("You can still buy it on eBay: {u}") }),
            "If you have a question or would like something changed, simply reply to this email. If you do not need it any more, there is nothing you have to do.",
        )
    } else {
        let until = date.map(|d| format!(" Es gilt noch bis zum {}.", d.format("%d.%m.%Y"))).unwrap_or_default();
        (
            format!("Dein Angebot {number} von {} ist noch offen", company_name(c, false)),
            format!("vor ein paar Tagen haben wir dir unser Angebot {number} über {} geschickt.{until}", money(total)),
            url.map(|u| if reserved { format!("Bei eBay ist es weiterhin für dich reserviert: {u}") } else { format!("Bei eBay kannst du es weiterhin kaufen: {u}") }),
            "Wenn du noch eine Frage hast oder etwas geändert werden soll, antworte einfach auf diese E-Mail. Brauchst du es nicht mehr, musst du nichts tun.",
        )
    };
    let parts = [Some(hello(o)), Some(first), link, Some(last.to_string()), Some(bye(c, o))];
    Draft { subject, body: parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n") }
}

/// What the order is about, for the text of a mail: "Halter" for "Anfrage: Halter.stl".
fn about(o: &Order) -> String {
    let t = o.title.trim().trim_start_matches("Anfrage:").trim();
    let t = crate::library::name_from_file(t);
    if t.is_empty() { String::new() } else { t.replace(['/', ':'], " ").replace('.', " ") }
}

/// Mail with a question to the customer; `text` is the question.
pub fn question_draft(c: &Company, o: &Order, text: &str) -> Draft {
    let (en, number, what) = (o.language == "en", crate::orders::order_number(o.id), about(o));
    let request = matches!(o.status.as_str(), "anfrage" | "angebot");
    let (subject, first, last) = if en {
        let what = if what.is_empty() { String::new() } else { format!(" “{what}”") };
        if request {
            (format!("A question about your request {number}"), format!("thank you for your request{what}. Before we can send you a quote, we have a question:"), "Simply reply to this email.")
        } else {
            (format!("A question about your order {number}"), format!("we have a question about your order{what}:"), "Simply reply to this email.")
        }
    } else {
        let what = if what.is_empty() { String::new() } else { format!(" „{what}“") };
        if request {
            (
                format!("Rückfrage zu deiner Anfrage {number}"),
                format!("danke für deine Anfrage{what}. Bevor wir dir ein Angebot schicken können, haben wir noch eine Frage:"),
                "Antworte einfach auf diese E-Mail.",
            )
        } else {
            (format!("Rückfrage zu deinem Auftrag {number}"), format!("wir haben noch eine Frage zu deinem Auftrag{what}:"), "Antworte einfach auf diese E-Mail.")
        }
    };
    Draft { subject, body: [hello(o), first, text.trim().to_string(), last.into(), bye(c, o)].join("\n\n") }
}

/// Mail that says no to a request; `text` is the reason. `article`: it was for an article from
/// the shop, not for a part to be made.
pub fn decline_draft(c: &Company, o: &Order, text: &str, article: bool) -> Draft {
    let (en, number, what) = (o.language == "en", crate::orders::order_number(o.id), about(o));
    let (subject, first, last) = if en {
        let what = if what.is_empty() { String::new() } else { format!(" “{what}”") };
        if article {
            (format!("Your request {number}"), format!("thank you for your request{what}. Unfortunately we cannot offer it at the moment."), "If you like another article in our shop, feel free to send us a new request.")
        } else {
            (format!("Your request {number}"), format!("thank you for your request{what}. Unfortunately we cannot make it."), "If you have another idea or a changed model, feel free to send us a new request.")
        }
    } else {
        let what = if what.is_empty() { String::new() } else { format!(" „{what}“") };
        (
            format!("Deine Anfrage {number}"),
            if article { format!("danke für deine Anfrage{what}. Leider können wir dir den Artikel gerade nicht anbieten.") } else { format!("danke für deine Anfrage{what}. Leider können wir sie nicht umsetzen.") },
            if article { "Wenn dir etwas anderes aus unserem Shop gefällt, schick uns gern eine neue Anfrage." } else { "Wenn du eine andere Idee oder ein geändertes Modell hast, schick uns gern eine neue Anfrage." },
        )
    };
    let parts = [hello(o), first, text.trim().to_string(), last.into(), bye(c, o)];
    Draft { subject, body: parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n") }
}

// ---------- mails about the progress ----------

/// Page where the carrier shows the parcel, empty if Layra knows none.
fn tracking_url(carrier: &str, number: &str) -> String {
    match carrier {
        "DHL" | "Deutsche Post" => format!("https://www.dhl.de/de/privatkunden/pakete-empfangen/verfolgen.html?piececode={number}"),
        _ => String::new(),
    }
}

fn status_line(english: bool, url: Option<&str>) -> Option<String> {
    url.map(|u| if english { format!("You can check the status of your order here at any time: {u}") } else { format!("Wie weit dein Auftrag ist, siehst du jederzeit hier: {u}") })
}

/// What a mail about the progress of an order says.
pub struct Progress<'a> {
    /// See `customer_mails`: bezahlt, druck_start, druck_fertig, versendet or abholbereit.
    pub kind: &'a str,
    /// What comes next: "drucken", "packen" or empty.
    pub next: &'a str,
    pub parcel: bool,
    /// Carrier and number of the parcel.
    pub tracking: Option<(&'a str, &'a str)>,
    /// To be paid in cash when it is picked up.
    pub cash: Option<f64>,
    pub status_url: Option<String>,
    /// The customer hears of the next step as well.
    pub more: bool,
}

/// Mail that tells the customer how far the order is.
pub fn progress_draft(c: &Company, o: &Order, p: &Progress) -> Draft {
    let (en, number, what) = (o.language == "en", order_number(o.id), about(o));
    let named = |text: &str, without: &str| if what.is_empty() { without.to_string() } else { text.replace("{}", &what) };
    let then = |text: &str| if p.more { format!(" {text}") } else { String::new() };
    let status = status_line(en, p.status_url.as_deref());
    let (subject, first, second, third) = if en {
        match p.kind {
            "bezahlt" => (
                "Payment received",
                "we have received your payment, thank you!".to_string(),
                match p.next {
                    "drucken" => Some(named("Next, we will print “{}”.", "Next, we will print your order.")),
                    "packen" => Some("Next, we will pack your order.".into()),
                    _ => None,
                },
                status,
            ),
            "druck_start" => (
                "Your print has started",
                format!("{}{}", named("we have started printing “{}”.", "we have started your print."), then("We will write to you when it is finished.")),
                None,
                status,
            ),
            "druck_fertig" if p.parcel => (
                "Your print is finished",
                format!("{} We are now checking it and packing it for shipping.{}", named("“{}” has been printed.", "your print is finished."), then("We will write to you again when the parcel is on its way.")),
                None,
                status,
            ),
            "druck_fertig" => (
                "Your print is finished",
                format!("{} We are now checking it.{}", named("“{}” has been printed.", "your print is finished."), then("We will write to you again when you can pick it up.")),
                None,
                status,
            ),
            "abholbereit" => (
                "Ready for pickup",
                named("“{}” is finished and ready for pickup.", "your order is finished and ready for pickup."),
                Some("Simply reply to this email and tell us when it suits you.".into()),
                p.cash.map(|v| format!("You can pay the €{v:.2} in cash when you pick it up.")),
            ),
            _ => (
                "Your parcel is on its way",
                named("we have shipped your parcel with “{}”.", "we have shipped your parcel."),
                p.tracking.map(|(carrier, n)| match tracking_url(carrier, n) {
                    _ if carrier == "Andere" => format!("The tracking number is {n}."),
                    url if url.is_empty() => format!("It was sent with {carrier}, tracking number {n}."),
                    url => format!("It was sent with {carrier}, tracking number {n}. You can track it here: {url}"),
                }),
                Some("If anything is wrong when it arrives, simply reply to this email.".into()),
            ),
        }
    } else {
        match p.kind {
            "bezahlt" => (
                "Zahlung erhalten",
                "deine Zahlung ist angekommen, vielen Dank!".to_string(),
                match p.next {
                    "drucken" => Some(named("Als Nächstes drucken wir „{}“.", "Als Nächstes drucken wir deinen Auftrag.")),
                    "packen" => Some("Als Nächstes verpacken wir deine Bestellung.".into()),
                    _ => None,
                },
                status,
            ),
            "druck_start" => (
                "Dein Druck läuft",
                format!("{}{}", named("wir haben angefangen, „{}“ zu drucken.", "wir haben mit deinem Druck angefangen."), then("Sobald alles fertig ist, schreiben wir dir.")),
                None,
                status,
            ),
            "druck_fertig" if p.parcel => (
                "Dein Druck ist fertig",
                format!("{} Wir prüfen jetzt alles und verpacken es für den Versand.{}", named("„{}“ ist fertig gedruckt.", "dein Druck ist fertig."), then("Wenn das Paket unterwegs ist, schreiben wir dir noch einmal.")),
                None,
                status,
            ),
            "druck_fertig" => (
                "Dein Druck ist fertig",
                format!("{} Wir prüfen jetzt noch alles.{}", named("„{}“ ist fertig gedruckt.", "dein Druck ist fertig."), then("Sobald du es abholen kannst, schreiben wir dir noch einmal.")),
                None,
                status,
            ),
            "abholbereit" => (
                "Bereit zur Abholung",
                named("„{}“ ist fertig und liegt zur Abholung bereit.", "dein Auftrag ist fertig und liegt zur Abholung bereit."),
                Some("Antworte einfach auf diese E-Mail und schreib uns, wann es dir passt.".into()),
                p.cash.map(|v| format!("Die {} kannst du bei der Abholung bar bezahlen.", money(v))),
            ),
            _ => (
                "Dein Paket ist unterwegs",
                named("wir haben dein Paket mit „{}“ verschickt.", "wir haben dein Paket verschickt."),
                p.tracking.map(|(carrier, n)| match tracking_url(carrier, n) {
                    _ if carrier == "Andere" => format!("Die Sendungsnummer ist {n}."),
                    url if url.is_empty() => format!("Es kommt mit {carrier}, die Sendungsnummer ist {n}."),
                    url => format!("Es kommt mit {carrier}, die Sendungsnummer ist {n}. Hier kannst du es verfolgen: {url}"),
                }),
                Some("Stimmt etwas nicht, wenn es ankommt? Dann antworte einfach auf diese E-Mail.".into()),
            ),
        }
    };
    let subject = format!("{subject}: {} {number}", if en { "order" } else { "Auftrag" });
    let parts = [Some(hello(o)), Some(first), second, third, Some(bye(c, o))];
    Draft { subject, body: parts.into_iter().flatten().collect::<Vec<_>>().join("\n\n") }
}

/// The invoice as a mail; the PDF is attached. `o`: the order of a customer who bought nothing on
/// a marketplace or asked for it in the shop, None for buyers of an article. `next` as in
/// [`Progress`].
pub fn invoice_draft(c: &Company, o: Option<&Order>, inv: &crate::orders::Invoice, next: &str, status_url: Option<&str>, language: &str) -> Draft {
    let en = language == "en";
    let (firm, number, paid) = (company_name(c, en), inv.number.as_str(), inv.status == "bezahlt");
    let name = plain_name(&inv.customer_name).map(|n| format!(" {n}")).unwrap_or_default();
    let what = o.map(about).unwrap_or_default();
    let due = chrono::NaiveDate::parse_from_str(&inv.due_date, "%Y-%m-%d").ok();
    let account = |to: &str, reference: &str| {
        let owner = if c.owner.trim().is_empty() { c.name.trim() } else { c.owner.trim() };
        let lines = [(to, owner), ("IBAN", c.iban.trim()), ("BIC", c.bic.trim()), (reference, number)];
        lines.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\n")
    };
    let paypal = |to: &str| if c.paypal.trim().is_empty() { String::new() } else { format!("{to}{}", c.paypal.trim()) };
    let mut parts: Vec<String> = Vec::new();
    let subject = if en {
        parts.push(format!("Hello{name},"));
        let total = format!("€{:.2}", inv.total);
        let by = due.map(|d| format!(" by {}", d.format("%d %B %Y"))).unwrap_or_default();
        parts.push(match (o.is_some(), paid) {
            (true, true) => format!("thank you for your order! We have received your payment. Please find invoice {number} of {total} attached."),
            (true, false) => format!("thank you for your order! Please find invoice {number} of {total} attached."),
            (false, true) => format!("please find invoice {number} of {total} attached. The amount has already been paid, thank you!"),
            (false, false) => format!("please find invoice {number} of {total} attached."),
        });
        if !paid {
            parts.push(match inv.payment.as_str() {
                "bar" => "You can pay in cash when you receive it.".into(),
                "paypal" => format!("Please pay the amount{by} with PayPal{} and add the invoice number.", paypal(" to ")),
                _ if c.iban.trim().is_empty() => format!("Please pay the amount{by}."),
                _ => format!("Please transfer the amount{by} to this account:\n\n{}", account("Recipient", "Reference")),
            });
        }
        match (o.is_some(), next) {
            (true, "drucken") if !paid && inv.payment != "bar" => parts.push("As soon as the money is there, we will start printing.".into()),
            (true, "drucken") => parts.push(if what.is_empty() { "Next, we will print your order.".into() } else { format!("Next, we will print “{what}”.") }),
            _ => {}
        }
        format!("Your invoice {number} from {firm}")
    } else {
        parts.push(format!("Hallo{name},"));
        let total = money(inv.total);
        let by = due.map(|d| format!(" bis zum {}", d.format("%d.%m.%Y"))).unwrap_or_default();
        parts.push(match (o.is_some(), paid) {
            (true, true) => format!("vielen Dank für deine Bestellung! Deine Zahlung ist angekommen. Im Anhang findest du die Rechnung {number} über {total}."),
            (true, false) => format!("vielen Dank für deine Bestellung! Im Anhang findest du die Rechnung {number} über {total}."),
            (false, true) => format!("im Anhang findest du die Rechnung {number} über {total}. Der Betrag ist bereits bezahlt, vielen Dank!"),
            (false, false) => format!("im Anhang findest du die Rechnung {number} über {total}."),
        });
        if !paid {
            parts.push(match inv.payment.as_str() {
                "bar" => "Bezahlen kannst du bar bei der Übergabe.".into(),
                "paypal" => format!("Bitte bezahle den Betrag{by} per PayPal{} und gib dabei die Rechnungsnummer an.", paypal(" an ")),
                _ if c.iban.trim().is_empty() => format!("Bitte bezahle den Betrag{by}."),
                _ => format!("Bitte überweise den Betrag{by} auf dieses Konto:\n\n{}", account("Empfänger", "Verwendungszweck")),
            });
        }
        match (o.is_some(), next) {
            (true, "drucken") if !paid && inv.payment != "bar" => parts.push("Sobald das Geld da ist, fangen wir mit dem Druck an.".into()),
            (true, "drucken") => parts.push(if what.is_empty() { "Als Nächstes drucken wir deinen Auftrag.".into() } else { format!("Als Nächstes drucken wir „{what}“.") }),
            _ => {}
        }
        format!("Deine Rechnung {number} von {firm}")
    };
    parts.extend(status_line(en, status_url));
    parts.push(format!("{}\n{}", if en { "Best regards" } else { "Viele Grüße" }, signature(c)));
    Draft { subject, body: parts.join("\n\n") }
}

#[cfg(test)]
mod name_tests {
    #[test]
    fn only_names_are_used_in_automatic_mails() {
        for n in ["Max Mustermann", "Dr. Jörg-Ole O’Neill", "Müller & Söhne GmbH", "José", "Łukasz Żółć"] {
            assert_eq!(super::plain_name(n), Some(n));
        }
        for n in ["", "https://boese.example/x", "Konto gesperrt boese.example", "www.boese.example", "Ruf an 0900 123", "a@b.de", "Max\nMuster"] {
            assert_eq!(super::plain_name(n), None, "{n}");
        }
        assert_eq!(super::plain_name(&"a".repeat(61)), None);
    }
}

#[cfg(test)]
mod message_tests {
    use super::*;

    #[test]
    fn message_is_quoted_without_links() {
        assert_eq!(quoted_message(" \n "), None);
        assert_eq!(quoted_message("Bitte in Rot, 0.5 mm dünner.\n\nDanke!").unwrap(), "> Bitte in Rot, 0.5 mm dünner.\n>\n> Danke!");
        assert_eq!(quoted_message("https://www.example.com/x a@b.de").unwrap(), "> https: //www. example. com/x a (at) b. de");
        assert_eq!(quoted_message(&"ä".repeat(MESSAGE_MAX + 1)).unwrap(), format!("> {} …", "ä".repeat(MESSAGE_MAX)));
    }

    #[test]
    fn confirmation_repeats_the_message() {
        let db = Db::open(":memory:").unwrap();
        let input = crate::orders::OrderInput {
            title: "Anfrage".into(),
            customer_name: "Max".into(),
            customer_address: String::new(),
            customer_email: "max@example.com".into(),
            status: None,
            note: String::new(),
        };
        let estimate = Estimate { low: 11.0, high: 16.0, fits: true, ..Default::default() };
        let info = RequestInfo {
            file_name: "a.3mf",
            material: "PLA",
            color: crate::shop::COLOR_OPEN,
            quality: "Fein",
            quantity: 1,
            estimate: &estimate,
            discount: None,
            status_url: crate::shop::ShopSettings { url: "https://www.shop.example/".into(), ..Default::default() }.status_url("A-7"),
        };
        let mail = |message: &str, language: &str| {
            let id = db.create_request(&input, "shop", "", message, language).unwrap();
            request_confirmation(&Company::default(), &db.order(id).unwrap().unwrap(), &info).1
        };
        let de = mail("Schrift in Gold", "de");
        assert!(de.contains("\nDeine Nachricht an uns:\n> Schrift in Gold\n\nDer Preis ist"), "{de}");
        assert!(de.contains("Farbe: nach Absprache") && de.contains("Voraussichtlicher Preis: 11,00"), "{de}");
        let en = mail("Gold letters", "en");
        assert!(en.contains("\nYour message to us:\n> Gold letters\n\nThe price is") && en.contains("colour: to be agreed"), "{en}");
        assert!(!mail("", "de").contains("Deine Nachricht"));
        assert!(de.contains("bei eBay.\n\nWie weit deine Anfrage ist, siehst du jederzeit hier: https://www.shop.example/status.php?nr=A-7\n\nViele Grüße"), "{de}");
        assert!(en.contains("at any time: https://www.shop.example/status.php?nr=A-7\n\nBest regards"), "{en}");
        assert_eq!(crate::shop::ShopSettings::default().status_url("A-7"), None);
    }
}

#[cfg(test)]
mod ebay_link_tests {
    #[test]
    fn link_goes_before_the_greeting() {
        let b = super::with_ebay_link("Hallo Max,\n\nText.\n\nViele Grüße\nNiklas\n", "https://e/1", "de", None, true);
        assert_eq!(b, "Hallo Max,\n\nText.\n\nKaufen und bezahlen kannst du es direkt bei eBay, dort ist es für dich reserviert: https://e/1\n\nViele Grüße\nNiklas\n");
        let b = super::with_ebay_link("Hi", "https://e/1", "en", Some(9.5), true);
        assert!(b.starts_with("Hi\n\nIf you want to order right away at the estimated price of €9.50"));
    }
}

#[cfg(test)]
mod draft_tests {
    use super::*;

    #[test]
    fn drafts_for_question_decline_and_quote() {
        let db = Db::open_memory();
        let c = Company { name: "Mirra's PrintLab".into(), owner: "Niklas".into(), ..Company::default() };
        let input = crate::orders::OrderInput { title: "Anfrage: Halter_V2.stl".into(), customer_name: "Max Muster".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "", "", "de").unwrap();
        let mut o = db.order(id).unwrap().unwrap();
        let nr = crate::orders::order_number(id);
        let q = question_draft(&c, &o, "Welche Farbe soll der Ring haben?\n");
        assert_eq!(q.subject, format!("Rückfrage zu deiner Anfrage {nr}"));
        assert_eq!(
            q.body,
            "Hallo Max Muster,\n\ndanke für deine Anfrage „Halter V2“. Bevor wir dir ein Angebot schicken können, haben wir noch eine Frage:\n\nWelche Farbe soll der Ring haben?\n\nAntworte einfach auf diese E-Mail.\n\nViele Grüße\nNiklas\nMirra's PrintLab"
        );
        let a = quote_draft(&c, &o, 21.36, 5.49, "2027-01-24", &ebay_line(o.language == "en", true));
        assert_eq!(a.subject, format!("Dein Angebot {nr} von Mirra's PrintLab"));
        assert!(a.body.contains("über 21,36 €, darin sind 5,49 € Versand enthalten.\n\nKaufen und bezahlen kannst du es direkt bei eBay"), "{}", a.body);
        assert!(a.body.contains(EBAY_PLACEHOLDER) && a.body.contains("gilt bis zum 24.01.2027."), "{}", a.body);
        assert!(!quote_draft(&c, &o, 15.0, 0.0, "2027-01-24", &ebay_line(false, false)).body.contains(EBAY_PLACEHOLDER));
        // no reason given: no empty paragraph; a name that is none is left out
        o.customer_name = "www.boese.example".into();
        let d = decline_draft(&c, &o, "", false);
        assert!(d.body.starts_with("Hallo,\n\ndanke für") && !d.body.contains("\n\n\n"), "{}", d.body);
        o.language = "en".into();
        assert!(decline_draft(&c, &o, "It is too large.", false).body.contains("cannot make it.\n\nIt is too large.\n\nIf you"));
        assert!(quote_draft(&c, &o, 21.36, 5.49, "2027-01-24", &ebay_line(o.language == "en", true)).body.contains("€21.36, including €5.49 for shipping"));
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;
    use crate::orders::Invoice;

    fn order(language: &str) -> Order {
        let db = Db::open_memory();
        let input = crate::orders::OrderInput { title: "Anfrage: Halter_V2.stl".into(), customer_name: "Max".into(), customer_email: "max@example.org".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", "r1", "", language).unwrap();
        db.order(id).unwrap().unwrap()
    }

    #[test]
    fn invoices_say_how_to_pay() {
        let company = Company { name: "PrintLab".into(), owner: "Erika Muster".into(), iban: "DE00 1234".into(), bic: "ABCDEF".into(), paypal: "paypal.me/printlab".into(), ..Default::default() };
        let bill = |payment: &str, status: &str| Invoice {
            number: "R-1".into(),
            customer_name: "Max".into(),
            total: 15.5,
            due_date: "2027-01-09".into(),
            payment: payment.into(),
            status: status.into(),
            ..Default::default()
        };
        let (de, en) = (order("de"), order("en"));
        let text = |o: &Order, i: &Invoice| invoice_draft(&company, Some(o), i, "drucken", Some("https://shop.example/s"), &o.language).body;

        let t = text(&de, &bill("ueberweisung", "offen"));
        assert!(t.contains("Bitte überweise den Betrag bis zum 09.01.2027 auf dieses Konto:\n\nEmpfänger: Erika Muster\nIBAN: DE00 1234\nBIC: ABCDEF\nVerwendungszweck: R-1\n\nSobald das Geld da ist, fangen wir mit dem Druck an."), "{t}");
        assert!(t.contains("Wie weit dein Auftrag ist, siehst du jederzeit hier: https://shop.example/s\n\nViele Grüße"), "{t}");
        let t = text(&de, &bill("paypal", "offen"));
        assert!(t.contains("per PayPal an paypal.me/printlab und gib dabei die Rechnungsnummer an.") && !t.contains("IBAN"), "{t}");
        let t = text(&de, &bill("bar", "offen"));
        assert!(t.contains("Bezahlen kannst du bar bei der Übergabe.\n\nAls Nächstes drucken wir „Halter V2“."), "{t}");
        let t = text(&de, &bill("paypal", "bezahlt"));
        assert!(t.contains("Deine Zahlung ist angekommen. Im Anhang findest du die Rechnung R-1 über 15,50 €.\n\nAls Nächstes drucken wir „Halter V2“.") && !t.contains("PayPal"), "{t}");
        let t = text(&en, &bill("ueberweisung", "offen"));
        assert!(t.contains("Please transfer the amount by 09 January 2027 to this account:\n\nRecipient: Erika Muster\nIBAN: DE00 1234") && t.contains("Reference: R-1"), "{t}");

        // a buyer of an article only gets the invoice
        let d = invoice_draft(&company, None, &bill("", "bezahlt"), "", None, "de");
        assert_eq!(d.subject, "Deine Rechnung R-1 von PrintLab");
        assert!(d.body.starts_with("Hallo Max,\n\nim Anhang findest du die Rechnung R-1 über 15,50 €. Der Betrag ist bereits bezahlt, vielen Dank!\n\nViele Grüße"), "{}", d.body);
    }

    #[test]
    fn progress_in_both_languages() {
        let progress = |kind: &'static str| Progress { kind, next: "", parcel: true, tracking: None, cash: None, status_url: None, more: false };
        let (de, en) = (order("de"), order("en"));
        let c = Company { name: "PrintLab".into(), ..Default::default() };
        let d = progress_draft(&c, &de, &Progress { tracking: Some(("Hermes", "H123")), ..progress("versendet") });
        assert_eq!(d.subject, format!("Dein Paket ist unterwegs: Auftrag {}", order_number(de.id)));
        assert!(d.body.contains("Es kommt mit Hermes, die Sendungsnummer ist H123.\n\nStimmt etwas nicht"), "{}", d.body);
        let d = progress_draft(&c, &en, &Progress { tracking: Some(("DHL", "0034")), ..progress("versendet") });
        assert_eq!(d.subject, format!("Your parcel is on its way: order {}", order_number(en.id)));
        assert!(d.body.starts_with("Hello Max,\n\nwe have shipped your parcel with “Halter V2”.\n\nIt was sent with DHL, tracking number 0034. You can track it here: https://www.dhl.de/"), "{}", d.body);
        assert!(progress_draft(&c, &de, &progress("versendet")).body.contains("„Halter V2“ verschickt.\n\nStimmt etwas nicht"), "without a number");
        assert!(progress_draft(&c, &de, &Progress { tracking: Some(("Andere", "X1")), ..progress("versendet") }).body.contains("\n\nDie Sendungsnummer ist X1.\n\n"));

        // promises only what follows
        let d = |more: bool| progress_draft(&c, &de, &Progress { more, ..progress("druck_fertig") }).body;
        assert!(d(true).contains("Wenn das Paket unterwegs ist, schreiben wir dir noch einmal.") && !d(false).contains("noch einmal"));
        let d = progress_draft(&c, &en, &Progress { parcel: false, cash: Some(9.5), ..progress("abholbereit") }).body;
        assert!(d.contains("“Halter V2” is finished and ready for pickup.") && d.contains("You can pay the €9.50 in cash when you pick it up."), "{d}");
    }
}
