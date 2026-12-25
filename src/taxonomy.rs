//! eBay's categories and item specifics (Artikelmerkmale): finds the category of an article by
//! its name, knows what a category asks for and fills in what Layra knows itself, such as
//! material, color and country. Needs only the keys of the app, no connected seller account.

use crate::db::{Db, DbResult};
use crate::ebay::{enc, Api};
use crate::item_calc::Filament;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BASE: &str = "/commerce/taxonomy/v1";
/// eBay changes its categories only a few times a year.
const KEEP: Duration = Duration::from_secs(24 * 3600);
/// Setting with the paths of the categories that were chosen: number → path.
const PATHS: &str = "ebay_categories";
/// eBay's text for an EAN or part number that does not exist.
const NO_NUMBER: &str = "Nicht zutreffend";

/// Answers of eBay, the newest last.
struct Cache<T>(Mutex<Vec<(String, Instant, T)>>);

impl<T: Clone> Cache<T> {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }
    fn get(&self, key: &str) -> Option<T> {
        let c = self.0.lock().ok()?;
        c.iter().find(|(k, at, _)| k == key && at.elapsed() < KEEP).map(|(_, _, v)| v.clone())
    }
    fn put(&self, key: &str, value: &T) {
        if let Ok(mut c) = self.0.lock() {
            c.retain(|(k, _, _)| k != key);
            if c.len() >= 100 {
                c.remove(0);
            }
            c.push((key.to_string(), Instant::now(), value.clone()));
        }
    }
}

static TREES: Cache<String> = Cache::new();
static SEARCHES: Cache<Vec<Category>> = Cache::new();
static SPECIFICS: Cache<Arc<Vec<Specific>>> = Cache::new();

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Category {
    pub id: String,
    pub name: String,
    /// "Büro & Schreibwaren › Schreibtisch › Kabelhalter", or only the name.
    pub path: String,
}

/// An item specific as eBay describes it for a category.
#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Specific {
    pub name: String,
    /// eBay lists nothing without it.
    pub required: bool,
    /// Buyers filter by it.
    pub recommended: bool,
    /// Will be required from this day on ("2027-03-01"), or empty.
    pub required_from: String,
    /// Several values are allowed.
    pub multi: bool,
    /// Only values from the list are allowed.
    pub fixed: bool,
    pub max_len: usize,
    /// Can differ between the variants of an article.
    pub varies: bool,
    pub values: Vec<String>,
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Lower case words of a text, also "3d" and "18mm".
fn words(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Does the text contain the phrase as whole words?
fn mentions(text: &[String], phrase: &str) -> bool {
    let p = words(phrase);
    !p.is_empty() && text.windows(p.len()).any(|w| w == p)
}

impl Specific {
    fn is(&self, names: &[&str]) -> bool {
        names.iter().any(|n| same(n, &self.name))
    }
    /// The candidate eBay has in its list, in eBay's spelling; else the first one if the
    /// category takes free text.
    fn pick(&self, candidates: &[&str]) -> Option<String> {
        let listed = candidates.iter().find_map(|c| self.values.iter().find(|v| same(v, c)));
        listed.cloned().or_else(|| candidates.first().filter(|_| !self.fixed).map(|c| c.to_string()))
    }
    /// Is this what the variants differ in?
    fn varied(&self, varies: &[String]) -> bool {
        varies.iter().any(|v| same(v, &self.name))
    }
}

// ---------- what eBay knows ----------

/// Categories are the same for every seller, so the answers are kept per marketplace.
fn key(api: &Api, what: &str) -> String {
    format!("{}|{}|{what}", api.s.api(), api.s.marketplace)
}

async fn tree(api: &Api) -> DbResult<String> {
    let key = key(api, "tree");
    if let Some(t) = TREES.get(&key) {
        return Ok(t);
    }
    let v = api.get(&format!("{BASE}/get_default_category_tree_id?marketplace_id={}", api.s.marketplace)).await?;
    let id = v["categoryTreeId"].as_str().ok_or("eBay hat keine Kategorien für diesen Marktplatz")?.to_string();
    TREES.put(&key, &id);
    Ok(id)
}

fn suggestion(v: &Value) -> Option<Category> {
    let c = &v["category"];
    let (id, name) = (c["categoryId"].as_str()?, c["categoryName"].as_str()?);
    let mut above: Vec<(i64, &str)> = v["categoryTreeNodeAncestors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| Some((a["categoryTreeNodeLevel"].as_i64()?, a["categoryName"].as_str()?)))
        .collect();
    above.sort_by_key(|(level, _)| *level);
    let path = above.into_iter().map(|(_, n)| n).chain([name]).collect::<Vec<_>>().join(" › ");
    Some(Category { id: id.into(), name: name.into(), path })
}

/// Categories eBay suggests for a name or title, the best one first.
pub async fn search(db: &Db, q: &str) -> DbResult<Vec<Category>> {
    let q: String = q.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
    if q.chars().count() < 2 {
        return Ok(Vec::new());
    }
    let api = Api::catalog(db).await?;
    let key = key(&api, &format!("q={}", q.to_lowercase()));
    if let Some(l) = SEARCHES.get(&key) {
        return Ok(l);
    }
    let v = api.get(&format!("{BASE}/category_tree/{}/get_category_suggestions?q={}", tree(&api).await?, enc(&q))).await?;
    let list: Vec<Category> = v["categorySuggestions"].as_array().into_iter().flatten().filter_map(suggestion).take(8).collect();
    SEARCHES.put(&key, &list);
    Ok(list)
}

fn number(id: &str) -> DbResult<&str> {
    let id = id.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return Err("Eine Kategorie-Nr. besteht nur aus Ziffern".into());
    }
    Ok(id)
}

/// The category with this number. eBay tells the path only for a category that was searched by
/// name, so Layra remembers the paths.
pub async fn category(db: &Db, id: &str) -> DbResult<Category> {
    let id = number(id)?;
    let api = Api::catalog(db).await?;
    let mut paths: BTreeMap<String, String> = db.setting_json(PATHS).unwrap_or_default();
    // the sandbox answers with made up names
    let keep = !api.s.sandbox;
    if let Some(path) = paths.get(id).filter(|_| keep) {
        return Ok(Category { id: id.into(), name: path.rsplit(" › ").next().unwrap_or(path).into(), path: path.clone() });
    }
    let found = SEARCHES.0.lock().ok().and_then(|c| {
        let prefix = self::key(&api, "q=");
        c.iter().rev().filter(|(k, _, _)| k.starts_with(&prefix)).flat_map(|(_, _, l)| l).find(|c| c.id == id).cloned()
    });
    let c = match found {
        Some(c) => c,
        None => {
            let v = api.get(&format!("{BASE}/category_tree/{}/get_category_subtree?category_id={id}", tree(&api).await?)).await?;
            let node = &v["categorySubtreeNode"];
            let name = node["category"]["categoryName"].as_str().ok_or_else(|| format!("Die Kategorie {id} gibt es bei eBay nicht"))?;
            if node["leafCategoryTreeNode"] != json!(true) && node["childCategoryTreeNodes"].as_array().is_some_and(|l| !l.is_empty()) {
                return Err(format!("„{name}“ hat noch Unterkategorien, wähle eine davon"));
            }
            Category { id: id.into(), name: name.into(), path: name.into() }
        }
    };
    if keep {
        paths.insert(c.id.clone(), c.path.clone());
        db.set_setting(PATHS, &json!(paths).to_string())?;
    }
    Ok(c)
}

fn specific(v: &Value) -> Option<Specific> {
    let c = &v["aspectConstraint"];
    let fixed = c["aspectMode"] == "SELECTION_ONLY";
    let values = v["aspectValues"].as_array().into_iter().flatten().filter_map(|x| x["localizedValue"].as_str()).map(str::to_string);
    Some(Specific {
        name: v["localizedAspectName"].as_str()?.to_string(),
        required: c["aspectRequired"] == json!(true),
        recommended: c["aspectUsage"] == "RECOMMENDED",
        required_from: c["expectedRequiredByDate"].as_str().map(|d| d.chars().take(10).collect()).unwrap_or_default(),
        multi: c["itemToAspectCardinality"] == "MULTI",
        fixed,
        max_len: c["aspectMaxLength"].as_u64().unwrap_or(65).max(1) as usize,
        varies: c["aspectEnabledForVariations"] == json!(true),
        // brands and the like come with thousands of examples
        values: values.take(if fixed { usize::MAX } else { 300 }).collect(),
    })
}

/// The item specifics of a category: required ones first, then what buyers filter by.
pub async fn specifics(db: &Db, category_id: &str) -> DbResult<Arc<Vec<Specific>>> {
    let id = number(category_id)?;
    let api = Api::catalog(db).await?;
    let key = key(&api, &format!("id={id}"));
    if let Some(l) = SPECIFICS.get(&key) {
        return Ok(l);
    }
    let v = api.get(&format!("{BASE}/category_tree/{}/get_item_aspects_for_category?category_id={id}", tree(&api).await?)).await?;
    let mut list: Vec<Specific> = v["aspects"].as_array().into_iter().flatten().filter_map(specific).collect();
    list.sort_by_key(|s| (!s.required, s.required_from.is_empty(), !s.recommended));
    let list = Arc::new(list);
    SPECIFICS.put(&key, &list);
    Ok(list)
}

// ---------- what Layra knows ----------

/// What is known about an article without asking anybody.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Name, title and details.
    pub text: String,
    pub filaments: Vec<Filament>,
    /// Country the article is printed in ("DE").
    pub country: String,
}

/// eBay's color for the names people use. Two names where eBay is not consistent.
const COLORS: &[(&[&str], &[&str])] = &[
    (&["schwarz", "black"], &["Schwarz"]),
    (&["weiß", "weiss", "white"], &["Weiß"]),
    (&["grau", "grey", "gray", "anthrazit"], &["Grau"]),
    (&["silber", "silver"], &["Silber", "Grau"]),
    (&["gold", "golden"], &["Gold"]),
    (&["kupfer", "copper"], &["Kupfer", "Braun"]),
    (&["bronze"], &["Bronze", "Braun"]),
    (&["rot", "red", "dunkelrot", "hellrot", "weinrot", "feuerrot", "kirschrot"], &["Rot"]),
    (&["rosa", "rose"], &["Rosa", "Pink"]),
    (&["pink", "magenta"], &["Pink", "Rosa"]),
    (&["orange"], &["Orange"]),
    (&["gelb", "yellow"], &["Gelb"]),
    (&["grün", "gruen", "green"], &["Grün"]),
    (&["türkis", "turquoise", "cyan"], &["Türkis", "Blau"]),
    (&["blau", "blue"], &["Blau"]),
    (&["lila", "violett", "purple"], &["Lila", "Violett"]),
    (&["braun", "brown"], &["Braun"]),
    (&["beige", "creme", "elfenbein", "ivory"], &["Beige", "Creme"]),
    (&["transparent", "klar", "clear"], &["Transparent", "Klar"]),
    (&["mehrfarbig", "bunt"], &["Mehrfarbig", "Bunt"]),
];

/// The color a text names, also "Himmelblau" and "grüne".
fn color_in(text: &str) -> Option<&'static [&'static str]> {
    // endings that also belong to other words ("Brot", "Marigold") only count as a word of their own
    let compound = ["schwarz", "weiß", "grau", "gelb", "grün", "türkis", "blau", "braun", "orange"];
    words(text).iter().find_map(|w| {
        let stem = ["er", "es", "en", "em", "e"].iter().find_map(|end| w.strip_suffix(end)).unwrap_or(w);
        let hit = |n: &str| w == n || stem == n || (compound.contains(&n) && w != "eiweiß" && (w.ends_with(n) || stem.ends_with(n)));
        COLORS.iter().find(|(names, _)| names.iter().any(|n| hit(n))).map(|(_, ebay)| *ebay)
    })
}

/// The plain name of a color value ("#1A1A1A").
fn color_of(hex: &str) -> Option<&'static [&'static str]> {
    let h = hex.trim().trim_start_matches('#');
    let part = |i: usize| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).map(|x| x as f64 / 255.0);
    let (r, g, b) = (part(0)?, part(2)?, part(4)?);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (light, range) = ((max + min) / 2.0, max - min);
    let saturation = if range == 0.0 { 0.0 } else { range / (1.0 - (2.0 * light - 1.0).abs()) };
    let hue = if range == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / range).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / range + 2.0)
    } else {
        60.0 * ((r - g) / range + 4.0)
    };
    let name = match hue {
        _ if light < 0.15 => "schwarz",
        _ if light > 0.93 => "weiß",
        _ if saturation < 0.12 => "grau",
        h if !(15.0..345.0).contains(&h) => if light > 0.72 { "rosa" } else { "rot" },
        h if h < 48.0 => if light < 0.4 { "braun" } else if light > 0.72 { "beige" } else { "orange" },
        h if h < 70.0 => if light > 0.82 { "beige" } else { "gelb" },
        h if h < 165.0 => "grün",
        h if h < 195.0 => "türkis",
        h if h < 255.0 => "blau",
        h if h < 290.0 => "lila",
        _ => "pink",
    };
    COLORS.iter().find(|(names, _)| names[0] == name).map(|(_, ebay)| *ebay)
}

/// Filaments that can be recognized in a text ("PC" and "PA" mean other things there).
const MATERIALS: &[&str] = &["PLA", "PETG", "TPU", "ABS", "ASA", "HIPS", "PVA"];

/// "PLA+" and "PLA-CF" are PLA.
fn plain_material(m: &str) -> String {
    m.trim().chars().take_while(|c| c.is_alphanumeric()).collect::<String>().to_uppercase()
}

impl Facts {
    fn materials(&self) -> Vec<String> {
        let mut list: Vec<String> = Vec::new();
        let named = self.filaments.iter().map(|f| plain_material(if f.material.is_empty() { &f.label } else { &f.material }));
        for m in named.filter(|m| !m.is_empty()) {
            if !list.contains(&m) {
                list.push(m);
            }
        }
        if list.is_empty() {
            let text = words(&self.text);
            list.extend(MATERIALS.iter().filter(|m| text.contains(&m.to_lowercase())).map(|m| m.to_string()));
        }
        list
    }

    /// The article's colors, the most used one first.
    fn colors(&self) -> Vec<&'static [&'static str]> {
        let text = self.text.to_lowercase();
        // "Farbe nach Wahl", "Wunschfarbe"
        if text.contains("farbe") && (text.contains("wahl") || text.contains("wunsch")) {
            return Vec::new();
        }
        let mut filaments: Vec<&Filament> = self.filaments.iter().filter(|f| f.grams > 0.0).collect();
        filaments.sort_by(|a, b| b.grams.total_cmp(&a.grams));
        let mut list = Vec::new();
        for c in filaments.iter().filter_map(|f| color_in(&f.label).or_else(|| color_of(&f.color))) {
            if !list.contains(&c) {
                list.push(c);
            }
        }
        if list.is_empty() {
            list.extend(color_in(&self.text));
        }
        list
    }
}

/// The value of one specific, as far as Layra knows it.
fn guess(s: &Specific, f: &Facts, text: &[String]) -> Option<String> {
    let name = s.name.to_lowercase();
    if s.is(&["EAN", "GTIN", "ISBN", "UPC", "MPN", "Herstellernummer"]) {
        // home made: there is no such number
        return s.required.then(|| NO_NUMBER.to_string());
    }
    if ["herstellungsland", "ursprungsland", "herkunftsland"].iter().any(|n| name.contains(n)) {
        return match f.country.trim().to_uppercase().as_str() {
            "DE" => s.pick(&["Deutschland"]),
            "AT" => s.pick(&["Österreich"]),
            "CH" => s.pick(&["Schweiz"]),
            _ => None,
        };
    }
    let method = ["herstellungs", "fertigungs", "produktions"].iter().find_map(|p| name.strip_prefix(p));
    if method.is_some_and(|m| ["art", "verfahren", "methode", "technik"].contains(&m)) {
        return s.pick(&["3D-Druck", "3D-gedruckt", "3D gedruckt", "3D Druck", "3D-Drucken"]);
    }
    if s.is(&["Material", "Hauptmaterial", "Materialart"]) {
        let mut found: Vec<String> = Vec::new();
        for m in f.materials() {
            // "PLA", or "Polylactid (PLA)"
            let listed = s.values.iter().find(|v| same(v, &m)).or_else(|| s.values.iter().find(|v| words(v).contains(&m.to_lowercase())));
            let plastic = || s.values.iter().find(|v| same(v, "Kunststoff")).cloned();
            if let Some(v) = listed.cloned().or_else(plastic).or_else(|| (!s.fixed).then_some(m)) {
                if !found.contains(&v) {
                    found.push(v);
                }
            }
        }
        return join(s, found);
    }
    if s.is(&["Farbe", "Farben", "Hauptfarbe", "Farbton"]) {
        let colors = f.colors();
        if colors.len() > 1 && !s.multi {
            return s.pick(&["Mehrfarbig", "Bunt"]);
        }
        return join(s, colors.iter().filter_map(|c| s.pick(c)).collect());
    }
    // a brand is a claim, only the owner makes it
    if (name.contains("marke") && !name.starts_with("kompatib")) || name.starts_with("hersteller") || name.contains("einheit") {
        return None;
    }
    // "Kabelhalter Schreibtisch" names a value of "Produktart" and one of "Raum"
    let named = s.values.iter().filter(|v| v.chars().count() >= 4 && mentions(text, v));
    named.max_by_key(|v| v.chars().count()).cloned()
}

fn join(s: &Specific, mut values: Vec<String>) -> Option<String> {
    values.truncate(if s.multi { 5 } else { 1 });
    (!values.is_empty()).then(|| values.join("|"))
}

/// Values for the specifics that follow from what Layra knows: (name, value). What the variants
/// differ in is left out.
pub fn known(list: &[Specific], f: &Facts, varies: &[String]) -> Vec<(String, String)> {
    let text = words(&f.text);
    list.iter().filter(|s| !s.varied(varies)).filter_map(|s| Some((s.name.clone(), guess(s, f, &text)?))).collect()
}

fn value_of<'a>(aspects: &'a Value, name: &str) -> Option<&'a Value> {
    aspects.as_object()?.iter().find(|(k, _)| same(k, name)).map(|(_, v)| v)
}

/// The settings hold values for every article. Drops those that this category does not have in
/// its list, unless the article itself says so.
pub fn drop_foreign(list: &[Specific], aspects: &mut Value, own: &Value) {
    let Some(map) = aspects.as_object_mut() else { return };
    map.retain(|name, v| {
        let Some(s) = list.iter().find(|s| s.fixed && same(&s.name, name)) else { return true };
        let mut given = v.as_array().into_iter().flatten().filter_map(Value::as_str);
        value_of(own, name).is_some() || given.all(|v| s.values.iter().any(|x| same(x, v)))
    });
}

/// Adds the required specifics that are missing and known.
pub fn complete(list: &[Specific], aspects: &mut Value, f: &Facts, varies: &[String]) {
    let required: Vec<Specific> = list.iter().filter(|s| s.required && value_of(aspects, &s.name).is_none()).cloned().collect();
    for (name, value) in known(&required, f, varies) {
        aspects[name] = json!(value.split('|').collect::<Vec<_>>());
    }
}

/// Required specifics without a value.
pub fn missing(list: &[Specific], aspects: &Value, varies: &[String]) -> Vec<String> {
    list.iter().filter(|s| s.required && !s.varied(varies) && value_of(aspects, &s.name).is_none()).map(|s| s.name.clone()).collect()
}

/// Brings "Name: Wert" lines in line with the category: eBay's spelling of names and values,
/// one value where only one is allowed, nothing that is not in a fixed list. Specifics the
/// category does not know stay as they are, eBay takes them, too.
pub fn fit(list: &[Specific], text: &str) -> String {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':').map(|(k, v)| (k.trim(), v.trim())).filter(|(k, v)| !k.is_empty() && !v.is_empty()) else { continue };
        let Some(s) = list.iter().find(|s| same(&s.name, name)) else {
            out.push(format!("{name}: {value}"));
            continue;
        };
        let listed = |v: &str| s.values.iter().find(|x| same(x, v)).cloned();
        let mut parts: Vec<&str> = value.split('|').collect();
        // "Schwarz, Weiß" are two values if eBay knows both
        if let ([one], true) = (&parts[..], s.multi) {
            let split: Vec<&str> = one.split(',').collect();
            if split.iter().all(|v| listed(v).is_some()) {
                parts = split;
            }
        }
        let mut values: Vec<String> = Vec::new();
        for p in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let v = listed(p).or_else(|| (!s.fixed && p.chars().count() <= s.max_len).then(|| p.to_string()));
            values.extend(v.filter(|v| !values.contains(v)));
        }
        values.truncate(if s.multi { 30 } else { 1 });
        if !values.is_empty() {
            out.push(format!("{}: {}", s.name, values.join("|")));
        }
    }
    out.join("\n")
}

/// eBay's EAN is not an item specific but a field of the product.
pub fn take_ean(aspects: &mut Value) -> Option<Value> {
    let name = aspects.as_object()?.keys().find(|k| same(k, "EAN")).cloned()?;
    aspects.as_object_mut()?.remove(&name)
}

/// An error of eBay, with the required specifics that are not there yet.
pub fn explain(e: String, missing: &[String]) -> String {
    match missing {
        [] => e,
        [one] => format!("{e}. In dieser Kategorie ist das Merkmal „{one}“ Pflicht, trage es beim Artikel ein"),
        more => format!("{e}. In dieser Kategorie sind diese Merkmale Pflicht, trage sie beim Artikel ein: {}", more.join(", ")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn spec(name: &str, flags: &str, values: &[&str]) -> Specific {
        Specific {
            name: name.into(),
            required: flags.contains('r'),
            multi: flags.contains('m'),
            fixed: flags.contains('f'),
            max_len: 65,
            values: values.iter().map(|v| v.to_string()).collect(),
            ..Default::default()
        }
    }

    fn filament(label: &str, material: &str, color: &str, grams: f64) -> Filament {
        Filament { label: label.into(), material: material.into(), color: color.into(), grams, price_per_kg: 20.0 }
    }

    #[test]
    fn fills_in_what_layra_knows() {
        let list = [
            spec("Marke", "r", &["Bosch", "Markenlos"]),
            spec("Produktart", "rf", &["Halter", "Kabelhalter", "Vase"]),
            spec("Material", "m", &["Holz", "Kunststoff", "Metall"]),
            spec("Farbe", "", &["Schwarz", "Weiß", "Mehrfarbig"]),
            spec("Herstellungsland und -region", "f", &["Deutschland", "China"]),
            spec("Herstellungsverfahren", "", &[]),
            spec("Herstellungsjahr", "", &["2026"]),
            spec("Kompatible Marke", "", &["Für Bosch", "Für Makita"]),
            spec("EAN", "r", &[]),
            spec("Herstellernummer", "", &[]),
            spec("Stil", "", &["Modern"]),
        ];
        let f = Facts { text: "Kabelhalter für Bosch\nPLA".into(), filaments: vec![filament("PLA Tiefschwarz", "PLA+", "#101010", 20.0)], country: "de".into() };
        let of = |f: &Facts, varies: &[String]| known(&list, f, varies).into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
        assert_eq!(
            of(&f, &[]),
            "Produktart=Kabelhalter Material=Kunststoff Farbe=Schwarz Herstellungsland und -region=Deutschland Herstellungsverfahren=3D-Druck Kompatible Marke=Für Bosch EAN=Nicht zutreffend"
        );
        // two colors, or the color is up to the buyer or the variants
        let two = Facts { filaments: vec![filament("", "PLA", "#FFFFFF", 5.0), filament("", "PLA", "#000000", 20.0)], ..f.clone() };
        assert!(of(&two, &[]).contains("Farbe=Mehrfarbig"));
        assert!(!of(&f, &["farbe".into()]).contains("Farbe="));
        assert!(!of(&Facts { text: "Vase, Farbe nach Wahl".into(), ..f.clone() }, &[]).contains("Farbe="));

        // "Produktart" from the settings is for custom prints, this category knows other ones
        let general = json!({ "Produktart": ["Ersatzteil"], "Marke": ["Markenlos"], "Maße": ["10 cm"] });
        let drop = |own: Value| {
            let mut a = general.clone();
            drop_foreign(&list, &mut a, &own);
            a
        };
        assert_eq!(drop(json!({})), json!({ "Marke": ["Markenlos"], "Maße": ["10 cm"] }));
        assert_eq!(drop(json!({ "produktart": ["Ersatzteil"] })), general);

        // only what is required and missing goes into an offer by itself
        let mut a = json!({ "marke": ["Markenlos"] });
        complete(&list, &mut a, &f, &[]);
        assert_eq!(a, json!({ "marke": ["Markenlos"], "Produktart": ["Kabelhalter"], "EAN": ["Nicht zutreffend"] }));
        assert_eq!((take_ean(&mut a), take_ean(&mut a)), (Some(json!(["Nicht zutreffend"])), None));
        assert_eq!(missing(&list, &json!({ "Marke": ["x"] }), &["Produktart".into()]), ["EAN"]);
        assert!(explain("eBay: nein".into(), &["Produktart".into()]).contains("„Produktart“ Pflicht"));
    }

    #[test]
    fn colors_and_materials_have_plain_names() {
        let name = |t: &str| color_in(t).map_or("", |c| c[0]);
        assert_eq!([name("Matte Black"), name("Himmelblau"), name("grüne Vase"), name("Brotdose"), name("Brot rot")], ["Schwarz", "Blau", "Grün", "", "Rot"]);
        let hex = |h: &str| color_of(h).map_or("", |c| c[0]);
        assert_eq!([hex("#1A1A1A"), hex("#FFFFFF"), hex("#808080"), hex("#FF8000"), hex("#0050C0FF"), hex("#6B4423")], ["Schwarz", "Weiß", "Grau", "Orange", "Blau", "Braun"]);
        assert_eq!([hex("#D01010"), hex("#F5DD10"), hex("#10A040"), hex("nix")], ["Rot", "Gelb", "Grün", ""]);
        let list = [spec("Material", "m", &["Polylactid (PLA)", "Kunststoff"]), spec("Hauptmaterial", "", &[])];
        let f = Facts { text: "Halter, PETG und PLA".into(), ..Default::default() };
        assert_eq!(known(&list, &f, &[]), [("Material".into(), "Polylactid (PLA)|Kunststoff".into()), ("Hauptmaterial".to_string(), "PLA".to_string())]);
    }

    #[test]
    fn lines_follow_the_category() {
        let list = [spec("Farbe", "m", &["Schwarz", "Weiß"]), spec("Produktart", "f", &["Halter", "Vase"]), spec("Stil", "", &["Modern"])];
        assert_eq!(
            fit(&list, "farbe: schwarz, weiß\nProduktart: halter|Vase\nStil: retro\nMaße: 10,5 cm\nLeer:\nkein Merkmal"),
            "Farbe: Schwarz|Weiß\nProduktart: Halter\nStil: retro\nMaße: 10,5 cm"
        );
        assert_eq!(fit(&list, "Produktart: Kiste\nFarbe: Schwarz, matt"), "Farbe: Schwarz, matt");
    }

    /// Answers of eBay's category API for the tests of other modules, too.
    pub(crate) fn mock(path: &str, query: &str) -> Option<Value> {
        let path = path.strip_prefix(BASE)?;
        let category = |id: &str, name: &str| json!({ "categoryId": id, "categoryName": name });
        Some(match path.rsplit('/').next()? {
            "get_default_category_tree_id" => json!({ "categoryTreeId": "77" }),
            "get_category_suggestions" => json!({ "categorySuggestions": [{
                "category": category("111", "Kabelhalter"),
                "categoryTreeNodeAncestors": [
                    { "categoryId": "2", "categoryName": "Schreibtisch", "categoryTreeNodeLevel": 2 },
                    { "categoryId": "1", "categoryName": "Büro", "categoryTreeNodeLevel": 1 }
                ]
            }] }),
            "get_category_subtree" if query.ends_with("=5") => json!({ "categorySubtreeNode": {
                "category": category("5", "Büro"), "childCategoryTreeNodes": [{}]
            } }),
            "get_category_subtree" => json!({ "categorySubtreeNode": { "category": category("29511", "Sonstige"), "leafCategoryTreeNode": true } }),
            _ => json!({ "aspects": [
                { "localizedAspectName": "Farbe", "aspectConstraint": { "aspectUsage": "RECOMMENDED", "aspectMode": "FREE_TEXT", "itemToAspectCardinality": "MULTI" }, "aspectValues": [{ "localizedValue": "Schwarz" }] },
                { "localizedAspectName": "Stil", "aspectConstraint": { "aspectUsage": "OPTIONAL", "expectedRequiredByDate": "2027-03-01T00:00:00.000Z" } },
                { "localizedAspectName": "Produktart", "aspectConstraint": { "aspectRequired": true, "aspectMode": "SELECTION_ONLY" }, "aspectValues": [{ "localizedValue": "Halter" }] }
            ] }),
        })
    }

    #[tokio::test]
    async fn asks_ebay_once() {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = calls.clone();
        let app = axum::Router::new().fallback(move |u: axum::http::Uri, h: axum::http::HeaderMap, body: String| {
            let q = u.query().unwrap_or("").to_string();
            log.lock().unwrap().push(format!("{}?{q}", u.path()));
            let v = if u.path().ends_with("/token") {
                assert!(body.starts_with("grant_type=client_credentials"), "{body}");
                json!({ "access_token": "app", "expires_in": 7200 })
            } else {
                assert_eq!(h["authorization"], "Bearer app");
                mock(u.path(), &q).unwrap()
            };
            async move { axum::Json(v) }
        });
        let _guard = crate::ebay::TEST_LOCK.lock().await;
        let lis = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_EBAY_API", format!("http://{}", lis.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(lis, app).await.unwrap() });
        crate::ebay::clear_token_for_tests();
        let db = Db::open_memory();
        assert!(search(&db, "Halter").await.unwrap_err().contains("App ID"));
        // the keys are enough, no account is connected
        db.write_ebay(&crate::ebay::EbaySettings { client_id: "app".into(), client_secret: "sec".into(), ..Default::default() }).unwrap();

        let found = search(&db, " Kabelhalter  Schreibtisch ").await.unwrap();
        assert_eq!((found[0].id.as_str(), found[0].path.as_str()), ("111", "Büro › Schreibtisch › Kabelhalter"));
        assert_eq!(search(&db, "kabelhalter schreibtisch").await.unwrap(), found);
        assert_eq!(category(&db, "111").await.unwrap(), found[0]);
        assert_eq!(category(&db, "29511").await.unwrap().name, "Sonstige");
        assert!(category(&db, "5").await.unwrap_err().contains("Unterkategorien"));
        assert!(category(&db, "1 or 2").await.is_err());
        let list = specifics(&db, "111").await.unwrap();
        assert_eq!(list.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Produktart", "Stil", "Farbe"]);
        assert_eq!((list[0].required, list[0].fixed, list[1].required_from.as_str(), list[2].multi), (true, true, "2027-03-01", true));
        specifics(&db, "111").await.unwrap();

        let calls = calls.lock().unwrap().clone();
        let count = |p: &str| calls.iter().filter(|c| c.contains(p)).count();
        assert_eq!((count("/token"), count("tree_id"), count("suggestions"), count("subtree"), count("aspects")), (1, 1, 1, 2, 1), "{calls:#?}");
        assert!(calls.iter().any(|c| c.ends_with("/category_tree/77/get_category_suggestions?q=Kabelhalter%20Schreibtisch")));
        std::env::remove_var("LAYRA_EBAY_API");
    }
}
