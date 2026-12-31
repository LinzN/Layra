//! The letter in the parcel: thanks for buying, what the parts are made of, what to look out for,
//! a request for a review and whom to ask. The AI writes the text, or Layra takes its own. Name,
//! address and message of the customer never go to the AI: salutation, contact and signature are
//! added here.

use crate::ai;
use crate::db::{Db, DbResult};
use crate::orders::{order_number, Company, Order};
use crate::sql::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Columns of other tables (table, column, definition). "" = no letter in the parcel.
pub const MIGRATIONS: &[(&str, &str, &str)] = &[("orders", "letter", "TEXT NOT NULL DEFAULT ''")];

/// The buyer's purchases on eBay, each with a button to leave feedback.
const EBAY_PURCHASES: &str = "https://www.ebay.de/mye/myebay/purchase";

/// Longest text that is saved, about two pages.
const MAX_CHARS: usize = 6000;

pub const DEFAULT_PROMPT: &str = "Du schreibst den Text für einen kurzen Infobrief, der gedruckt im Paket liegt. Absender ist {firma}, ein Kleinunternehmen, das Teile im 3D-Druck selbst herstellt.

Ton: freundlich, persönlich und sachlich, der Kunde wird mit du angesprochen, der Absender schreibt von sich als wir. Einfache, kurze Sätze, keine Werbung.

Aufbau:
- Zuerst ein bis zwei Sätze Dank für den Kauf.
- Abschnitt „Material“: woraus die Teile sind und was dieses Material ausmacht, zwei bis drei Sätze.
- Abschnitt „Darauf solltest du achten“: drei bis fünf kurze Listenpunkte zu Hitze, Reinigung, Belastung und was sonst zum Material und zum Artikel passt. Feine Schichtlinien sind beim 3D-Druck normal.
- Abschnitt „Deine Bewertung hilft uns“: Wir sind ein Kleinunternehmen, darum bedeutet uns jede Bewertung viel, und wir würden uns über eine Bewertung sehr freuen. Nenne, wo er uns bewerten kann.

Regeln:
- Höchstens 170 Wörter.
- Nimm nur die Angaben zum Material, die du bekommst, und erfinde keine Temperaturen, Maße oder Eigenschaften.
- Bitte um eine ehrliche Bewertung, nicht um eine gute, und versprich nichts dafür.
- Keine Preise, keine Rabatte, keine Hinweise auf andere Shops, keine Garantieversprechen.
- Keine Gedankenstriche (– oder —), keine Emojis, keine Floskeln.";

/// Fixed part after the editable prompt.
const FORMAT: &str = "Antwortformat (immer einhalten):
- text: reiner Text. Eine Zeile „## Überschrift“ ist eine Zwischenüberschrift, Zeilen mit „- “ am Anfang sind Listenpunkte, eine Leerzeile beginnt einen neuen Absatz.
- Keine Anrede, keine Grußformel, keine Unterschrift und keine Kontaktdaten, das alles setzt Layra selbst dazu. Davor steht „Hallo …,“, darum beginnt der erste Satz auf Deutsch mit einem kleinen Buchstaben.";

/// What a customer should know about a material, in German and English. The temperatures are
/// rounded down from where the material gets soft.
struct Care {
    /// How the material's name starts.
    names: &'static [&'static str],
    about: [&'static str; 2],
    care: [&'static [&'static str]; 2],
}

const CARE: &[Care] = &[
    Care {
        names: &["PLA"],
        about: [
            "PLA ist ein Kunststoff aus nachwachsenden Rohstoffen wie Maisstärke. Er ist formstabil und hart, gibt aber wenig nach.",
            "PLA is a plastic made from renewable resources such as corn starch. It is stiff and keeps its shape, but it does not flex much.",
        ],
        care: [
            &["Ab etwa 50 °C wird PLA weich. Lass die Teile nicht im heißen Auto, auf der Heizung oder in der prallen Sonne liegen.", "Nicht stark biegen oder fallen lassen, PLA bricht eher, als dass es nachgibt."],
            &["PLA gets soft from about 50 °C. Do not leave the parts in a hot car, on a radiator or in blazing sun.", "Do not bend or drop the parts, PLA breaks rather than gives."],
        ],
    },
    Care {
        names: &["PETG", "PET", "PCTG"],
        about: [
            "PETG ist zäh, gibt etwas nach und verträgt Feuchtigkeit gut.",
            "PETG is tough, flexes a little and copes well with moisture.",
        ],
        care: [
            &["PETG hält Wärme bis etwa 65 °C aus. Von Heizkörper, Herd und heißem Wasser fernhalten.", "Die Oberfläche kann verkratzen, darum keine Scheuermittel nehmen."],
            &["PETG withstands heat up to about 65 °C. Keep it away from radiators, stoves and hot water.", "The surface can scratch, so do not use scouring agents."],
        ],
    },
    Care {
        names: &["ASA"],
        about: [
            "ASA ist fest und verträgt Sonne und Wetter, es ist darum auch für draußen geeignet.",
            "ASA is strong and withstands sun and weather, so it can be used outdoors.",
        ],
        care: [
            &["ASA hält Wärme bis etwa 85 °C aus.", "Nicht mit Aceton oder Nagellackentferner reinigen, das löst das Material an."],
            &["ASA withstands heat up to about 85 °C.", "Do not clean it with acetone or nail polish remover, they dissolve the material."],
        ],
    },
    Care {
        names: &["ABS"],
        about: ["ABS ist fest, schlagzäh und verträgt Wärme gut.", "ABS is strong, resists impacts and copes well with heat."],
        care: [
            &["ABS hält Wärme bis etwa 85 °C aus.", "In dauerhafter Sonne vergilbt ABS und wird spröde, es ist darum eher für drinnen gedacht.", "Nicht mit Aceton oder Nagellackentferner reinigen, das löst das Material an."],
            &["ABS withstands heat up to about 85 °C.", "In permanent sun ABS turns yellow and brittle, so it is meant for indoor use.", "Do not clean it with acetone or nail polish remover, they dissolve the material."],
        ],
    },
    Care {
        names: &["TPU", "TPE"],
        about: [
            "TPU ist ein biegsamer Kunststoff, ähnlich wie Gummi. Er federt zurück und nutzt sich wenig ab.",
            "TPU is a flexible plastic, similar to rubber. It springs back and wears little.",
        ],
        care: [
            &["Nicht dauerhaft Hitze über 60 °C aussetzen.", "Spitze und scharfe Kanten können TPU einschneiden."],
            &["Do not expose it to more than 60 °C for long.", "Sharp edges can cut into TPU."],
        ],
    },
    Care {
        names: &["PA", "PA6", "PA12", "PAHT", "NYLON"],
        about: ["Nylon (PA) ist sehr zäh und hält viel Belastung aus.", "Nylon (PA) is very tough and takes a lot of load."],
        care: [
            &["Nylon nimmt Feuchtigkeit aus der Luft auf und wird dabei etwas weicher. Halte es möglichst trocken."],
            &["Nylon takes up moisture from the air and gets a little softer. Keep it dry if you can."],
        ],
    },
    Care {
        names: &["PC"],
        about: ["PC (Polycarbonat) ist sehr fest und verträgt viel Wärme.", "PC (polycarbonate) is very strong and withstands a lot of heat."],
        care: [
            &["Nur mit milder Seife reinigen. Lösungsmittel und scharfe Reiniger können Risse verursachen."],
            &["Clean it with mild soap only. Solvents and harsh cleaners can cause cracks."],
        ],
    },
];

/// Applies to every part.
const GENERAL: [&[&str]; 2] = [
    &[
        "Mit einem weichen Tuch, lauwarmem Wasser und etwas milder Seife reinigen. Die Teile gehören nicht in die Spülmaschine.",
        "Feine Schichtlinien und kleine Abweichungen in der Oberfläche sind beim 3D-Druck normal.",
        "Die Teile sind nicht für den direkten Kontakt mit Lebensmitteln gedacht. Kleine Teile von Kleinkindern fernhalten.",
    ],
    &[
        "Clean the parts with a soft cloth, lukewarm water and a little mild soap. They are not dishwasher safe.",
        "Fine layer lines and small variations of the surface are normal for 3D printing.",
        "The parts are not meant for direct contact with food. Keep small parts away from small children.",
    ],
];

impl Care {
    fn of(material: &str) -> Option<&'static Care> {
        let m = material.to_uppercase();
        let base = m.split(|c: char| !c.is_ascii_alphanumeric()).find(|w| !w.is_empty())?;
        CARE.iter().find(|c| c.names.contains(&base))
    }
}

/// Materials named in a text, whole words only ("PLA", "PETG-CF", "PLA+").
fn named_in(text: &str) -> Vec<&'static Care> {
    // "PC" and "PA" are other things in the name of an article ("PC-Halter")
    let words = text.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2);
    words.filter_map(Care::of).collect()
}

/// The text without the customer's name, which may be part of a file name.
fn without_name(text: &str, customer: &str) -> String {
    let names: Vec<String> = customer.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() > 2).map(str::to_lowercase).collect();
    let words = text.split_inclusive(|c: char| !c.is_alphanumeric());
    let kept = words.filter(|w| !names.contains(&w.trim_end_matches(|c: char| !c.is_alphanumeric()).to_lowercase()));
    kept.collect::<String>().trim_matches(|c: char| c.is_whitespace() || "_-,".contains(c)).to_string()
}

/// What the letter is about.
#[derive(Default)]
struct Facts {
    english: bool,
    /// "2 × Halter"
    goods: Vec<String>,
    materials: Vec<&'static Care>,
    /// "eBay", "Etsy" or empty.
    market: &'static str,
    /// Name of the company, to be found on Google.
    company: String,
    /// The letter has a QR code for the review on Google.
    code: bool,
}

impl Facts {
    /// Where customers can review: the marketplace they bought on, or Google.
    fn review_at(&self) -> String {
        match (self.market, self.english) {
            ("", false) => "bei Google".into(),
            ("", true) => "on Google".into(),
            (m, false) => format!("bei {m} oder bei Google"),
            (m, true) => format!("on {m} or on Google"),
        }
    }

    /// What the QR codes lead to and how to find the company on Google, as far as it is known.
    fn ways(&self) -> String {
        let ebay = self.market == "eBay";
        let codes = match (ebay, self.code, self.english) {
            (true, true, false) => "Die QR-Codes unten führen zu deinen Käufen bei eBay und zur Bewertung bei Google.",
            (true, true, true) => "The QR codes below take you to your purchases on eBay and to the review on Google.",
            (true, false, false) => "Der QR-Code unten führt zu deinen Käufen bei eBay.",
            (true, false, true) => "The QR code below takes you to your purchases on eBay.",
            (false, true, false) => "Der QR-Code unten führt direkt zur Bewertung bei Google.",
            (false, true, true) => "The QR code below takes you straight to the review on Google.",
            (false, false, _) => "",
        };
        let name = match (self.code || self.company.is_empty(), self.english) {
            (true, _) => String::new(),
            (_, false) => format!("Bei Google findest du uns unter „{}“.", self.company),
            (_, true) => format!("On Google you find us as “{}”.", self.company),
        };
        format!("{codes} {name}").trim().to_string()
    }
}

fn facts(db: &Db, o: &Order) -> DbResult<Facts> {
    let calcs = db.order_calcs(o.id)?;
    let items = db.items(o.id)?;
    let goods: Vec<_> = items.iter().filter(|i| !i.discount && i.unit_price >= 0.0 && !crate::discounts::is_shipping(&i.description)).collect();
    if goods.is_empty() {
        return Err("Der Auftrag hat keine Ware".into());
    }
    let mut f = Facts { english: o.language == "en", ..Default::default() };
    let mut materials: Vec<&'static Care> = Vec::new();
    for i in &goods {
        let title = i.description.lines().next().unwrap_or("").trim();
        // the name of an article is the owner's, that of a request comes from the customer's file
        let title = if i.product_id.is_some() { title.to_string() } else { without_name(title, &o.customer_name) };
        f.goods.push(format!("{} × {}", crate::mail::number(i.quantity, if i.quantity.fract() == 0.0 { 0 } else { 2 }), title));
        let article = i.product_id.map(|p| db.ware_calc((p, i.variant_id))).transpose()?.flatten();
        let calc = calcs.iter().find(|(id, _)| *id == i.id).map(|(_, c)| c).or(article.as_ref());
        let known: Vec<&'static Care> = calc
            .map(|c| c.filaments.iter().filter_map(|f| Care::of(&f.material).or_else(|| Care::of(&f.label))).chain(Care::of(&c.material)).collect())
            .unwrap_or_default();
        materials.extend(if known.is_empty() { named_in(&i.description) } else { known });
    }
    // what the prints really took, if there is no doubt which part they were for
    let printed: Vec<&'static Care> = db.printed_materials(o.id)?.iter().filter_map(|m| Care::of(m)).collect();
    if !printed.is_empty() && (goods.len() == 1 || materials.is_empty()) {
        materials = printed;
    }
    for c in materials {
        if !f.materials.iter().any(|k| std::ptr::eq(*k, c)) {
            f.materials.push(c);
        }
    }
    let c = db.company();
    f.company = c.name.trim().to_string();
    f.code = !c.google_review.trim().is_empty();
    f.market = if db.ebay_order_for(o.id).is_some() {
        "eBay"
    } else if db.etsy_order_for(o.id).is_some() {
        "Etsy"
    } else {
        ""
    };
    Ok(f)
}

/// Layra's own text, without the AI.
fn standard(f: &Facts) -> String {
    let l = f.english as usize;
    let list = |lines: &mut dyn Iterator<Item = &'static str>| lines.map(|c| format!("- {c}")).collect::<Vec<_>>().join("\n");
    let mut out = vec![["vielen Dank für deinen Kauf! Wir haben deine Bestellung selbst gedruckt, geprüft und eingepackt und wünschen dir viel Freude damit.", "Thank you for your purchase! We printed, checked and packed your order ourselves and hope you enjoy it."][l].to_string()];
    if !f.materials.is_empty() {
        out.push("## Material".into());
        let names = f.materials.iter().map(|m| m.names[0]).collect::<Vec<_>>().join([" und ", " and "][l]);
        out.push(format!("{} {names}.", ["Deine Teile sind aus", "Your parts are made of"][l]));
        out.extend(f.materials.iter().map(|m| m.about[l].to_string()));
    }
    out.push(["## Darauf solltest du achten", "## Please note"][l].into());
    out.push(list(&mut f.materials.iter().flat_map(|m| m.care[l].iter()).chain(GENERAL[l]).copied()));
    out.push(["## Deine Bewertung hilft uns", "## Your review helps us"][l].into());
    let at = f.review_at();
    let review = if f.english {
        format!("We are a small business, so every review means a lot to us. We would be happy if you took a moment to leave an honest one {at}. {}", f.ways())
    } else {
        format!("Wir sind ein Kleinunternehmen, darum bedeutet uns jede Bewertung viel. Wir würden uns über eine ehrliche Bewertung {at} sehr freuen. {}", f.ways())
    };
    out.push(review.trim_end().to_string());
    out.join("\n\n")
}

/// Whom to ask, exactly as in the settings.
fn contact(f: &Facts, c: &Company, o: &Order) -> String {
    let (mail, phone) = (c.email.trim(), c.phone.trim());
    let mut ways = Vec::new();
    if f.english {
        if !f.market.is_empty() {
            ways.push(format!("a message on {}", f.market));
        }
        if !mail.is_empty() {
            ways.push(format!("an e-mail to {mail}"));
        }
        if !phone.is_empty() {
            ways.push(format!("a call to {phone}"));
        }
    } else {
        if !f.market.is_empty() {
            ways.push(format!("eine Nachricht bei {}", f.market));
        }
        if !mail.is_empty() {
            ways.push(format!("eine E-Mail an {mail}"));
        }
        if !phone.is_empty() {
            ways.push(format!("einen Anruf unter {phone}"));
        }
    }
    let ways = match ways.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} {} {last}", rest.join(", "), if f.english { "or" } else { "oder" }),
        None => String::new(),
    };
    let number = order_number(o.id);
    match (f.english, ways.is_empty()) {
        (false, true) => format!("## Fragen oder Probleme?\n\nStimmt etwas nicht oder hast du eine Frage, melde dich bei uns, wir kümmern uns darum. Deine Auftragsnummer ist {number}."),
        (false, false) => format!("## Fragen oder Probleme?\n\nStimmt etwas nicht oder hast du eine Frage, melde dich einfach bei uns, wir kümmern uns darum. Am besten erreichst du uns über {ways}. Deine Auftragsnummer ist {number}."),
        (true, true) => format!("## Questions or problems?\n\nIf something is wrong or you have a question, get in touch and we will take care of it. Your order number is {number}."),
        (true, false) => format!("## Questions or problems?\n\nIf something is wrong or you have a question, get in touch and we will take care of it. The best way is {ways}. Your order number is {number}."),
    }
}

/// What the AI gets to know. Nothing about the customer.
fn user_text(f: &Facts, hint: &str) -> String {
    let l = f.english as usize;
    let mut t = format!("Schreib den Infobrief zu dieser Bestellung.\n\nIm Paket:\n{}\n\n", f.goods.iter().map(|g| format!("- {g}")).collect::<Vec<_>>().join("\n"));
    if f.materials.is_empty() {
        t += "Das Material ist nicht bekannt. Lass den Abschnitt dazu weg und nenne keins.\n\n";
    }
    for m in &f.materials {
        t += &format!("Material {}:\n- {}\n{}\n\n", m.names[0], m.about[l], m.care[l].iter().map(|c| format!("- {c}")).collect::<Vec<_>>().join("\n"));
    }
    t += &format!("Für alle Teile gilt:\n{}\n\n", GENERAL[l].iter().map(|c| format!("- {c}")).collect::<Vec<_>>().join("\n"));
    t += &format!("Bitte den Kunden um eine Bewertung {}. {}\n", f.review_at(), f.ways());
    if f.english {
        t += "Schreib den ganzen Text auf Englisch, auch die Überschriften.\n";
    }
    if !hint.trim().is_empty() {
        t += &format!("\nZusätzliche Wünsche für diesen Text:\n{}\n", hint.trim());
    }
    t
}

/// The letter of an order as the dialog shows it.
#[derive(Serialize)]
pub struct View {
    /// Saved text, empty if there is no letter yet.
    pub text: String,
    /// Layra's own text.
    pub standard: String,
    /// Added when printing.
    pub greeting: String,
    pub closing: String,
    pub ai_ready: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Input {
    pub text: String,
    /// Wishes for the AI.
    pub hint: String,
}

/// A letter ready to be printed.
pub struct Letter {
    pub title: &'static str,
    pub number: String,
    pub greeting: String,
    pub text: String,
    pub closing: String,
    /// QR codes that lead to a review, with what is written below.
    pub codes: Vec<(qrcodegen::QrCode, &'static str)>,
}

impl Db {
    pub fn letter_text(&self, order_id: i64) -> DbResult<String> {
        self.c().query_row("SELECT letter FROM orders WHERE id = ?1", params![order_id], |r| r.get(0)).map_err(err)
    }

    /// An empty text takes the letter out of the parcel.
    pub fn save_letter(&self, order_id: i64, text: &str) -> DbResult<()> {
        let text = text.replace("\r\n", "\n");
        let text = text.trim();
        if text.chars().count() > MAX_CHARS {
            return Err(format!("Der Text ist zu lang, höchstens {MAX_CHARS} Zeichen"));
        }
        let n = self.c().execute("UPDATE orders SET letter = ?2 WHERE id = ?1", params![order_id, text]).map_err(err)?;
        if n == 0 { Err("Auftrag nicht gefunden".into()) } else { Ok(()) }
    }

    /// Materials of the spools that the finished prints of an order took, the most used first.
    fn printed_materials(&self, order_id: i64) -> DbResult<Vec<String>> {
        let rows = self
            .c()
            .query_all(
                "SELECT s.material FROM job_usage u JOIN spools s ON s.id = u.spool_id JOIN jobs j ON j.id = u.job_id
                 WHERE j.status = 'finished' AND u.grams > 0
                   AND (j.id IN (SELECT job_id FROM order_jobs WHERE order_id = ?1)
                     OR j.id IN (SELECT job_id FROM order_items WHERE order_id = ?1 AND job_id IS NOT NULL))
                 GROUP BY s.material ORDER BY SUM(u.grams) DESC, s.material",
                params![order_id],
            )
            .map_err(err)?;
        rows.iter().map(|r| r.get(0)).collect::<crate::sql::Result<_>>().map_err(err)
    }
}

fn order(db: &Db, id: i64) -> DbResult<Order> {
    db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())
}

pub fn view(db: &Db, order_id: i64) -> DbResult<View> {
    let (o, c) = (order(db, order_id)?, db.company());
    let f = facts(db, &o)?;
    Ok(View {
        text: db.letter_text(order_id)?,
        standard: format!("{}\n\n{}", standard(&f), contact(&f, &c, &o)),
        greeting: crate::mail::hello(&o),
        closing: crate::mail::bye(&c, &o),
        ai_ready: db.ai_settings().ready(),
    })
}

/// The letter that goes into the parcel, None if there is no text.
pub fn for_print(db: &Db, order_id: i64) -> DbResult<Option<Letter>> {
    let text = db.letter_text(order_id)?;
    if text.is_empty() {
        return Ok(None);
    }
    let o = order(db, order_id)?;
    let c = db.company();
    let title = if o.language == "en" { "Good to know" } else { "Gut zu wissen" };
    // no code without a word about it, the owner may have taken that out
    let asks_at = |market: &str| text.lines().any(|l| l.contains(market) && ["bewert", "review"].iter().any(|w| l.to_lowercase().contains(w)));
    let mut codes = Vec::new();
    if db.ebay_order_for(o.id).is_some() && asks_at("eBay") {
        codes.push((EBAY_PURCHASES, ["Bewertung bei eBay", "Review on eBay"]));
    }
    if !c.google_review.trim().is_empty() && asks_at("Google") {
        codes.push((c.google_review.trim(), ["Bewertung bei Google", "Review on Google"]));
    }
    let en = (o.language == "en") as usize;
    let codes = codes.into_iter().filter_map(|(link, caption)| Some((crate::labels::link_code(link).ok()?, caption[en]))).collect();
    Ok(Some(Letter { title, number: order_number(o.id), greeting: crate::mail::hello(&o), text, closing: crate::mail::bye(&c, &o), codes }))
}

/// Has the AI write the text. It is not saved yet.
pub async fn generate(db: &Db, order_id: i64, hint: &str) -> DbResult<String> {
    let s = db.ai_settings();
    s.check()?;
    let (o, c) = (order(db, order_id)?, db.company());
    let f = facts(db, &o)?;
    let company = if c.name.trim().is_empty() { "ein kleiner 3D-Druck-Betrieb" } else { c.name.trim() };
    let system = format!("{}\n\n{FORMAT}", s.letter_prompt().replace("{firma}", company));
    let schema = json!({ "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"], "additionalProperties": false });
    let v = ai::json_answer(&ai::ask(&s, &system, &user_text(&f, hint), &[], schema).await?)?;
    let text = v.get("text").and_then(Value::as_str).unwrap_or("").replace(" – ", ", ").replace(" — ", ", ").replace(['–', '—'], "-");
    if text.trim().is_empty() {
        return Err("Die KI hat keinen Text geliefert, bitte noch einmal versuchen".into());
    }
    tracing::info!("Infobrief für {} erstellt ({})", order_number(o.id), s.model());
    Ok(format!("{}\n\n{}", text.trim(), contact(&f, &c, &o)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_calc::{Filament, ItemCalc};
    use crate::orders::{ItemInput, OrderInput, ProductInput};

    fn keys(f: &Facts) -> Vec<&str> {
        f.materials.iter().map(|m| m.names[0]).collect()
    }

    fn request(db: &Db, description: &str, language: &str) -> i64 {
        let input = OrderInput { title: "Halter".into(), customer_name: "Max Muster".into(), customer_address: "Geheimweg 1".into(), customer_email: "max@example.org".into(), ..Default::default() };
        let id = db.create_request(&input, "shop", language, "Bitte an Max liefern", language).unwrap();
        db.add_item(id, &ItemInput { description: description.into(), quantity: Some(2.0), unit_price: 5.0, ..Default::default() }).unwrap();
        id
    }

    #[test]
    fn knows_materials() {
        let of = |m: &str| Care::of(m).map(|c| c.names[0]);
        assert_eq!([of("PLA Silk"), of("pla+"), of("PETG-CF"), of("PA6-GF"), of("PC"), of("Holz"), of("")], [Some("PLA"), Some("PLA"), Some("PETG"), Some("PA"), Some("PC"), None, None]);
        assert!(named_in("Halter für PC\nWeiß").is_empty());
        assert_eq!(named_in("3D-Druck: Halter\nPETG, Schwarz").len(), 1);
        assert_eq!(without_name("3D-Druck: Halter_Muster_V2.stl", "Max Muster"), "3D-Druck: Halter_V2.stl");
        assert_eq!(without_name("Muster Schild", "Max Muster"), "Schild");
    }

    #[test]
    fn standard_text_fits_the_order() {
        let db = Db::open_memory();
        let id = request(&db, "3D-Druck: Halter\nPLA, Schwarz", "de");
        let o = db.order(id).unwrap().unwrap();
        let v = view(&db, id).unwrap();
        assert!(v.standard.starts_with("vielen Dank") && v.standard.contains("Deine Teile sind aus PLA.") && v.standard.contains("nachwachsenden") && v.standard.contains("jede Bewertung viel") && v.standard.contains(&order_number(id)), "{}", v.standard);
        assert_eq!((v.greeting.as_str(), v.text.as_str(), v.ai_ready), ("Hallo Max Muster,", "", false));
        // the slicer knows better than the text, an article brings its own material
        let item = db.items(id).unwrap()[0].id;
        db.set_item_calc(item, &ItemCalc { filaments: vec![Filament { label: "PETG Schwarz".into(), ..Default::default() }], ..Default::default() }).unwrap();
        assert_eq!(keys(&facts(&db, &o).unwrap()), ["PETG"]);
        let p = db.create_product(&ProductInput { name: "Dichtung".into(), description: "TPU".into(), price: 3.0, ..Default::default() }).unwrap();
        db.add_product_item(id, p, 1.0, None).unwrap();
        assert_eq!(keys(&facts(&db, &o).unwrap()), ["PETG", "TPU"]);
        // whom to ask
        let c = Company { email: "info@example.org".into(), phone: "0123".into(), ..Default::default() };
        let text = contact(&Facts { market: "eBay", ..Default::default() }, &c, &o);
        assert!(text.contains("über eine Nachricht bei eBay, eine E-Mail an info@example.org oder einen Anruf unter 0123."), "{text}");
        let en = view(&db, request(&db, "3D print: Holder\nASA", "en")).unwrap();
        assert!(en.standard.contains("ASA is strong") && !en.standard.contains("Bewertung") && en.greeting == "Hello Max Muster,", "{}", en.standard);
    }

    #[test]
    fn saved_letter_is_printed() {
        let db = Db::open_memory();
        let id = request(&db, "Halter\nPLA", "de");
        assert!(for_print(&db, id).unwrap().is_none());
        db.save_letter(id, " Text\r\nzwei \n").unwrap();
        let l = for_print(&db, id).unwrap().unwrap();
        assert_eq!((l.text.as_str(), l.greeting.as_str(), l.title), ("Text\nzwei", "Hallo Max Muster,", "Gut zu wissen"));
        assert!(db.save_letter(id, &"x".repeat(MAX_CHARS + 1)).is_err() && db.save_letter(1, "x").is_err());
        db.save_letter(id, "").unwrap();
        assert!(for_print(&db, id).unwrap().is_none());
    }

    #[test]
    fn asks_for_a_review_on_the_marketplace_or_google() {
        let ebay = Facts { market: "eBay", company: "Druckerei".into(), ..Default::default() };
        let t = standard(&ebay);
        assert!(t.contains("ehrliche Bewertung bei eBay oder bei Google sehr freuen. Der QR-Code unten führt zu deinen Käufen bei eBay. Bei Google findest du uns unter „Druckerei“."), "{t}");
        assert!(user_text(&ebay, "").contains("um eine Bewertung bei eBay oder bei Google."));
        let direct = Facts { code: true, english: true, ..Default::default() };
        assert!(standard(&direct).ends_with("an honest one on Google. The QR code below takes you straight to the review on Google."));

        let db = Db::open_memory();
        let id = request(&db, "Halter", "de");
        let mut c = db.company();
        c.google_review = "kein Link".into();
        assert!(db.save_company(&c).is_err());
        c.google_review = "https://g.page/r/abc/review".into();
        db.save_company(&c).unwrap();
        db.save_letter(id, "Eine Nachricht bei eBay.\n\nWir freuen uns über eine Bewertung bei Google.").unwrap();
        assert!(for_print(&db, id).unwrap().unwrap().codes.len() == 1);
        db.save_letter(id, "Danke!").unwrap();
        assert!(for_print(&db, id).unwrap().unwrap().codes.is_empty());
    }

    #[test]
    fn nothing_about_the_customer_goes_to_the_ai() {
        let db = Db::open_memory();
        let id = request(&db, "3D-Druck: Schild_Muster.stl\nPLA", "de");
        let t = user_text(&facts(&db, &db.order(id).unwrap().unwrap()).unwrap(), "kürzer");
        assert!(t.contains("2 × 3D-Druck: Schild_stl") && t.contains("Material PLA") && t.contains("kürzer"), "{t}");
        for secret in ["Max", "Muster", "Geheimweg", "example.org"] {
            assert!(!t.contains(secret), "{secret} in {t}");
        }
    }
}
