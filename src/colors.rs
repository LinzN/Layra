//! Filament colors: the list to choose from and the comparison of the color a printer or slicer
//! reports with the color of a spool.
//!
//! Printers often report a preset from their touchscreen ("#0000FF"), while the spool has the
//! real shade ("Blau", #1E5BD8). Shades of the same basic color are compared, so blue finds the
//! blue spool, but dark red never the brown one.

use crate::db::{color_distance, normalize_color};
use serde_json::{json, Value};

/// Colors of different basic colors only match if they are nearly the same.
pub const NEAR: f64 = 60.0;
/// Shades of one basic color that are further apart are different colors.
const FAR: f64 = 300.0;

/// Common colors: name and shade.
const COMMON: [(&str, &str); 25] = [
    ("Schwarz", "#000000"),
    ("Weiß", "#FFFFFF"),
    ("Grau", "#808080"),
    ("Hellgrau", "#C8C8C8"),
    ("Dunkelgrau", "#4D4D4D"),
    ("Silber", "#B0B5B9"),
    ("Rot", "#E02020"),
    ("Dunkelrot", "#8B1A1A"),
    ("Orange", "#FF7A00"),
    ("Gelb", "#FFD500"),
    ("Gold", "#D9AE3C"),
    ("Beige", "#E8DBB7"),
    ("Braun", "#7A4A21"),
    ("Hellgrün", "#7ED957"),
    ("Grün", "#1FA84A"),
    ("Dunkelgrün", "#1E5631"),
    ("Türkis", "#00B5AD"),
    ("Hellblau", "#6EC1FF"),
    ("Blau", "#1E5BD8"),
    ("Dunkelblau", "#0B2A6B"),
    ("Lila", "#7B3FC4"),
    ("Flieder", "#B9A0DC"),
    ("Pink", "#FF4FA3"),
    ("Rosa", "#F7B6CF"),
    ("Transparent", "#F4F4F4"),
];

/// Other names of common colors.
const ALIASES: [(&str, &str); 22] = [
    ("black", "Schwarz"),
    ("white", "Weiß"),
    ("weiss", "Weiß"),
    ("gray", "Grau"),
    ("grey", "Grau"),
    ("silver", "Silber"),
    ("red", "Rot"),
    ("yellow", "Gelb"),
    ("brown", "Braun"),
    ("green", "Grün"),
    ("gruen", "Grün"),
    ("turquoise", "Türkis"),
    ("tuerkis", "Türkis"),
    ("blue", "Blau"),
    ("purple", "Lila"),
    ("violett", "Lila"),
    ("violet", "Lila"),
    ("natur", "Transparent"),
    ("clear", "Transparent"),
    ("light gray", "Hellgrau"),
    ("dark gray", "Dunkelgrau"),
    ("dark blue", "Dunkelblau"),
];

/// Material, variant and the colors (name, shade).
type Line = (&'static str, &'static str, &'static [(&'static str, &'static str)]);

/// Single color filaments of Bambu Lab, from the "Filament Hex Code Table" of each product in
/// their store (December 2026).
#[rustfmt::skip]
const BAMBU: &[Line] = &[
    ("PLA", "Basic", &[
        ("Jade White", "#FFFFFF"),
        ("Magenta", "#EC008C"),
        ("Gold", "#E4BD68"),
        ("Mistletoe Green", "#3F8E43"),
        ("Red", "#C12E1F"),
        ("Purple", "#5E43B7"),
        ("Beige", "#F7E6DE"),
        ("Pink", "#F55A74"),
        ("Sunflower Yellow", "#FEC600"),
        ("Bronze", "#847D48"),
        ("Turquoise", "#00B1B7"),
        ("Indigo Purple", "#482960"),
        ("Light Gray", "#D1D3D5"),
        ("Hot Pink", "#F5547C"),
        ("Yellow", "#F4EE2A"),
        ("Cocoa Brown", "#6F5034"),
        ("Cyan", "#0086D6"),
        ("Blue Grey", "#5B6579"),
        ("Silver", "#A6A9AA"),
        ("Orange", "#FF6A13"),
        ("Bright Green", "#BECF00"),
        ("Brown", "#9D432C"),
        ("Blue", "#0A2989"),
        ("Dark Gray", "#545454"),
        ("Gray", "#8E9089"),
        ("Pumpkin Orange", "#FF9016"),
        ("Bambu Green", "#00AE42"),
        ("Maroon Red", "#9D2235"),
        ("Cobalt Blue", "#0056B8"),
        ("Black", "#000000"),
    ]),
    ("PLA", "Matte", &[
        ("Ivory White", "#FFFFFF"),
        ("Bone White", "#CBC6B8"),
        ("Desert Tan", "#E8DBB7"),
        ("Latte Brown", "#D3B7A7"),
        ("Caramel", "#AE835B"),
        ("Terracotta", "#B15533"),
        ("Dark Brown", "#7D6556"),
        ("Dark Chocolate", "#4D3324"),
        ("Lilac Purple", "#AE96D4"),
        ("Sakura Pink", "#E8AFCF"),
        ("Mandarin Orange", "#F99963"),
        ("Lemon Yellow", "#F7D959"),
        ("Plum", "#950051"),
        ("Scarlet Red", "#DE4343"),
        ("Dark Red", "#BB3D43"),
        ("Dark Green", "#68724D"),
        ("Grass Green", "#61C680"),
        ("Apple Green", "#C2E189"),
        ("Ice Blue", "#A3D8E1"),
        ("Sky Blue", "#56B7E6"),
        ("Marine Blue", "#0078BF"),
        ("Dark Blue", "#042F56"),
        ("Ash Gray", "#9B9EA0"),
        ("Nardo Gray", "#757575"),
        ("Charcoal", "#000000"),
    ]),
    ("PLA", "Silk+", &[
        ("White", "#FFFFFF"),
        ("Silver", "#C8C8C8"),
        ("Champagne", "#F3CFB2"),
        ("Pink", "#F7ADA6"),
        ("Rose Gold", "#BA9594"),
        ("Candy Red", "#D02727"),
        ("Gold", "#F4A925"),
        ("Mint", "#96DCB9"),
        ("Candy Green", "#018814"),
        ("Baby Blue", "#A8C6EE"),
        ("Blue", "#008BDA"),
        ("Purple", "#8671CB"),
        ("Titan Gray", "#5F6367"),
    ]),
    ("PLA", "Tough+", &[
        ("White", "#FFFFFF"),
        ("Gray", "#AFB1AE"),
        ("Black", "#000000"),
        ("Silver", "#959698"),
        ("Yellow", "#F4D53F"),
        ("Cyan", "#009BD8"),
        ("Orange", "#DC3A27"),
    ]),
    ("PLA", "Pure", &[
        ("Pure White", "#FFFFFF"),
        ("Absolute Black", "#000000"),
        ("Baby Blue", "#A4DBE8"),
        ("Milky Pink", "#F7CED7"),
        ("Apricot", "#FFB673"),
    ]),
    ("PLA", "Translucent", &[
        ("Teal", "#009FA1"),
        ("Light Jade", "#96D8AF"),
        ("Blue", "#0047BB"),
        ("Mellow Yellow", "#F5DBAB"),
        ("Purple", "#8344B0"),
        ("Cherry Pink", "#F5B6CD"),
        ("Orange", "#F74E02"),
        ("Ice Blue", "#B8CDE9"),
        ("Red", "#B50011"),
        ("Lavender", "#B8ACD6"),
    ]),
    ("PLA", "Metal", &[
        ("Iridium Gold Metallic", "#B39B84"),
        ("Copper Brown Metallic", "#AA6443"),
        ("Oxide Green Metallic", "#1D7C6A"),
        ("Cobalt Blue Metallic", "#39699E"),
        ("Iron Gray Metallic", "#43403D"),
    ]),
    ("PLA", "Sparkle", &[
        ("Classic Gold Sparkle", "#CEA629"),
        ("Slate Gray Sparkle", "#8E9089"),
        ("Crimson Red Sparkle", "#792B36"),
        ("Royal Purple Sparkle", "#483D8B"),
        ("Alpine Green Sparkle", "#3F5443"),
        ("Onyx Black Sparkle", "#2D2B28"),
    ]),
    ("PLA", "Galaxy", &[
        ("Brown", "#684A43"),
        ("Green", "#3B665E"),
        ("Nebulae", "#424379"),
        ("Purple", "#594177"),
    ]),
    ("PLA", "Glow", &[
        ("Glow Green", "#A1FFAC"),
        ("Glow Yellow", "#F8FF80"),
        ("Glow Pink", "#F17B8F"),
        ("Glow Blue", "#7AC0E9"),
        ("Glow Orange", "#FF9D5B"),
    ]),
    ("PLA", "Marble", &[
        ("White Marble", "#F7F3F0"),
        ("Red Granite", "#AD4E38"),
    ]),
    ("PLA", "Wood", &[
        ("White Oak", "#D6CCA3"),
        ("Ochre Yellow", "#C98935"),
        ("Clay Brown", "#995F11"),
        ("Classic Birch", "#918669"),
        ("Rosewood", "#4C241C"),
        ("Black Walnut", "#4F3F24"),
    ]),
    ("PLA", "Palette", &[
        ("Magenta", "#E24585"),
        ("Cyan", "#0090DA"),
        ("Yellow", "#FCE300"),
        ("Key", "#000000"),
        ("White", "#FFFFFF"),
    ]),
    ("PLA-CF", "", &[
        ("Burgundy Red", "#951E23"),
        ("Iris Purple", "#69398E"),
        ("Matcha Green", "#5C9748"),
        ("Jeans Blue", "#6E88BC"),
        ("Royal Blue", "#2842AD"),
        ("Lava Gray", "#4D5054"),
        ("Black", "#000000"),
    ]),
    ("PETG", "Basic", &[
        ("Red", "#D6001C"),
        ("Orange", "#FF671F"),
        ("Yellow", "#FCE300"),
        ("Reflex Blue", "#001489"),
        ("Navy Blue", "#0086D6"),
        ("Misty Blue", "#688197"),
        ("Green", "#009639"),
        ("Pine Green", "#034638"),
        ("Dark Brown", "#4F2C1D"),
        ("Dark Beige", "#DBC8B6"),
        ("Black", "#000000"),
        ("Gray", "#7F7E83"),
        ("White", "#FFFFFF"),
    ]),
    ("PETG", "HF", &[
        ("White", "#FFFFFF"),
        ("Cream", "#F9DFB9"),
        ("Yellow", "#FFD00B"),
        ("Orange", "#F75403"),
        ("Red", "#EB3A3A"),
        ("Lime Green", "#6EE53C"),
        ("Green", "#00AE42"),
        ("Forest Green", "#39541A"),
        ("Lake Blue", "#1F79E5"),
        ("Blue", "#002E96"),
        ("Peanut Brown", "#875718"),
        ("Gray", "#ADB1B2"),
        ("Dark Gray", "#515151"),
        ("Black", "#000000"),
    ]),
    ("PETG", "Translucent", &[
        ("Translucent Pink", "#F9C1BD"),
        ("Translucent Purple", "#D6ABFF"),
        ("Translucent Orange", "#FF911A"),
        ("Translucent Brown", "#C9A381"),
        ("Translucent Teal", "#77EDD7"),
        ("Translucent Light Blue", "#61B0FF"),
        ("Translucent Olive", "#748C45"),
        ("Translucent Gray", "#8E8E8E"),
    ]),
    ("PETG-CF", "", &[
        ("Brick Red", "#9F332A"),
        ("Violet Purple", "#583061"),
        ("Indigo Blue", "#324585"),
        ("Malachite Green", "#16B08E"),
        ("Black", "#000000"),
        ("Titan Gray", "#565656"),
    ]),
    ("ABS", "", &[
        ("White", "#FFFFFF"),
        ("Desert Tan", "#E8DBB7"),
        ("Bambu Green", "#00AE42"),
        ("Olive", "#789D4A"),
        ("Azure", "#489FDF"),
        ("Navy Blue", "#0C2340"),
        ("Blue", "#0A2CA5"),
        ("Tangerine Yellow", "#FFC72C"),
        ("Orange", "#FF6A13"),
        ("Red", "#D32941"),
        ("Purple", "#AF1685"),
        ("Silver", "#87909A"),
        ("Black", "#000000"),
    ]),
    ("ABS-GF", "", &[
        ("White", "#FFFFFF"),
        ("Gray", "#C6C6C6"),
        ("Orange", "#F48438"),
        ("Red", "#E83100"),
        ("Blue", "#0C3B95"),
        ("Black", "#000000"),
    ]),
    ("ASA", "", &[
        ("White", "#FFFAF2"),
        ("Gray", "#8A949E"),
        ("Red", "#E02928"),
        ("Green", "#00A6A0"),
        ("Blue", "#2140B4"),
        ("Black", "#000000"),
    ]),
    ("PC", "", &[
        ("White", "#FFFFFF"),
        ("Transparent", "#FFFFFF"),
        ("Clear Black", "#686865"),
        ("Black", "#000000"),
    ]),
    ("PC", "FR", &[
        ("White", "#FFFFFF"),
        ("Gray", "#A8A8AA"),
        ("Black", "#000000"),
    ]),
    ("PA6-GF", "", &[
        ("White", "#EAEAE4"),
        ("Blue", "#75AED8"),
        ("Orange", "#FF4800"),
        ("Brown", "#5B492F"),
        ("Yellow", "#FFCE00"),
        ("Lime", "#C5ED48"),
        ("Gray", "#353533"),
        ("Black", "#000000"),
    ]),
    ("TPU", "for AMS", &[
        ("White", "#FFFFFF"),
        ("Gray", "#939393"),
        ("Yellow", "#F9EF41"),
        ("Neon Green", "#90FF1A"),
        ("Red", "#ED0000"),
        ("Blue", "#5898DD"),
        ("Black", "#000000"),
    ]),
    ("TPU", "95A HF", &[
        ("White", "#FFFFFF"),
        ("Gray", "#898D8D"),
        ("Yellow", "#F3E600"),
        ("Blue", "#0072CE"),
        ("Red", "#C8102E"),
        ("Black", "#101820"),
    ]),
    ("TPU", "85A", &[
        ("Black", "#000000"),
        ("Light Cyan", "#C3E2D6"),
        ("Neon Orange", "#F68B1B"),
        ("Rose Beige", "#F3CFB2"),
        ("Lime Green", "#CDEA80"),
    ]),
];

/// Shade of a common color name in German or English.
pub fn shade_of(name: &str) -> Option<&'static str> {
    let name = name.trim().to_lowercase();
    let name = ALIASES.iter().find(|(a, _)| *a == name).map_or(name, |(_, n)| n.to_lowercase());
    COMMON.iter().find(|(n, _)| n.to_lowercase() == name).map(|(_, h)| *h)
}

/// The common color a text names ("Cover black version" → "Schwarz"), if it is exactly one.
pub fn named_in(text: &str) -> Option<&'static str> {
    let mut found = None;
    for word in text.split(|c: char| !c.is_alphanumeric()).map(str::to_lowercase) {
        let common = COMMON.iter().map(|c| c.0).find(|n| n.to_lowercase() == word);
        let Some(name) = common.or_else(|| ALIASES.iter().find(|a| a.0.to_lowercase() == word).map(|a| a.1)) else { continue };
        if found.is_some_and(|f| f != name) {
            return None;
        }
        found = Some(name);
    }
    found
}

/// Basic color of a shade.
pub fn family(hex: &str) -> &'static str {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0);
    let [r, g, b] = [16, 8, 0].map(|s| f64::from((v >> s) & 255) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let (light, d) = (max, max - min);
    let sat = if max > 0.0 { d / max } else { 0.0 };
    let hue = if d == 0.0 {
        0.0
    } else if max == r {
        (60.0 * (g - b) / d).rem_euclid(360.0)
    } else if max == g {
        60.0 * (b - r) / d + 120.0
    } else {
        60.0 * (r - g) / d + 240.0
    };
    let warm = (14.0..56.0).contains(&hue);
    match () {
        () if light < 0.22 => "Schwarz",
        () if warm && light > 0.7 && (0.08..0.42).contains(&sat) => "Beige",
        () if sat < 0.15 && light > 0.88 => "Weiß",
        () if sat < 0.18 => "Grau",
        () if (8.0..56.0).contains(&hue) && light <= 0.72 => "Braun",
        () if !(14.0..345.0).contains(&hue) => {
            if sat < 0.55 && light > 0.75 { "Pink" } else { "Rot" }
        }
        () if hue < 38.0 => "Orange",
        () if hue < 68.0 => "Gelb",
        () if hue < 165.0 => "Grün",
        () if hue < 192.0 => "Türkis",
        () if hue < 252.0 => "Blau",
        () if hue < 300.0 => "Lila",
        () => "Pink",
    }
}

/// How far a reported color ("#RRGGBB") is from that of a spool, `f64::MAX` if it is another one.
/// A spool named "Rot" is red even if its shade was never set.
pub fn distance(name: &str, hex: &str, reported: &str) -> f64 {
    let hex = normalize_color(hex);
    let exact = hex.as_deref().is_some_and(|h| color_distance(h, reported) <= 1.0);
    let named = shade_of(name);
    let shade = match (hex, named) {
        _ if exact => return 0.0,
        (Some(h), Some(n)) if family(&h) == family(n) => h,
        (_, Some(n)) => n.to_string(),
        (Some(h), None) => h,
        (None, None) => return f64::MAX,
    };
    let d = color_distance(&shade, reported);
    if d <= NEAR || (d <= FAR && family(&shade) == family(reported)) { d } else { f64::MAX }
}

/// The colors to choose from, for the web interface.
pub fn list() -> Value {
    let colors = |l: &[(&str, &str)]| -> Vec<Value> { l.iter().map(|(n, h)| json!({ "name": n, "hex": h, "family": family(h) })).collect() };
    let mut out = vec![json!({ "vendor": "", "material": "", "subtype": "", "colors": colors(&COMMON) })];
    out.extend(BAMBU.iter().map(|(m, s, l)| json!({ "vendor": "Bambu Lab", "material": m, "subtype": s, "colors": colors(l) })));
    Value::Array(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_complete() {
        for (n, h) in COMMON.iter().chain(BAMBU.iter().flat_map(|l| l.2)) {
            assert_eq!(normalize_color(h).as_deref(), Some(*h), "{n}");
        }
        for (a, n) in ALIASES {
            assert!(COMMON.iter().any(|(c, _)| *c == n), "{a}");
        }
        assert_eq!(list().as_array().unwrap().len(), BAMBU.len() + 1);
    }

    #[test]
    fn basic_colors() {
        for n in ["Schwarz", "Weiß", "Grau", "Rot", "Orange", "Gelb", "Beige", "Braun", "Grün", "Türkis", "Blau", "Lila", "Pink"] {
            assert_eq!(family(shade_of(n).unwrap()), n);
        }
        for (h, f) in [("#FF0000", "Rot"), ("#0A2989", "Blau"), ("#00AE42", "Grün"), ("#9D432C", "Braun"), ("#042F56", "Blau"), ("#8E9089", "Grau"), ("#101820", "Schwarz"), ("#F7D959", "Gelb"), ("#FFFAF2", "Weiß")] {
            assert_eq!(family(h), f, "{h}");
        }
    }

    #[test]
    fn presets_find_the_real_shade() {
        let fits = |name: &str, hex: &str, reported: &str| distance(name, hex, reported) < f64::MAX;
        assert!(fits("Blue", "#0A2989", "#0000FF") && fits("Bambu Green", "#00AE42", "#00FF00") && fits("Rot", "#FF3B30", "#FF0000"));
        // similar shades of another color
        assert!(!fits("Brown", "#9D432C", "#BB3D43") && !fits("Orange", "#FF8C00", "#FF0000") && !fits("Grau", "#808080", "#000000"));
        // the name counts if the shade was left on white
        assert!(fits("Rot", "#FFFFFF", "#FF0000") && !fits("Rot", "#FFFFFF", "#FAFAFA"));
        assert_eq!(distance("Rot", "#FFFFFF", "#FFFFFF"), 0.0);
    }
}
