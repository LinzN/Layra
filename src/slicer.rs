//! Print time and filament from a sliced file: G-code of Snapmaker Orca, Orca, Bambu Studio,
//! PrusaSlicer and Cura, or a project (3MF) that was saved after slicing.

use crate::calc::mm_to_grams;
use crate::db::Spool;
use crate::item_calc::ItemCalc;
use crate::preview::{attr, Ev, Xml};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Largest G-code and settings file read from a 3MF.
const MAX_GCODE: usize = 200 * 1024 * 1024;
const MAX_INFO: usize = 8 * 1024 * 1024;
/// Used when the file gives only the length of the filament.
const DIAMETER: f64 = 1.75;
const DENSITY: f64 = 1.24;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Filament {
    /// Number of the filament in the slicer, from 1 (0 = unknown).
    pub slot: usize,
    pub material: String,
    /// "#RRGGBB", empty if unknown.
    pub color: String,
    pub grams: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Sliced {
    pub seconds: f64,
    pub filaments: Vec<Filament>,
    pub plates: usize,
    /// How many pieces of the same model are on the plates, if the file says so.
    pub pieces: Option<usize>,
    pub printer: String,
    pub layer_height: f64,
}

impl Sliced {
    pub fn grams(&self) -> f64 {
        self.filaments.iter().map(|f| f.grams).sum()
    }
}

/// Whether the name is one a slicer gives to its output (a 3MF may be sliced or not).
pub fn may_be_sliced(name: &str) -> bool {
    let n = name.to_lowercase();
    [".gcode", ".gco", ".3mf"].iter().any(|e| n.ends_with(e))
}

/// Plain G-code. Layra keeps only its values: such a file easily has 100 MB.
pub fn is_gcode(name: &str) -> bool {
    let n = name.to_lowercase();
    n.ends_with(".gcode") || n.ends_with(".gco")
}

/// Reads the values of a sliced file. None if there are none, e.g. a project that was not sliced.
pub fn read(name: &str, data: &[u8]) -> Option<Sliced> {
    let s = if data.starts_with(b"PK") {
        project(data)?
    } else if may_be_sliced(name) {
        gcode(data)
    } else {
        return None;
    };
    (s.seconds > 0.0 || s.grams() > 0.0).then_some(s)
}

/// "1d 2h 3m 4s" → seconds
fn duration(text: &str) -> Option<f64> {
    let (mut total, mut num, mut any) = (0.0, String::new(), false);
    for c in text.trim().chars() {
        let unit = match c {
            '0'..='9' | '.' => {
                num.push(c);
                continue;
            }
            ' ' => continue,
            'd' => 86_400.0,
            'h' => 3600.0,
            'm' => 60.0,
            's' => 1.0,
            _ => break,
        };
        total += number(&num)? * unit;
        num.clear();
        any = true;
    }
    any.then_some(total)
}

/// A length, weight or time. "NaN" and "inf" are numbers for Rust, but not here.
fn number(text: &str) -> Option<f64> {
    text.trim().parse().ok().filter(|n: &f64| n.is_finite() && *n >= 0.0)
}

fn numbers(text: &str) -> Vec<f64> {
    text.split([',', ';']).filter_map(|v| number(v.trim().trim_end_matches(['g', 'm']))).collect()
}

fn list(text: &str) -> Vec<String> {
    text.split(';').map(|v| v.trim().trim_matches('"').to_string()).collect()
}

/// "#ff0000FF" → "#FF0000"
fn color(text: &str) -> String {
    let h: String = text.trim().trim_start_matches('#').chars().take(6).collect();
    if h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{}", h.to_uppercase())
    } else {
        String::new()
    }
}

/// Counts equal pieces from the object names of the slicer ("Halter.stl_id_0_copy_1"). None if
/// different parts are on the plate: then it is one set.
fn pieces<'a>(names: impl Iterator<Item = &'a str>) -> Option<usize> {
    let all: BTreeSet<&str> = names.collect();
    let base = |n: &'a str| n.split("_id_").next().unwrap_or(n);
    let first = base(all.iter().next()?);
    all.iter().all(|n| base(n) == first).then_some(all.len())
}

/// The comments of a G-code file, what slicers write at its start or end.
fn gcode(data: &[u8]) -> Sliced {
    let mut out = Sliced { plates: 1, ..Default::default() };
    let (mut grams, mut mm, mut total_g) = (Vec::new(), Vec::new(), 0.0);
    let (mut types, mut colors) = (Vec::new(), Vec::new());
    let mut tools: BTreeSet<usize> = BTreeSet::new();
    let mut objects: BTreeSet<String> = BTreeSet::new();
    for line in data.split(|b| *b == b'\n') {
        match line.first() {
            Some(b'T') => {
                // "T1": change to tool 1
                let digits = line[1..].iter().take_while(|b| b.is_ascii_digit()).count();
                if (1..=2).contains(&digits) && line.get(1 + digits).is_none_or(|b| b.is_ascii_whitespace() || *b == b';') {
                    tools.extend(std::str::from_utf8(&line[1..1 + digits]).ok().and_then(|t| t.parse::<usize>().ok()));
                }
                continue;
            }
            Some(b'E') if line.starts_with(b"EXCLUDE_OBJECT_DEFINE") => {
                let text = String::from_utf8_lossy(line);
                if let Some(n) = text.split("NAME=").nth(1).and_then(|t| t.split_whitespace().next()) {
                    objects.insert(n.trim_matches(['\'', '"']).to_string());
                }
                continue;
            }
            Some(b';') if line.len() < 20_000 => {}
            _ => continue,
        }
        let text = String::from_utf8_lossy(&line[1..]);
        let text = text.trim();
        // "key = value" (settings and statistics), else "key: value; key: value" (Bambu, Cura)
        let pairs: Vec<(&str, &str)> = match text.split_once(" = ") {
            Some(p) => vec![p],
            None => text.split(';').filter_map(|p| p.split_once(':')).collect(),
        };
        for (key, value) in pairs {
            let (key, value) = (key.trim().to_lowercase(), value.trim());
            match key.as_str() {
                "filament used [g]" | "total filament weight [g]" => grams = numbers(value),
                "filament used [mm]" | "total filament length [mm]" => mm = numbers(value),
                "total filament used [g]" => total_g = numbers(value).first().copied().unwrap_or(0.0),
                // Cura: "1.23m, 0.5m"
                "filament used" if value.contains('m') => mm = numbers(value).iter().map(|m| m * 1000.0).collect(),
                "estimated printing time (normal mode)" | "total estimated time" => out.seconds = duration(value).unwrap_or(out.seconds),
                "model printing time" if out.seconds == 0.0 => out.seconds = duration(value).unwrap_or(0.0),
                "time" if out.seconds == 0.0 => out.seconds = number(value).unwrap_or(0.0),
                "filament_type" => types = list(value),
                "filament_colour" | "filament_color" => colors = list(value),
                "extruder_colour" if colors.is_empty() => colors = list(value),
                "printer_model" => out.printer = value.chars().take(80).collect(),
                "layer_height" | "layer height" => out.layer_height = number(value).unwrap_or(out.layer_height),
                _ => {}
            }
        }
    }
    if grams.iter().sum::<f64>() <= 0.0 {
        grams = mm.iter().map(|v| mm_to_grams(*v, DIAMETER, DENSITY)).collect();
    }
    if grams.iter().sum::<f64>() <= 0.0 && total_g > 0.0 {
        grams = vec![total_g];
    }
    // the slicer lists only the filaments in use: their numbers are those of the tool changes
    let tools: Vec<usize> = tools.into_iter().collect();
    let known = grams.len() == types.len().max(colors.len());
    for (i, g) in grams.iter().enumerate().filter(|(_, g)| **g > 0.0) {
        let slot = if known { Some(i) } else { (tools.len() == grams.len()).then(|| tools[i]) };
        let same = |l: &[String]| l.first().filter(|f| l.iter().all(|x| x == *f)).cloned();
        let of = |l: &[String]| slot.and_then(|s| l.get(s).cloned()).or_else(|| same(l)).unwrap_or_default();
        out.filaments.push(Filament { slot: slot.map_or(0, |s| s + 1), material: of(&types), color: color(&of(&colors)), grams: *g });
    }
    out.pieces = pieces(objects.iter().map(String::as_str));
    out
}

/// A 3MF: Bambu Studio, Orca and Snapmaker Orca keep the result of slicing in slice_info.config.
fn project(data: &[u8]) -> Option<Sliced> {
    let mut zip = crate::zip::Reader::new(data, MAX_GCODE).ok()?;
    let info = zip.read("Metadata/slice_info.config", MAX_INFO).ok().flatten().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    let mut out = Sliced::default();
    let mut filaments: BTreeMap<usize, Filament> = BTreeMap::new();
    let mut names: Vec<String> = Vec::new();
    for ev in Xml::new(&info) {
        let Ev::Start(tag, a, _) = ev else { continue };
        match tag {
            "plate" => out.plates += 1,
            "metadata" => {
                let value = attr(&a, "value").unwrap_or("");
                match attr(&a, "key").unwrap_or("") {
                    "prediction" => out.seconds += number(value).unwrap_or(0.0),
                    "printer_model_id" if out.printer.is_empty() => out.printer = value.chars().take(80).collect(),
                    _ => {}
                }
            }
            "filament" => {
                let slot = attr(&a, "id").and_then(|v| v.parse().ok()).unwrap_or(0);
                let f = filaments.entry(slot).or_insert_with(|| Filament {
                    slot,
                    material: attr(&a, "type").unwrap_or("").to_string(),
                    color: color(attr(&a, "color").unwrap_or("")),
                    grams: 0.0,
                });
                f.grams += attr(&a, "used_g").and_then(number).unwrap_or(0.0);
            }
            "object" => names.push(format!("{}_id_{}", attr(&a, "name").unwrap_or(""), names.len())),
            _ => {}
        }
    }
    out.filaments = filaments.into_values().filter(|f| f.grams > 0.0).collect();
    out.pieces = pieces(names.iter().map(String::as_str));
    if out.seconds > 0.0 {
        return Some(out);
    }
    // no summary: read the G-code of the plates
    let mut all = Sliced::default();
    for n in 1..=36 {
        let Ok(Some(code)) = zip.read(&format!("Metadata/plate_{n}.gcode"), MAX_GCODE) else { continue };
        let p = gcode(&code);
        all.seconds += p.seconds;
        all.plates += 1;
        all.pieces = all.pieces.or(p.pieces);
        if all.printer.is_empty() {
            (all.printer, all.layer_height) = (p.printer, p.layer_height);
        }
        for f in p.filaments {
            match all.filaments.iter_mut().find(|x| x.slot == f.slot && x.material == f.material && x.color == f.color) {
                Some(x) => x.grams += f.grams,
                None => all.filaments.push(f),
            }
        }
    }
    (all.plates > 0).then_some(all)
}

// ---------- use in Layra ----------

/// Name of the spool color the file uses most of, empty if no spool fits.
pub fn color_name(s: &Sliced, spools: &[Spool]) -> String {
    let main = s.filaments.iter().filter(|f| !f.color.is_empty()).max_by(|a, b| a.grams.total_cmp(&b.grams));
    main.and_then(|f| spools_for(spools, &f.material, &f.color).first().map(|s| s.color_name.trim().to_string())).unwrap_or_default()
}

/// "PLA, Schwarz und Weiß": material and color names of the spools a file asks for.
pub fn describe(files: &[(String, Sliced)], spools: &[Spool]) -> String {
    let (mut materials, mut colors): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    for f in files.iter().flat_map(|(_, s)| &s.filaments).filter(|f| !f.material.is_empty()) {
        if !materials.contains(&f.material.as_str()) {
            materials.push(&f.material);
        }
        let spool = spools_for(spools, &f.material, &f.color).first().map(|s| s.color_name.trim()).unwrap_or("");
        if !f.color.is_empty() && !spool.is_empty() && !colors.contains(&spool) {
            colors.push(spool);
        }
    }
    let and = |l: &[&str]| match l {
        [] => String::new(),
        [one] => one.to_string(),
        [first @ .., last] => format!("{} und {last}", first.join(", ")),
    };
    [and(&materials), and(&colors)].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Spools with this filament, the closest color first. Without a color all of the material.
fn spools_for<'a>(spools: &'a [Spool], material: &str, color: &str) -> Vec<&'a Spool> {
    let distance = |s: &Spool| if color.is_empty() { 0.0 } else { crate::colors::distance(&s.color_name, &s.color_hex, color) };
    let mut list: Vec<&Spool> =
        spools.iter().filter(|s| !s.archived && s.material.eq_ignore_ascii_case(material.trim()) && distance(s) < f64::MAX).collect();
    list.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
    let best = list.first().map_or(0.0, |s| distance(s));
    list.retain(|s| distance(s) <= best + 1.0);
    list
}

/// Puts the values of the sliced files into a calculation: print time, grams and filament prices.
/// With fewer pieces on the plates than ordered, the plates are printed several times.
pub fn apply(calc: &mut ItemCalc, files: &[(String, Sliced)], on_plate: Option<usize>, spools: &[Spool]) {
    let pieces = on_plate.or_else(|| files.iter().map(|(_, s)| s.pieces).sum::<Option<usize>>()).unwrap_or(0) as f64;
    let runs = if pieces > 0.0 { (calc.quantity as f64 / pieces).max(1.0) } else { 1.0 };
    let plates: usize = files.iter().map(|(_, s)| s.plates.max(1)).sum();
    let old_price = {
        let grams: f64 = calc.filaments.iter().map(|f| f.grams).sum();
        let cost: f64 = calc.filaments.iter().map(|f| f.grams * f.price_per_kg).sum();
        if grams > 0.0 { cost / grams } else { 20.0 }
    };
    let average = |list: &[&Spool]| {
        let priced: Vec<f64> = list.iter().filter(|s| s.price > 0.0).map(|s| s.price_per_g() * 1000.0).collect();
        (!priced.is_empty()).then(|| priced.iter().sum::<f64>() / priced.len() as f64)
    };
    let mut filaments: Vec<crate::item_calc::Filament> = Vec::new();
    for f in files.iter().flat_map(|(_, s)| &s.filaments) {
        if let Some(x) = filaments.iter_mut().find(|x| x.material == f.material && x.color == f.color) {
            x.grams += f.grams * runs;
            continue;
        }
        let spool = spools_for(spools, &f.material, &f.color);
        let name = spool.first().map(|s| s.color_name.clone()).filter(|_| !f.color.is_empty()).unwrap_or_default();
        let label = format!("{} {name}", f.material).trim().to_string();
        filaments.push(crate::item_calc::Filament {
            label: if label.is_empty() { "Filament".into() } else { label },
            grams: f.grams * runs,
            price_per_kg: average(&spool).or_else(|| average(&spools_for(spools, &f.material, ""))).unwrap_or(old_price),
            material: f.material.clone(),
            color: f.color.clone(),
        });
    }
    if !filaments.is_empty() {
        if let Some(m) = filaments.iter().max_by(|a, b| a.grams.total_cmp(&b.grams)).map(|f| f.material.clone()).filter(|m| !m.is_empty()) {
            calc.material = m;
        }
        calc.filaments = filaments;
    }
    let seconds: f64 = files.iter().map(|(_, s)| s.seconds).sum();
    if seconds > 0.0 {
        calc.hours = seconds * runs / 3600.0;
    }
    calc.prints = (plates as f64 * runs).ceil() as u32;
    calc.files = files.iter().map(|(n, _)| n.clone()).collect();
    calc.edited = true;
}

/// Filaments the calculations need, each once with its grams.
fn needed(calcs: &[ItemCalc]) -> Vec<(&crate::item_calc::Filament, f64)> {
    let mut out: Vec<(&crate::item_calc::Filament, f64)> = Vec::new();
    for f in calcs.iter().flat_map(|c| &c.filaments).filter(|f| !f.material.is_empty() && f.grams > 0.0) {
        match out.iter_mut().find(|(x, _)| x.material == f.material && x.color == f.color) {
            Some((_, g)) => *g += f.grams,
            None => out.push((f, f.grams)),
        }
    }
    out
}

/// The spool to load for each filament a print needs: the one that is in a printer, else the
/// opened one with the least on it that is still enough, else a sealed one. Filament without a spool is left out.
pub fn spools_to_load<'a>(calcs: &[ItemCalc], spools: &'a [Spool], loaded: &[i64]) -> Vec<(f64, &'a Spool)> {
    let pick = |(f, grams): (&crate::item_calc::Filament, f64)| {
        // without a color only the owner knows which one
        let list = if f.color.is_empty() { Vec::new() } else { spools_for(spools, &f.material, &f.color) };
        let enough = list.iter().filter(|s| s.remaining_g() >= grams).min_by(|a, b| {
            let first = |s: &Spool| !loaded.contains(&s.id);
            first(a).cmp(&first(b)).then(a.sealed.cmp(&b.sealed)).then(a.remaining_g().total_cmp(&b.remaining_g()))
        });
        let best = enough.or_else(|| list.iter().max_by(|a, b| a.remaining_g().total_cmp(&b.remaining_g())));
        best.map(|s| (grams, *s))
    };
    needed(calcs).into_iter().filter_map(pick).collect()
}

/// Filament that is not enough for what the calculations need, as text for the owner.
pub fn shortage(calcs: &[ItemCalc], spools: &[Spool]) -> Option<String> {
    let needed = needed(calcs);
    let g = |v: f64| crate::mail::number(v, 0);
    let short: Vec<String> = needed
        .iter()
        .filter_map(|(f, need)| {
            let left: Vec<f64> = spools_for(spools, &f.material, &f.color).iter().map(|s| s.remaining_g()).collect();
            let (sum, most) = (left.iter().sum::<f64>(), left.iter().copied().fold(0.0, f64::max));
            if left.is_empty() {
                Some(format!("{} ist nicht im Lager ({} g nötig)", f.label, g(*need)))
            } else if sum < *need {
                Some(format!("{} reicht nicht: {} g nötig, {} g da", f.label, g(*need), g(sum)))
            } else {
                (most < *need).then(|| format!("{}: {} g nötig, auf der vollsten Spule sind {} g", f.label, g(*need), g(most)))
            }
        })
        .collect();
    (!short.is_empty()).then(|| short.join(". "))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// G-code as Orca writes it, with two of four filaments in use.
    pub(crate) const ORCA: &str = "; HEADER_BLOCK_START\n; generated by Snapmaker Orca 2.1.0\n; total layer number: 60\n; HEADER_BLOCK_END\n\
EXCLUDE_OBJECT_DEFINE NAME=Halter.stl_id_0_copy_0 CENTER=100,100\nEXCLUDE_OBJECT_DEFINE NAME=Halter.stl_id_0_copy_1 CENTER=150,100\n\
T1\nG1 X10 Y10 E1.5\nT3 ; next\nG1 X20 E2\nTEMPERATURE_WAIT\n\
; filament used [mm] = 3467.12, 704.02\n; filament used [cm3] = 8.34, 1.69\n; filament used [g] = 10.34, 2.10\n; filament cost = 0.26, 0.05\n; total filament used [g] = 12.44\n\
; estimated printing time (normal mode) = 1h 9m 26s\n\
; CONFIG_BLOCK_START\n; filament_colour = #FFFFFF;#1A1A1AFF;#FF0000;#00FF00\n; filament_type = PLA;PLA;PLA;PETG\n; layer_height = 0.2\n; printer_model = Snapmaker U1\n; CONFIG_BLOCK_END\n";

    #[test]
    fn times() {
        assert_eq!(duration("1h 9m 26s"), Some(4166.0));
        assert_eq!(duration("1d 2h 0m 5s"), Some(93_605.0));
        assert_eq!(duration("45s"), Some(45.0));
        assert_eq!(duration("bald"), None);
    }

    #[test]
    fn orca_gcode() {
        let s = read("Halter_PLA_1h9m.gcode", ORCA.as_bytes()).unwrap();
        assert_eq!((s.seconds, s.layer_height, s.printer.as_str(), s.pieces), (4166.0, 0.2, "Snapmaker U1", Some(2)));
        assert_eq!(s.filaments.len(), 2);
        assert_eq!(s.filaments[0], Filament { slot: 2, material: "PLA".into(), color: "#1A1A1A".into(), grams: 10.34 });
        assert_eq!(s.filaments[1], Filament { slot: 4, material: "PETG".into(), color: "#00FF00".into(), grams: 2.1 });
        // no tool change and one of several filaments: nobody knows which one
        let one = ORCA.replace("T1\n", "").replace("T3 ; next\n", "").replace("10.34, 2.10", "10.34");
        let s = read("a.gcode", one.as_bytes()).unwrap();
        assert_eq!(s.filaments, vec![Filament { slot: 0, material: String::new(), color: String::new(), grams: 10.34 }]);
        assert!(read("a.gcode", b"G28\nG1 X1\n").is_none());
        assert!(read("a.stl", ORCA.as_bytes()).is_none());
    }

    #[test]
    fn bambu_prusa_and_cura() {
        let bambu = "; HEADER_BLOCK_START\n; model printing time: 1h 2m 3s; total estimated time: 1h 9m 26s\n; total filament weight [g] : 10.34,0.37\n; HEADER_BLOCK_END\n; filament_type = PLA;PLA\n; filament_colour = #FFFFFF;#000000\n";
        let s = read("plate_1.gcode", bambu.as_bytes()).unwrap();
        assert_eq!((s.seconds, s.filaments.len(), s.filaments[1].grams), (4166.0, 2, 0.37));
        let prusa = "; filament used [g] = 21.53\n; estimated printing time (normal mode) = 2h 3m 4s\n; estimated printing time (silent mode) = 9h 0m 0s\n; filament_type = PETG\n; filament_colour = #FF8000\n";
        let s = read("x.gcode", prusa.as_bytes()).unwrap();
        assert_eq!((s.seconds, s.filaments[0].material.as_str(), s.filaments[0].color.as_str()), (7384.0, "PETG", "#FF8000"));
        let cura = ";FLAVOR:Marlin\n;TIME:5373\n;Filament used: 2.0m, 0m\n;Layer height: 0.12\nG28\n";
        let s = read("x.gcode", cura.as_bytes()).unwrap();
        assert_eq!((s.seconds, s.layer_height, s.filaments.len()), (5373.0, 0.12, 1));
        assert!((s.grams() - 5.965).abs() < 0.01, "{}", s.grams());
    }

    #[test]
    fn spool_to_load() {
        let db = crate::db::Db::open_memory();
        let spool = |color: &str, hex: &str, left: f64| {
            let id = db.create_spools(&crate::db::SpoolInput { material: "PLA".into(), color_name: color.into(), color_hex: hex.into(), initial_g: 1000.0, ..Default::default() }).unwrap()[0];
            db.set_remaining(id, left).unwrap();
            id
        };
        let (full, open, nearly_empty, _white) = (spool("Schwarz", "#101010", 1000.0), spool("Schwarz", "#101010", 300.0), spool("Schwarz", "#101010", 40.0), spool("Weiß", "#FFFFFF", 90.0));
        let spools = db.spools(false).unwrap();
        let f = |color: &str, grams: f64| crate::item_calc::Filament { material: "PLA".into(), color: color.into(), grams, ..Default::default() };
        let pick = |list: Vec<crate::item_calc::Filament>, loaded: &[i64]| -> Vec<(f64, i64)> {
            spools_to_load(&[ItemCalc { filaments: list, ..Default::default() }], &spools, loaded).iter().map(|(g, s)| (*g, s.id)).collect()
        };
        assert_eq!(pick(vec![f("#111111", 60.0), f("#101010", 20.0)], &[]), vec![(60.0, open), (20.0, nearly_empty)], "the opened one that is enough");
        assert_eq!(pick(vec![f("#101010", 60.0)], &[full]), vec![(60.0, full)], "it is in the printer");
        assert_eq!(pick(vec![f("#101010", 60.0)], &[nearly_empty]), vec![(60.0, open)], "in the printer, but not enough");
        assert_eq!(pick(vec![f("#101010", 2000.0)], &[]), vec![(2000.0, full)]);
        assert!(pick(vec![f("#00FF00", 5.0), f("", 5.0)], &[]).is_empty(), "no such spool, no color");
    }

    #[test]
    fn sliced_project() {
        let info = r##"<?xml version="1.0" encoding="UTF-8"?><config><header><header_item key="X-BBL-Client-Type" value="slicer"/></header>
<plate><metadata key="index" value="1"/><metadata key="prediction" value="3600"/><metadata key="weight" value="12.5"/>
<object identify_id="12" name="Halter.stl" skipped="false"/><object identify_id="13" name="Halter.stl" skipped="false"/>
<filament id="1" type="PLA" color="#FFFFFF" used_m="3.3" used_g="10.0"/><filament id="2" type="PLA" color="#000000" used_m="0.8" used_g="2.5"/></plate>
<plate><metadata key="index" value="2"/><metadata key="prediction" value="1800"/><object identify_id="14" name="Halter.stl" skipped="false"/><filament id="1" type="PLA" color="#FFFFFF" used_m="1" used_g="3.0"/></plate></config>"##;
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 25).unwrap().and_hms_opt(8, 0, 0).unwrap();
        let zip = |files: &[(&str, &str)]| {
            let mut w = crate::zip::Writer::new(at);
            for (n, t) in files {
                w.add(n, t.as_bytes()).unwrap();
            }
            w.finish()
        };
        let s = read("Halter.3mf", &zip(&[("Metadata/slice_info.config", info)])).unwrap();
        assert_eq!((s.seconds, s.plates, s.pieces, s.grams()), (5400.0, 2, Some(3), 15.5));
        assert_eq!(s.filaments[0].grams, 13.0);
        // not sliced: only the header
        let head = r#"<config><header><header_item key="a" value="b"/></header></config>"#;
        assert!(read("Halter.3mf", &zip(&[("Metadata/slice_info.config", head)])).is_none());
        assert!(read("Halter.3mf", &zip(&[("3D/3dmodel.model", "<model/>")])).is_none());
        // exported plates without a summary
        let s = read("Halter.gcode.3mf", &zip(&[("Metadata/plate_1.gcode", ORCA), ("Metadata/plate_2.gcode", ORCA)])).unwrap();
        assert_eq!((s.seconds, s.plates, s.filaments.len()), (8332.0, 2, 2));
    }

    fn spool(db: &crate::db::Db, material: &str, name: &str, hex: &str, grams: f64, price: f64) {
        let input = crate::db::SpoolInput { material: material.into(), color_name: name.into(), color_hex: hex.into(), initial_g: grams, price, ..Default::default() };
        db.create_spools(&input).unwrap();
    }

    #[test]
    fn calculation_from_the_slicer() {
        let db = crate::db::Db::open_memory();
        spool(&db, "PLA", "Schwarz", "#000000", 1000.0, 18.0);
        spool(&db, "PLA", "Weiß", "#FFFFFF", 8.0, 0.16);
        let spools = db.spools(false).unwrap();
        let s = read("Halter.gcode", ORCA.as_bytes()).unwrap();
        // four ordered, two on the plate: printed twice
        let mut c = ItemCalc { quantity: 4, filaments: vec![crate::item_calc::Filament { grams: 50.0, price_per_kg: 25.0, ..Default::default() }], ..Default::default() };
        apply(&mut c, &[("Halter.gcode".into(), s.clone())], None, &spools);
        assert!((c.hours - 4166.0 * 2.0 / 3600.0).abs() < 1e-9);
        assert_eq!((c.prints, c.edited, c.material.as_str(), c.files.as_slice()), (2, true, "PLA", &["Halter.gcode".to_string()][..]));
        assert_eq!((c.filaments[0].label.as_str(), c.filaments[0].price_per_kg), ("PLA Schwarz", 18.0));
        assert!((c.filaments[0].grams - 20.68).abs() < 1e-9);
        assert_eq!((c.filaments[1].label.as_str(), c.filaments[1].price_per_kg), ("PETG", 25.0), "not on stock: the price as before");
        // all four are in the file, whatever the slicer says
        apply(&mut c, &[("Halter.gcode".into(), s)], Some(4), &spools);
        assert_eq!((c.prints, c.filaments[0].grams), (1, 10.34));

        assert_eq!(shortage(&[c.clone()], &spools).unwrap(), "PETG ist nicht im Lager (2 g nötig)");
        c.filaments = vec![crate::item_calc::Filament { label: "PLA Weiß".into(), grams: 20.0, material: "PLA".into(), color: "#FEFEFE".into(), ..Default::default() }];
        assert_eq!(shortage(&[c.clone()], &spools).unwrap(), "PLA Weiß reicht nicht: 20 g nötig, 8 g da");
        c.filaments[0].grams = 5.0;
        assert_eq!(shortage(&[c], &spools), None);
    }
}
