//! E-mail over SMTP: confirmation of shop requests, quotes and invoices as PDF.

use crate::db::Db;
use crate::invoice::money;
use crate::orders::{Company, Order};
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
    /// Tell the owner about new shop requests (with the 3D file attached).
    pub notify_owner: bool,
    /// Tell the owner about new eBay and Etsy orders.
    pub notify_orders: bool,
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
            notify_owner: true,
            notify_orders: true,
        }
    }
}

impl MailSettings {
    pub fn configured(&self) -> bool {
        !self.host.trim().is_empty() && !self.from_email.trim().is_empty()
    }

    pub fn owner_email_or_from(&self) -> String {
        if self.owner_email.trim().is_empty() { self.from_email.trim() } else { self.owner_email.trim() }.to_string()
    }
}

pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

pub struct Mail {
    pub to: String,
    pub subject: String,
    pub body: String,
    pub reply_to: Option<String>,
    pub attachments: Vec<Attachment>,
    /// Copy to the sender if bcc_self is set (mails to customers).
    pub to_customer: bool,
}

fn mailbox(name: &str, email: &str) -> Result<Mailbox, String> {
    let addr = email.trim().parse().map_err(|_| format!("Ungültige E-Mail-Adresse: {email}"))?;
    Ok(Mailbox::new((!name.trim().is_empty()).then(|| name.trim().to_string()), addr))
}

pub async fn send(s: &MailSettings, m: Mail) -> Result<(), String> {
    if !s.configured() {
        return Err("Kein E-Mail-Konto eingerichtet (Einstellungen → E-Mail)".into());
    }
    let from = mailbox(&s.from_name, &s.from_email)?;
    let mut b = Message::builder().from(from.clone()).to(mailbox("", &m.to)?).subject(m.subject);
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
    Ok(())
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
    created   TEXT NOT NULL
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
        let _ = self.c().execute(
            "INSERT INTO mail_log (order_id, kind, recipient, subject, error, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![order_id, kind, to, subject, error, crate::db::now()],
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
    db.log_mail(order_id, kind, &to, &subject, r.as_ref().err().map(String::as_str));
    if let Err(e) = &r {
        tracing::warn!("Mail an {to} ({kind}): {e}");
    }
    r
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
}

/// Adds the eBay link to a mail body, before the greeting at the end.
/// With a price (shop request at the guide price) the line says so.
pub fn with_ebay_link(body: &str, url: &str, language: &str, price: Option<f64>) -> String {
    let text = match (language == "en", price) {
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
        body += &format!(
            "\nThe price is an automatic estimate. We will check your model and send you a binding quote. You can then buy and pay on eBay.\n\nBest regards\n{}\n",
            signature(c)
        );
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
    body += &format!(
        "\nDer Preis ist eine automatische Schätzung. Wir prüfen dein Modell und schicken dir ein verbindliches Angebot. Kaufen und bezahlen kannst du dann bei eBay.\n\nViele Grüße\n{}\n",
        signature(c)
    );
    (subject, body)
}

/// Notification to the owner about a new request.
pub fn request_notification(o: &Order, r: &RequestInfo) -> (String, String) {
    let e = r.estimate;
    let subject = format!("Neue Anfrage {}: {} ({})", crate::orders::order_number(o.id), r.file_name, o.customer_name);
    let body = format!(
        "Neue Anfrage aus dem Shop\n\nAuftrag: {}\nKunde: {} <{}>\n{}\n\nDatei: {}\nMaterial: {}, Farbe: {}, Qualität: {}, Stückzahl: {}\nSchätzung: {} g, {} h pro Stück, Richtpreis {} ({} – {}){}{}{}\n\nNachricht:\n{}\n\nIn Layra unter Aufträge › {} prüfen, slicen, Preis anpassen und das Angebot schicken.\n",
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
        crate::orders::order_number(o.id)
    );
    (subject, body)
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
    }
}

#[cfg(test)]
mod ebay_link_tests {
    #[test]
    fn link_goes_before_the_greeting() {
        let b = super::with_ebay_link("Hallo Max,\n\nText.\n\nViele Grüße\nNiklas\n", "https://e/1", "de", None);
        assert_eq!(b, "Hallo Max,\n\nText.\n\nKaufen und bezahlen kannst du es direkt bei eBay, dort ist es für dich reserviert: https://e/1\n\nViele Grüße\nNiklas\n");
        let b = super::with_ebay_link("Hi", "https://e/1", "en", Some(9.5));
        assert!(b.starts_with("Hi\n\nIf you want to order right away at the estimated price of €9.50"));
    }
}
