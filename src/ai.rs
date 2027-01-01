//! Text generation for articles with OpenAI or Anthropic Claude: eBay title, eBay description,
//! item specifics and the short details line. The key stays on the server; the browser only
//! learns whether one is stored. The editable pre-prompt sets tone and content, the output
//! format (JSON fields, "## " headings, "- " lists) is fixed so the answer can always be read.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::{Db, DbResult};
use crate::taxonomy::{self, Category, Specific};

pub const OFF: &str = "aus";
pub const OPENAI: &str = "openai";
pub const ANTHROPIC: &str = "anthropic";

pub const DEFAULT_OPENAI_MODEL: &str = "gpt-6.2-sol";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";
/// Backgrounds of article pictures, only OpenAI makes them.
pub const DEFAULT_IMAGE_MODEL: &str = "gpt-image-2.6-flare";
/// Reworks a finished picture, keeps shapes better than the one above.
pub const DEFAULT_EDIT_MODEL: &str = "gpt-image-2.6-sunburst";
const IMAGE_QUALITIES: [&str; 3] = ["low", "medium", "high"];

/// Pictures sent along with the article (each at most 4.5 MB, Anthropic allows 5 MB).
const MAX_IMAGES: usize = 4;
const MAX_IMAGE_BYTES: usize = 4_500_000;

pub const DEFAULT_PROMPT: &str = "Du schreibst Artikeltexte für eBay.de. Der Verkäufer ist {firma}, eine kleine Werkstatt, die ihre Artikel selbst im 3D-Druck (FDM) herstellt.

Ton: Schreib so, wie wir einem Kunden den Artikel in einer Nachricht erklären würden: freundlich, ruhig und konkret. Der Käufer wird mit du angesprochen, von uns schreiben wir als wir.
- Bilde ganze Sätze mit Verben und lass kurze und längere Sätze abwechseln. Der Text soll sich vorlesen lassen, ohne steif zu klingen.
- Sag, was man mit dem Artikel macht, statt ihn zu loben. Wörter wie hochwertig, praktisch, ideal, stilvoll oder vielseitig brauchst du nicht.
- Kein Amtsdeutsch: „Wir drucken den Halter aus PETG“ statt „Die Fertigung erfolgt aus PETG“, „Hält Kabel bis 6 mm“ statt „Geeignet zur Aufnahme von Kabeln bis 6 mm“.
- Sag alles nur einmal. Was in der Liste steht, muss nicht noch einmal im Text stehen. Ist wenig über den Artikel bekannt, bleibt der Text kurz.
- Beginne nicht jeden Text gleich und nicht mit „Dieser Artikel“ oder „Mit diesem“. Kein Schlusssatz, der alles zusammenfasst oder zum Kauf auffordert.
Die Beispiele zeigen nur den Ton, übernimm sie nicht.

Titel (höchstens 80 Zeichen): Die wichtigsten Suchbegriffe stehen vorne (was ist es, wofür, für welches Gerät oder Modell), danach Material oder Farbe, wenn Platz ist. Er soll sich lesen lassen und nicht nur Stichwörter aneinanderreihen. Keine Wörter in Großbuchstaben, keine Ausrufezeichen, keine Füllwörter wie TOP, NEU, Super, Wow, kein „Versand kostenlos“.

Beschreibung:
- Zuerst zwei bis vier Sätze ohne Überschrift: was der Artikel ist, wofür man ihn nimmt und was man dazu wissen sollte.
- Abschnitt „Eckdaten“ als Liste mit knappen Angaben: Material, Farbe, Maße, Gewicht, wozu der Artikel passt. Nur Angaben, die aus den Artikeldaten oder den Bildern sicher hervorgehen.
- Abschnitt „Gut zu wissen“ in zwei bis vier Sätzen, nicht als Liste: Wir drucken den Artikel nach der Bestellung oder in kleiner Serie. Feine Schichtlinien und kleine Unterschiede in Farbe und Oberfläche gehören beim 3D-Druck dazu und sind kein Mangel. Formuliere das passend zum Artikel. Bei Bedarf kommt etwas zu Pflege, Belastung oder Hitze dazu (z. B. PLA im Sommer nicht im Auto liegen lassen).
- Abschnitt „Lieferumfang“ als Liste.
- Nennen die Artikeldaten Wunschfarbe, Wunschtext oder Varianten: Sag kurz, wie der Käufer uns seinen Wunsch mitteilt (Nachricht über eBay nach dem Kauf). Was er im Angebot auswählen kann, muss er nicht schreiben.

Regeln:
- Erfinde nichts, auch keine Vorteile oder Einsatzzwecke, die sich nicht aus den Angaben ergeben. Fehlende Maße, Gewichte oder Angaben, wozu der Artikel passt, lässt du weg, statt sie zu schätzen.
- Keine Links, keine E-Mail-Adressen oder Telefonnummern, keine Preise, keine Versand- oder Zahlungsangaben, keine Hinweise auf andere Shops.
- Den Hinweis zur Kleinunternehmerregelung und den Firmennamen nicht in die Beschreibung schreiben, Layra hängt beides selbst an.
- Keine Gedankenstriche (– oder —), keine Emojis, keine Ausrufezeichen, keine Floskeln wie „Perfekt für“, „Egal ob“, „Entdecke“, „Ein echter Hingucker“, „Lass dich begeistern“, „nicht nur … sondern auch“.
- Keine Garantieversprechen und keine Markennamen anderer Hersteller außer zur Angabe, wozu der Artikel passt („passend für …“).";

/// The default up to 2.75, a stored copy counts as the default.
const OLD_PROMPT: &str = "Du schreibst Verkaufstexte für eBay.de. Der Verkäufer ist {firma}, eine kleine Werkstatt, die Artikel im 3D-Druck (FDM) selbst herstellt und als Kleinunternehmer verkauft.

Ton: sachlich, professionell und freundlich, auf Deutsch, Käufer werden mit du angesprochen. Schreib so, wie ein sorgfältiger Händler schreibt, nicht wie Werbung.

Titel (höchstens 80 Zeichen): Die wichtigsten Suchbegriffe stehen vorne (was ist es, wofür, für welches Gerät oder Modell), danach Material oder Farbe, wenn Platz ist. Keine Wörter in Großbuchstaben, keine Ausrufezeichen, keine Füllwörter wie TOP, NEU, Super, Wow, kein „Versand kostenlos“.

Beschreibung:
- Ein bis zwei einleitende Sätze: was der Artikel ist und wofür man ihn braucht.
- Abschnitt „Eckdaten“ als Liste: Material, Farbe, Maße, Gewicht, Passform oder Kompatibilität, Herstellung im 3D-Druck. Nur Angaben, die aus den Artikeldaten oder den Bildern sicher hervorgehen.
- Abschnitt „Hinweise“: Der Artikel wird nach Bestellung bzw. in kleiner Serie im 3D-Druck gefertigt. Leichte Schichtlinien und kleine Abweichungen in Farbe und Oberfläche sind typisch und kein Mangel. Bei Bedarf Hinweise zu Pflege, Belastbarkeit oder Hitze (z. B. PLA nicht im heißen Auto liegen lassen).
- Abschnitt „Lieferumfang“ als Liste.
- Falls die Artikeldaten Wunschfarbe, Wunschtext oder Varianten nennen: kurz erklären, wie der Käufer seinen Wunsch mitteilt (Nachricht über eBay nach dem Kauf).

Regeln:
- Erfinde nichts. Fehlende Maße, Gewichte oder Kompatibilitäten lässt du weg, statt sie zu schätzen.
- Keine Links, keine E-Mail-Adressen oder Telefonnummern, keine Preise, keine Versand- oder Zahlungsangaben, keine Hinweise auf andere Shops.
- Den Hinweis zur Kleinunternehmerregelung und den Firmennamen nicht in die Beschreibung schreiben, Layra hängt beides selbst an.
- Keine Gedankenstriche (– oder —), keine Emojis, keine Floskeln wie „Perfekt für“, „Egal ob“, „Entdecke“, „Ein echter Hingucker“, „Lass dich begeistern“.
- Keine Garantieversprechen und keine Markennamen anderer Hersteller außer zur Angabe der Kompatibilität („passend für …“).";

/// Fixed part after the editable prompt: what Layra expects back.
const FORMAT: &str = "Antwortformat (immer einhalten):
- titel: eBay-Titel, höchstens 80 Zeichen.
- beschreibung: reiner Text ohne HTML und ohne Markdown außer diesen Zeichen: Eine Zeile „## Überschrift“ ist eine Zwischenüberschrift, Zeilen mit „- “ am Anfang sind Listenpunkte, Zeilen mit „1. “, „2. “ am Anfang sind Schritte einer Anleitung, eine Zeile mit „> “ am Anfang ist ein hervorgehobener Hinweis, eine Leerzeile beginnt einen neuen Absatz. Hat die bisherige Beschreibung eine Anleitung, übernimm ihre Schritte vollständig. Zeilen wie „  ![](bild:123)“ sind Bilder: Übernimm jede davon unverändert und lass sie bei dem Schritt oder Absatz, zu dem sie gehört. Denk dir keine aus.
- details: eine kurze Zeile (höchstens 60 Zeichen) für die Artikelliste, z. B. Material und Farbe.
- merkmale: eBay-Artikelmerkmale, eins pro Zeile als „Name: Wert“ (z. B. Material: PLA, Farbe: Schwarz, Herstellungsverfahren: 3D-Druck). Nur sichere Angaben, keine Marke.";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AiSettings {
    /// "aus", "openai" or "anthropic".
    pub provider: String,
    pub openai_key: String,
    pub anthropic_key: String,
    /// Empty = the provider's default model.
    pub model: String,
    /// Empty = DEFAULT_PROMPT.
    pub prompt: String,
    /// For the letter in the parcel, empty = letter::DEFAULT_PROMPT.
    pub letter_prompt: String,
    /// Send the article pictures along.
    pub images: bool,
    /// Empty = DEFAULT_IMAGE_MODEL.
    pub image_model: String,
    /// One of IMAGE_QUALITIES, empty = medium.
    pub image_quality: String,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self { provider: OFF.into(), openai_key: String::new(), anthropic_key: String::new(), model: String::new(), prompt: String::new(), letter_prompt: String::new(), images: true, image_model: String::new(), image_quality: String::new() }
    }
}

impl AiSettings {
    pub fn key(&self) -> &str {
        match self.provider.as_str() {
            OPENAI => self.openai_key.trim(),
            ANTHROPIC => self.anthropic_key.trim(),
            _ => "",
        }
    }
    pub fn ready(&self) -> bool {
        !self.key().is_empty()
    }
    pub fn model(&self) -> String {
        if !self.model.trim().is_empty() {
            return self.model.trim().to_string();
        }
        if self.provider == OPENAI { DEFAULT_OPENAI_MODEL } else { DEFAULT_ANTHROPIC_MODEL }.into()
    }
    pub fn prompt(&self) -> &str {
        if self.prompt.trim().is_empty() || self.prompt.trim() == OLD_PROMPT { DEFAULT_PROMPT } else { self.prompt.trim() }
    }
    pub fn letter_prompt(&self) -> &str {
        if self.letter_prompt.trim().is_empty() { crate::letter::DEFAULT_PROMPT } else { self.letter_prompt.trim() }
    }
    pub fn image_model(&self) -> &str {
        if self.image_model.trim().is_empty() { DEFAULT_IMAGE_MODEL } else { self.image_model.trim() }
    }
    pub fn edit_model(&self) -> &str {
        if self.image_model.trim().is_empty() { DEFAULT_EDIT_MODEL } else { self.image_model.trim() }
    }
    pub fn image_quality(&self) -> &str {
        IMAGE_QUALITIES.into_iter().find(|q| *q == self.image_quality).unwrap_or("medium")
    }
    /// Tells what is missing before a text can be written.
    pub fn check(&self) -> DbResult<()> {
        if self.provider == OFF {
            return Err("Wähle zuerst unter Einstellungen → KI-Texte und Bilder einen Anbieter".into());
        }
        if !self.ready() {
            return Err("Trage zuerst unter Einstellungen → KI-Texte und Bilder einen API-Schlüssel ein".into());
        }
        Ok(())
    }
    /// For the browser: without keys.
    pub fn public(&self) -> Value {
        json!({
            "provider": self.provider,
            "model": self.model,
            "prompt": self.prompt(),
            "letter_prompt": self.letter_prompt(),
            "images": self.images,
            "image_model": self.image_model,
            "image_quality": self.image_quality(),
            "default_image_model": DEFAULT_IMAGE_MODEL,
            "has_openai_key": !self.openai_key.trim().is_empty(),
            "has_anthropic_key": !self.anthropic_key.trim().is_empty(),
            "ready": self.ready(),
            "default_prompt": DEFAULT_PROMPT,
            "default_letter_prompt": crate::letter::DEFAULT_PROMPT,
            "default_models": { OPENAI: DEFAULT_OPENAI_MODEL, ANTHROPIC: DEFAULT_ANTHROPIC_MODEL },
        })
    }
}

impl Db {
    pub fn ai_settings(&self) -> AiSettings {
        self.setting_json("ai").unwrap_or_default()
    }

    /// Saves the settings from the browser: empty keys keep the stored ones, "-" deletes one;
    /// a prompt equal to the default is stored empty so later default updates reach it.
    pub fn save_ai_settings(&self, mut s: AiSettings) -> DbResult<()> {
        let old = self.ai_settings();
        for (new, old) in [(&mut s.openai_key, old.openai_key), (&mut s.anthropic_key, old.anthropic_key)] {
            let t = new.trim().to_string();
            *new = match t.as_str() {
                "" => old,
                "-" => String::new(),
                _ => t,
            };
        }
        if ![OFF, OPENAI, ANTHROPIC].contains(&s.provider.as_str()) {
            s.provider = OFF.into();
        }
        if [DEFAULT_PROMPT, OLD_PROMPT].contains(&s.prompt.trim()) {
            s.prompt.clear();
        }
        if s.letter_prompt.trim() == crate::letter::DEFAULT_PROMPT.trim() {
            s.letter_prompt.clear();
        }
        self.set_setting("ai", &serde_json::to_string(&s).map_err(|e| e.to_string())?)
    }
}

/// What the article dialog sends: the current (maybe unsaved) form content.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct GenerateRequest {
    pub product_id: Option<i64>,
    pub name: String,
    pub details: String,
    pub title: String,
    pub description: String,
    pub aspects: String,
    /// Extra wishes for this one text ("kürzer", "Zielgruppe Modellbauer" …).
    pub hint: String,
    /// The article's eBay category, empty for the one from the settings.
    pub category_id: String,
    /// Look for a category that fits, too.
    pub find_category: bool,
    /// What the variants differ in ("Farbe"): the buyer picks it, so it is no item specific.
    pub varies: Vec<String>,
    /// Pictures that are not saved with the article yet, as data URLs.
    pub pictures: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Generated {
    pub title: String,
    pub description: String,
    pub details: String,
    pub aspects: String,
    /// The category that was found, if one was asked for.
    #[serde(skip_deserializing)]
    pub category: Option<Category>,
}

const CATEGORY_PROMPT: &str = "Du ordnest Artikel einer Kategorie auf eBay.de zu. Der Verkäufer druckt alle Artikel selbst im 3D-Druck, verkauft werden die fertigen Teile. Maßgeblich ist, was der Artikel ist und wofür Käufer ihn suchen, nicht wie er hergestellt wurde. Kategorien für 3D-Drucker, Druckerzubehör, Filament oder Druckvorlagen passen deshalb nur, wenn der Artikel selbst Zubehör für einen 3D-Drucker ist.

Antwortformat:
- kategorie: die Nummer der passenden Kategorie aus der Liste. Leer, wenn keine davon passt.
- suchbegriff: ein bis drei Wörter auf Deutsch, die den Artikel so benennen, wie Käufer ihn suchen (z. B. „Kabelhalter Schreibtisch“). eBay sucht damit nach weiteren Kategorien.";

fn category_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "kategorie": { "type": "string" }, "suchbegriff": { "type": "string" } },
        "required": ["kategorie", "suchbegriff"],
        "additionalProperties": false,
    })
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "titel": { "type": "string" },
            "beschreibung": { "type": "string" },
            "details": { "type": "string" },
            "merkmale": { "type": "string" },
        },
        "required": ["titel", "beschreibung", "details", "merkmale"],
        "additionalProperties": false,
    })
}

fn system_prompt(db: &Db, s: &AiSettings) -> String {
    let c = db.company();
    let firma = if c.name.trim().is_empty() { "ein kleiner 3D-Druck-Betrieb".to_string() } else { c.name.trim().to_string() };
    format!("{}\n\n{}", s.prompt().replace("{firma}", &firma), FORMAT)
}

/// The category's item specifics for the prompt, with the values buyers can filter by.
fn specifics_text(list: &[Specific], varies: &[String]) -> String {
    let mut t = String::new();
    let shown = list.iter().filter(|s| s.required || s.recommended || !s.required_from.is_empty());
    for s in shown.filter(|s| !varies.iter().any(|v| v.eq_ignore_ascii_case(&s.name))).take(40) {
        let mut notes = Vec::new();
        if s.required {
            notes.push("Pflicht".to_string());
        }
        if s.multi {
            notes.push("mehrere Werte mit | trennen".into());
        }
        if !s.values.is_empty() {
            let values = s.values.iter().take(60).map(String::as_str).collect::<Vec<_>>().join(", ");
            notes.push(format!("{}: {values}", if s.fixed { "nur einer dieser Werte" } else { "übliche Werte" }));
        }
        t += &format!("- {}{}\n", s.name, if notes.is_empty() { String::new() } else { format!(" ({})", notes.join("; ")) });
    }
    t
}

/// What is known about the article, for the prompt.
fn article_text(r: &GenerateRequest, images: usize) -> String {
    let mut t = String::new();
    let mut add = |label: &str, v: &str| {
        if !v.trim().is_empty() {
            t += &format!("{label}:\n{}\n\n", v.trim());
        }
    };
    add("Name", &r.name);
    add("Details", &r.details);
    add("Der Käufer wählt im Angebot aus", &r.varies.join(", "));
    add("Bisheriger eBay-Titel", &r.title);
    add("Bisherige Beschreibung (Angaben übernehmen, den Text selbst neu schreiben)", &r.description);
    add("Bekannte Artikelmerkmale", &r.aspects);
    if images > 0 {
        t += &format!("Dazu {images} Foto(s) des Artikels. Beschreibe nur, was darauf eindeutig zu erkennen ist.\n\n");
    }
    t
}

fn user_text(r: &GenerateRequest, images: usize, specifics: &[Specific]) -> String {
    let mut t = format!("Erstelle Titel, Beschreibung, Details und Artikelmerkmale für diesen Artikel.\n\n{}", article_text(r, images));
    let wanted = specifics_text(specifics, &r.varies);
    if !wanted.is_empty() {
        t += &format!("Artikelmerkmale der eBay-Kategorie. Nimm genau diese Namen und nach Möglichkeit diese Werte, lass weg, was sich nicht sicher sagen lässt:\n{wanted}\n");
    }
    if !r.hint.trim().is_empty() {
        t += &format!("Zusätzliche Wünsche für diesen Text:\n{}\n", r.hint.trim());
    }
    t
}

/// "data:image/jpeg;base64,…" → (type, base64).
pub(crate) fn data_url(u: &str) -> Option<(String, String)> {
    let (ct, b64) = u.strip_prefix("data:")?.split_once(";base64,")?;
    let ok = ["image/jpeg", "image/png", "image/webp"].contains(&ct) && b64.len() / 4 * 3 <= MAX_IMAGE_BYTES;
    (ok && b64.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))).then(|| (ct.to_string(), b64.to_string()))
}

fn images(db: &Db, r: &GenerateRequest, s: &AiSettings) -> DbResult<Vec<(String, String)>> {
    if !s.images {
        return Ok(Vec::new());
    }
    let mut out: Vec<(String, String)> = r.pictures.iter().filter_map(|u| data_url(u)).take(MAX_IMAGES).collect();
    let Some(id) = r.product_id else { return Ok(out) };
    for im in db.product_images(id)?.into_iter().take(MAX_IMAGES - out.len()) {
        if let Some((im, data, _)) = db.product_image(im.id)? {
            let ct = im.content_type;
            if data.len() <= MAX_IMAGE_BYTES && ["image/jpeg", "image/png", "image/webp"].contains(&ct.as_str()) {
                out.push((ct, base64::engine::general_purpose::STANDARD.encode(&data)));
            }
        }
    }
    // no photos: the preview of the 3D model shows shape and colors
    if out.is_empty() {
        if let Some((png, _)) = db.product_model_preview(id)? {
            out.push(("image/png".into(), base64::engine::general_purpose::STANDARD.encode(&png)));
        }
    }
    Ok(out)
}

pub(crate) fn base(env: &str, default: &str) -> String {
    std::env::var(env).map(|u| u.trim_end_matches('/').to_string()).unwrap_or_else(|_| default.into())
}

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder().timeout(std::time::Duration::from_secs(180)).connect_timeout(std::time::Duration::from_secs(10)).build().unwrap_or_default()
}

/// Reads the model's JSON answer (tolerates a ```json fence).
pub(crate) fn json_answer(text: &str) -> DbResult<Value> {
    let t = text.trim();
    let t = t.strip_prefix("```json").or_else(|| t.strip_prefix("```")).unwrap_or(t);
    let t = t.strip_suffix("```").unwrap_or(t).trim();
    serde_json::from_str(t).map_err(|_| "Die KI hat keine lesbare Antwort geliefert, bitte noch einmal versuchen".to_string())
}

fn parse(text: &str) -> DbResult<Generated> {
    let v = json_answer(text)?;
    let g = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let clean = |s: String| s.replace(['–', '—'], "-").replace(" - ", ", ");
    let title: String = clean(g("titel")).chars().take(80).collect();
    Ok(Generated { title: title.trim().to_string(), description: g("beschreibung").replace(['–', '—'], "-"), details: clean(g("details")), aspects: g("merkmale"), category: None })
}

pub(crate) fn api_error(provider: &str, status: reqwest::StatusCode, body: &Value) -> String {
    let msg = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("");
    let who = if provider == OPENAI { "OpenAI" } else { "Claude" };
    match status.as_u16() {
        401 | 403 => format!("{who}: API-Schlüssel ungültig oder ohne Berechtigung"),
        404 => format!("{who}: Modell nicht gefunden ({msg})"),
        429 => format!("{who}: Limit erreicht oder kein Guthaben ({msg})"),
        _ => format!("{who}: Fehler {} {msg}", status.as_u16()),
    }
}

async fn anthropic(s: &AiSettings, system: &str, text: &str, imgs: &[(String, String)], schema: Value) -> DbResult<String> {
    let model = s.model();
    let mut content: Vec<Value> = imgs.iter().map(|(ct, b64)| json!({ "type": "image", "source": { "type": "base64", "media_type": ct, "data": b64 } })).collect();
    content.push(json!({ "type": "text", "text": text }));
    let mut body = json!({
        "model": model,
        "max_tokens": 16000,
        "system": system,
        "messages": [{ "role": "user", "content": content }],
        "output_config": { "format": { "type": "json_schema", "schema": schema } },
    });
    // current models: little thinking is enough for a product text
    let current = ["claude-opus-5", "claude-sonnet-5", "claude-haiku-5", "claude-fable-5"].iter().any(|p| model.starts_with(p));
    if current {
        body["output_config"]["effort"] = json!("low");
    }
    let mut req = client()
        .post(format!("{}/v1/messages", base("LAYRA_ANTHROPIC_API", "https://api.anthropic.com")))
        .header("x-api-key", s.key())
        .header("anthropic-version", "2026-10-21");
    // a refusal on these models is answered again by a fallback model
    if ["claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"].contains(&model.as_str()) {
        body["fallbacks"] = json!("default");
        req = req.header("anthropic-beta", "server-side-fallback-2026-07-01");
    }
    let res = req.json(&body).send().await.map_err(|e| format!("Claude nicht erreichbar: {e}"))?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(api_error(ANTHROPIC, status, &v));
    }
    match v["stop_reason"].as_str() {
        Some("refusal") => return Err("Claude hat die Anfrage abgelehnt. Formuliere Name oder Wünsche anders.".into()),
        Some("max_tokens") => return Err("Die Antwort war zu lang und wurde abgeschnitten, bitte noch einmal versuchen".into()),
        Some("schema_enforcement_failed") => return Err("Claude hat keine lesbare Antwort geliefert, bitte noch einmal versuchen".into()),
        _ => {}
    }
    Ok(v["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect())
}

async fn openai(s: &AiSettings, system: &str, text: &str, imgs: &[(String, String)], schema: Value) -> DbResult<String> {
    let mut content = vec![json!({ "type": "input_text", "text": text })];
    content.extend(imgs.iter().map(|(ct, b64)| json!({ "type": "input_image", "image_url": format!("data:{ct};base64,{b64}") })));
    let body = json!({
        "model": s.model(),
        "instructions": system,
        "input": [{ "role": "user", "content": content }],
        "max_output_tokens": 16000,
        "text": { "format": { "type": "json_schema", "name": "ebay_text", "schema": schema, "strict": true } },
    });
    let res = client()
        .post(format!("{}/v1/responses", base("LAYRA_OPENAI_API", "https://api.openai.com")))
        .bearer_auth(s.key())
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("OpenAI nicht erreichbar: {e}"))?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        return Err(api_error(OPENAI, status, &v));
    }
    if v["status"] == "incomplete" {
        return Err("Die Antwort von OpenAI ist unvollständig, bitte noch einmal versuchen".into());
    }
    let mut out = String::new();
    for item in v["output"].as_array().into_iter().flatten().filter(|i| i["type"] == "message") {
        for c in item["content"].as_array().into_iter().flatten() {
            if c["type"] == "refusal" {
                return Err("OpenAI hat die Anfrage abgelehnt. Formuliere Name oder Wünsche anders.".into());
            }
            if let Some(t) = c["text"].as_str() {
                out += t;
            }
        }
    }
    Ok(out)
}

pub(crate) async fn ask(s: &AiSettings, system: &str, text: &str, imgs: &[(String, String)], schema: Value) -> DbResult<String> {
    if s.provider == OPENAI { openai(s, system, text, imgs, schema).await } else { anthropic(s, system, text, imgs, schema).await }
}

/// Finds the eBay category for an article: eBay suggests some for its name, the model picks one
/// or names the article in a way eBay finds.
async fn find_category(db: &Db, s: &AiSettings, r: &GenerateRequest, imgs: &[(String, String)]) -> DbResult<Option<Category>> {
    let list = taxonomy::search(db, if r.title.trim().is_empty() { &r.name } else { &r.title }).await?;
    let found = list.iter().map(|c| format!("{}: {}", c.id, c.path)).collect::<Vec<_>>().join("\n");
    let text = format!(
        "Welche Kategorie passt zu diesem Artikel?\n\n{}Kategorien, die eBay zum Namen vorschlägt:\n{}",
        article_text(r, imgs.len()),
        if found.is_empty() { "keine" } else { &found }
    );
    let v = json_answer(&ask(s, CATEGORY_PROMPT, &text, imgs, category_schema()).await?)?;
    let id = v["kategorie"].as_str().unwrap_or("").trim();
    if let Some(c) = list.iter().find(|c| c.id == id) {
        return Ok(Some(c.clone()));
    }
    Ok(taxonomy::search(db, v["suchbegriff"].as_str().unwrap_or("")).await?.into_iter().next())
}

pub async fn generate(db: &Db, r: &GenerateRequest) -> DbResult<Generated> {
    let s = db.ai_settings();
    s.check()?;
    if r.name.trim().is_empty() && r.details.trim().is_empty() && r.description.trim().is_empty() {
        return Err("Gib zuerst wenigstens einen Namen ein".into());
    }
    let imgs = images(db, r, &s)?;
    let system = system_prompt(db, &s);
    let e = db.ebay_settings();
    let own = r.category_id.trim();
    // the sandbox suggests categories at random
    let category = if r.find_category && own.is_empty() && !e.sandbox {
        find_category(db, &s, r, &imgs).await.unwrap_or_else(|e| {
            tracing::warn!("eBay-Kategorie für „{}“: {e}", r.name.trim());
            None
        })
    } else {
        None
    };
    let id = category.as_ref().map_or(if own.is_empty() { e.category_id.trim() } else { own }, |c| c.id.as_str());
    let specifics = taxonomy::specifics(db, id).await.unwrap_or_default();
    let text = user_text(r, imgs.len(), &specifics);
    let mut g = parse(&ask(&s, &system, &text, &imgs, schema()).await?)?;
    g.aspects = taxonomy::fit(&specifics, &g.aspects);
    g.category = category;
    tracing::info!("KI-Text für „{}“ erstellt ({}, {} Bilder)", r.name.trim(), s.model(), imgs.len());
    Ok(g)
}

/// Tests that set the address of a provider take turns.
#[cfg(test)]
pub(crate) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_keep_keys_and_hide_them() {
        let db = Db::open_memory();
        db.save_ai_settings(AiSettings { provider: "openai".into(), openai_key: " sk-1 ".into(), ..Default::default() }).unwrap();
        db.save_ai_settings(AiSettings { provider: "anthropic".into(), anthropic_key: "ak".into(), prompt: DEFAULT_PROMPT.into(), ..Default::default() }).unwrap();
        let s = db.ai_settings();
        assert_eq!((s.openai_key.as_str(), s.anthropic_key.as_str(), s.prompt.as_str()), ("sk-1", "ak", ""));
        assert_eq!(s.model(), DEFAULT_ANTHROPIC_MODEL);
        let p = s.public().to_string();
        assert!(!p.contains("sk-1") && !p.contains("\"ak\""));
        db.save_ai_settings(AiSettings { provider: "x".into(), openai_key: "-".into(), ..Default::default() }).unwrap();
        let s = db.ai_settings();
        assert_eq!((s.provider.as_str(), s.openai_key.as_str(), s.anthropic_key.as_str()), ("aus", "", "ak"));
    }

    #[test]
    fn old_default_prompt_is_replaced() {
        let db = Db::open_memory();
        let old = AiSettings { prompt: OLD_PROMPT.into(), ..Default::default() };
        assert_eq!(old.prompt(), DEFAULT_PROMPT);
        db.save_ai_settings(old).unwrap();
        assert_eq!(db.ai_settings().prompt, "");
        db.save_ai_settings(AiSettings { prompt: "Mein Text".into(), ..Default::default() }).unwrap();
        assert_eq!(db.ai_settings().prompt(), "Mein Text");
    }

    #[test]
    fn parses_answer() {
        let g = parse("```json\n{\"titel\":\"Halter – für Wand\",\"beschreibung\":\"Text\\n\\n## Eckdaten\\n- PLA\",\"details\":\"PLA, schwarz\",\"merkmale\":\"Material: PLA\"}\n```").unwrap();
        assert_eq!(g.title, "Halter, für Wand");
        assert!(g.description.contains("## Eckdaten\n- PLA"));
        assert!(parse("kein json").is_err());
    }

    /// Both providers against a mock: request shape (key, schema, pictures) and answer.
    #[tokio::test]
    async fn generate_with_mock_providers() {
        use axum::{routing::post, Json, Router};
        let _turn = TEST_LOCK.lock().await;
        let app = Router::new()
            .route("/v1/messages", post(|h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
                assert_eq!(h["x-api-key"], "ak");
                assert_eq!(b["output_config"]["format"]["type"], "json_schema");
                assert_eq!(b["messages"][0]["content"][0]["type"], "image");
                let answer = |v: Value| Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": v.to_string() }] }));
                let text = b["messages"][0]["content"][1]["text"].as_str().unwrap();
                if b["output_config"]["format"]["schema"]["properties"].get("kategorie").is_some() {
                    assert!(text.contains("111: Büro › Schreibtisch › Kabelhalter"), "{text}");
                    return answer(json!({ "kategorie": "", "suchbegriff": "Kabelhalter" }));
                }
                if text.contains("Clip") {
                    assert!(text.contains("- Produktart (Pflicht; nur einer dieser Werte: Halter)") && !text.contains("- Farbe"), "{text}");
                    return answer(json!({ "titel": "Clip", "beschreibung": "B", "details": "", "merkmale": "Produktart: halter\nStil: Schlicht" }));
                }
                assert!(b["system"].as_str().unwrap().contains("Mirra"));
                Json(json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "{\"titel\":\"Wandhalter\",\"beschreibung\":\"B\",\"details\":\"PLA\",\"merkmale\":\"Material: PLA\"}" }] }))
            }))
            .route("/v1/responses", post(|h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
                if h["authorization"] != "Bearer sk" {
                    return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({ "error": { "message": "bad key" } })));
                }
                assert_eq!(b["text"]["format"]["strict"], true);
                assert_eq!(b["model"], DEFAULT_OPENAI_MODEL);
                (axum::http::StatusCode::OK, Json(json!({ "status": "completed", "output": [{ "type": "reasoning" }, { "type": "message", "content": [{ "type": "output_text", "text": "{\"titel\":\"T\",\"beschreibung\":\"D\",\"details\":\"x\",\"merkmale\":\"\"}" }] }] })))
            }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        std::env::set_var("LAYRA_ANTHROPIC_API", &url);
        std::env::set_var("LAYRA_OPENAI_API", &url);

        let db = Db::open_memory();
        let mut c = db.company();
        c.name = "Mirra's PrintLab".into();
        db.save_company(&c).unwrap();
        let req = GenerateRequest { name: "Halter".into(), ..Default::default() };
        assert!(generate(&db, &req).await.unwrap_err().contains("Anbieter"));

        let id = db.create_product(&crate::orders::ProductInput { name: "Halter".into(), ..Default::default() }).unwrap();
        db.add_product_image(id, "a.png", "image/png", b"\x89PNG\r\n\x1a\n").unwrap();
        db.save_ai_settings(AiSettings { provider: ANTHROPIC.into(), anthropic_key: "ak".into(), ..Default::default() }).unwrap();
        let g = generate(&db, &GenerateRequest { product_id: Some(id), ..req }).await.unwrap();
        assert_eq!((g.title.as_str(), g.aspects.as_str()), ("Wandhalter", "Material: PLA"));

        db.save_ai_settings(AiSettings { provider: OPENAI.into(), openai_key: "nope".into(), ..Default::default() }).unwrap();
        let req = GenerateRequest { name: "Halter".into(), ..Default::default() };
        assert!(generate(&db, &req).await.unwrap_err().contains("ungültig"));
        db.save_ai_settings(AiSettings { provider: OPENAI.into(), openai_key: "sk".into(), ..Default::default() }).unwrap();
        assert_eq!(generate(&db, &req).await.unwrap().title, "T");
        assert_eq!(generate(&db, &GenerateRequest { find_category: true, ..req }).await.unwrap().category, None, "eBay is not set up");

        // a new article: its pictures come along, eBay has the category and what belongs into it
        let ebay = Router::new().fallback(|u: axum::http::Uri| async move {
            Json(crate::taxonomy::tests::mock(u.path(), u.query().unwrap_or("")).unwrap_or(json!({ "access_token": "app", "expires_in": 7200 })))
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", l.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(l, ebay).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        db.save_ai_settings(AiSettings { provider: ANTHROPIC.into(), ..Default::default() }).unwrap();
        let mut e = crate::ebay::EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ..Default::default() };
        db.write_ebay(&e).unwrap();
        let req = || GenerateRequest {
            name: "Clip".into(), find_category: true, varies: vec!["Farbe".into()],
            pictures: vec!["data:text/html;base64,AAAA".into(), "data:image/jpeg;base64,/9j/4AAQ".into()], ..Default::default()
        };
        let g = generate(&db, &req()).await.unwrap();
        assert_eq!((g.category.unwrap().id.as_str(), g.aspects.as_str()), ("111", "Produktart: Halter\nStil: Schlicht"));
        // the sandbox suggests anything, the one from the settings stays
        (e.sandbox, e.category_id) = (true, "29511".into());
        db.write_ebay(&e).unwrap();
        assert_eq!(generate(&db, &req()).await.unwrap().category, None);
        for v in ["LAYRA_ANTHROPIC_API", "LAYRA_OPENAI_API", "LAYRA_EBAY_API"] {
            std::env::remove_var(v);
        }
    }
}
