//! Second copy of a customer's 3MF in which the parts already have the filaments the customer
//! chose in the shop: parts in the same color get the same filament, numbered from 1.
//! Only for projects of Bambu Studio / Orca Slicer that assign filaments to whole parts. A copy
//! with a wrong color would be worse than none, so everything else is refused with a reason.

use crate::preview::{attr, Ev, Xml};
use crate::zip::{Reader, Writer};
use std::collections::{BTreeMap, HashSet};

/// The whole archive is held unpacked.
const MAX_UNPACKED: usize = 200 * 1024 * 1024;
/// Settings are taken apart, which needs up to 20 times their size.
const MAX_SETTINGS: usize = 8 * 1024 * 1024;
const MODEL_SETTINGS: &str = "metadata/model_settings.config";
const PROJECT_SETTINGS: &str = "metadata/project_settings.config";
const LAYER_CHANGES: &str = "metadata/custom_gcode_per_layer.xml";
const LAYER_RANGES: &str = "metadata/layer_config_ranges.xml";

/// File name of the copy next to the original.
pub fn copy_name(original: &str) -> String {
    let stem = original.rsplit_once('.').map_or(original, |x| x.0);
    format!("{stem}_Farben.3mf")
}

/// One color of the file: filament number in the slicer, chosen color ("" = to be agreed) and its hex value.
pub struct Choice {
    pub slot: usize,
    pub color: String,
    pub hex: Option<String>,
}

pub struct Recolored {
    pub data: Vec<u8>,
    /// Color of filament 1, 2 … in the copy.
    pub filaments: Vec<String>,
    /// The project has filament colors, so the slicer shows the copy in the chosen colors.
    pub shows_colors: bool,
}

pub fn recolor(zip: &[u8], choices: &[Choice]) -> Result<Recolored, String> {
    // filament numbers of the copy, in the order of the file
    let mut sorted: Vec<&Choice> = choices.iter().collect();
    sorted.sort_by_key(|c| c.slot);
    let mut filaments: Vec<&Choice> = Vec::new();
    let mut map: BTreeMap<usize, usize> = BTreeMap::new();
    for c in sorted {
        let i = match filaments.iter().position(|f| f.color.eq_ignore_ascii_case(&c.color)) {
            Some(i) => i,
            None => {
                filaments.push(c);
                filaments.len() - 1
            }
        };
        if map.insert(c.slot, i + 1).is_some() {
            return Err("die Zuordnung der Farben ist nicht eindeutig".into());
        }
    }

    let names = crate::zip::names(zip)?;
    let mut seen = HashSet::new();
    let mut reader = Reader::new(zip, MAX_UNPACKED)?;
    let mut writer = Writer::new(chrono::Local::now().naive_local());
    let (mut assigned, mut shows_colors) = (false, false);
    for name in &names {
        let key = name.trim_start_matches('/').to_lowercase();
        if !seen.insert(key.clone()) {
            return Err("die Datei ist ungewöhnlich aufgebaut".into());
        }
        if key.ends_with('/') {
            continue;
        }
        let max = if key == MODEL_SETTINGS || key == PROJECT_SETTINGS { MAX_SETTINGS } else { MAX_UNPACKED };
        let mut data = reader.read(name, max)?.ok_or("die Datei ist beschädigt")?;
        if key.starts_with("metadata/slic3r_pe") {
            return Err("sie stammt aus PrusaSlicer".into());
        }
        if key.ends_with(".gcode") {
            return Err("sie ist schon gesliced".into());
        }
        if key.ends_with(".model") && (painted(&data, b"paint_color=") || painted(&data, b"mmu_segmentation=")) {
            return Err("sie hat bemalte Flächen".into());
        }
        if key == LAYER_CHANGES && has(&data, b"<layer") {
            return Err("sie hat Filamentwechsel oder Pausen ab einer Höhe".into());
        }
        if key == LAYER_RANGES && has(&data, b"extruder") {
            return Err("sie hat eigene Einstellungen für Höhenbereiche".into());
        }
        if key == MODEL_SETTINGS {
            let text = String::from_utf8(data).map_err(|_| "die Zuordnung in der Datei ist nicht lesbar")?;
            check_parts(&text, &map)?;
            data = rewrite_extruders(&text, &map)?.into_bytes();
            assigned = true;
        } else if key == PROJECT_SETTINGS {
            (data, shows_colors) = rewrite_project(&data, &map, &filaments)?;
        }
        writer.add(name, &data)?;
    }
    if !assigned {
        return Err("sie enthält keine Filamentzuordnung aus Bambu Studio oder Orca Slicer".into());
    }
    let filaments = filaments.iter().map(|f| if f.color.is_empty() { crate::shop::COLOR_OPEN.to_string() } else { f.color.clone() }).collect();
    Ok(Recolored { data: writer.finish(), filaments, shows_colors })
}

fn has(data: &[u8], what: &[u8]) -> bool {
    data.windows(what.len()).any(|w| w == what)
}

/// Is there an attribute like this that is not empty?
fn painted(data: &[u8], name: &[u8]) -> bool {
    data.windows(name.len() + 2).any(|w| w.starts_with(name) && !matches!(&w[name.len()..], b"\"\"" | b"''"))
}

/// Every printed part must have a filament the customer chose a color for.
fn check_parts(text: &str, map: &BTreeMap<usize, usize>) -> Result<(), String> {
    let unknown = || Err("die Zuordnung in der Datei passt nicht zur Auswahl im Shop".to_string());
    // filament of the object, of its current part, and of the parts that have been read
    let (mut object, mut part): (Option<usize>, Option<usize>) = (None, None);
    let mut parts: Vec<usize> = Vec::new();
    let mut any = false;
    for ev in Xml::new(text) {
        match ev {
            Ev::Start("object", _, false) => (object, part, parts) = (Some(0), None, Vec::new()),
            Ev::Start("part", a, empty) if object.is_some() => {
                if attr(&a, "subtype").is_some_and(|s| s != "normal_part") {
                    return Err("sie hat Hilfskörper mit eigenen Einstellungen".into());
                }
                if empty {
                    parts.push(0);
                } else {
                    part = Some(0);
                }
            }
            Ev::Start("metadata", a, _) if object.is_some() => {
                let key = attr(&a, "key").unwrap_or("");
                let value = attr(&a, "value").unwrap_or("");
                if key == "extruder" {
                    let Ok(n) = value.trim().parse() else { return unknown() };
                    *part.as_mut().or(object.as_mut()).expect("inside an object") = n;
                } else if key.ends_with("_filament") && !matches!(value, "" | "0") {
                    return Err("sie hat eigene Filamente für Wände, Füllung oder Stützen".into());
                }
            }
            Ev::End("part") => parts.extend(part.take()),
            Ev::End("object") => {
                let base = object.take().filter(|n| *n > 0).unwrap_or(1);
                if parts.is_empty() {
                    parts.push(0);
                }
                if parts.iter().any(|&p| !map.contains_key(&if p > 0 { p } else { base })) {
                    return unknown();
                }
                any = true;
            }
            _ => {}
        }
    }
    if any { Ok(()) } else { Err("sie enthält keine Filamentzuordnung aus Bambu Studio oder Orca Slicer".into()) }
}

/// Replaces the filament numbers and leaves the rest of the file as it is.
fn rewrite_extruders(text: &str, map: &BTreeMap<usize, usize>) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<metadata") {
        let end = start + rest[start..].find('>').ok_or("die Zuordnung in der Datei ist nicht lesbar")? + 1;
        let tag = &rest[start..end];
        out += &rest[..start];
        if tag.contains("key=\"extruder\"") {
            let from = tag.find("value=\"").ok_or("die Zuordnung in der Datei ist nicht lesbar")? + 7;
            let to = from + tag[from..].find('"').ok_or("die Zuordnung in der Datei ist nicht lesbar")?;
            let n: usize = tag[from..to].trim().parse().map_err(|_| "die Zuordnung in der Datei ist nicht lesbar")?;
            // 0 = like the object; a number no part uses (checked above) becomes 1
            let n = if n == 0 { 0 } else { map.get(&n).copied().unwrap_or(1) };
            out += &format!("{}{n}{}", &tag[..from], &tag[to..]);
        } else {
            out += tag;
        }
        rest = &rest[end..];
    }
    Ok(out + rest)
}

/// Sets the filament colors. The number of filaments stays: many other settings are lists of that length.
fn rewrite_project(data: &[u8], map: &BTreeMap<usize, usize>, filaments: &[&Choice]) -> Result<(Vec<u8>, bool), String> {
    let mut v: serde_json::Value = serde_json::from_slice(data).map_err(|_| "die Projekteinstellungen sind nicht lesbar")?;
    let o = v.as_object_mut().ok_or("die Projekteinstellungen sind nicht lesbar")?;
    for key in ["support_filament", "support_interface_filament", "wipe_tower_filament"] {
        if let Some(n) = o.get(key).and_then(|x| x.as_str()).and_then(|s| s.parse::<usize>().ok()).filter(|n| *n > 0) {
            let new = map.get(&n).ok_or("sie hat ein eigenes Filament für Stützen oder Reinigungsturm")?;
            o.insert(key.into(), new.to_string().into());
        }
    }
    let Some(colors) = o.get("filament_colour").and_then(|c| c.as_array()).cloned() else { return Ok((data.to_vec(), false)) };
    if colors.len() < filaments.len() {
        return Err("sie hat weniger Filamente als Farben".into());
    }
    let mut new = colors.clone();
    for (i, f) in filaments.iter().enumerate() {
        // an open color stays as it was in the file
        if let Some(c) = f.hex.clone().map(Into::into).or_else(|| colors.get(f.slot - 1).cloned()) {
            new[i] = c;
        }
    }
    // the same list again in newer versions
    if o.get("filament_multi_colour").and_then(|c| c.as_array()).is_some_and(|c| c.len() == new.len()) {
        o.insert("filament_multi_colour".into(), new.clone().into());
    }
    o.insert("filament_colour".into(), new.into());
    let data = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
    Ok((data, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = r#"<model><resources><object id="1"/></resources></model>"#;
    fn settings(parts: &str) -> String {
        format!("<config>\n<object id=\"9\"><metadata key=\"name\" value=\"Größe &gt; 1\"/><metadata key=\"extruder\" value=\"2\"/>{parts}</object><plate><metadata key=\"plater_id\" value=\"7\"/></plate></config>")
    }
    fn part(id: u32, extruder: u32) -> String {
        format!("<part id=\"{id}\" subtype=\"normal_part\"><metadata key=\"extruder\" value=\"{extruder}\"/></part>")
    }
    fn pack(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = Writer::new(chrono::NaiveDateTime::default());
        for (n, d) in files {
            w.add(n, d.as_bytes()).unwrap();
        }
        w.finish()
    }
    fn choose(c: &[(usize, &str, &str)]) -> Vec<Choice> {
        c.iter().map(|(slot, color, hex)| Choice { slot: *slot, color: color.to_string(), hex: (!hex.is_empty()).then(|| hex.to_string()) }).collect()
    }
    fn text(zip: &[u8], name: &str) -> String {
        String::from_utf8(crate::zip::read(zip, name).unwrap().unwrap()).unwrap()
    }

    #[test]
    fn parts_of_one_color_share_a_filament() {
        let cfg = settings(&(part(1, 5) + &part(2, 0) + &part(3, 3) + &part(4, 7)));
        let project = r##"{"filament_colour":["#1","#2","#3","#4","#5","#6","#7"],"filament_type":["PLA","PLA","PLA","PLA","PLA","PLA","PLA"],"support_filament":"0"}"##;
        let z = pack(&[("3D/3dmodel.model", MODEL), ("Metadata/model_settings.config", &cfg), ("Metadata/project_settings.config", project)]);
        let r = recolor(&z, &choose(&[(7, "", ""), (5, "Weiß", "#FFFFFF"), (2, "Weiß", "#FFFFFF"), (3, "Rot", "#FF0000")])).unwrap();
        assert_eq!(r.filaments, ["Weiß", "Rot", "nach Absprache"]);
        assert!(r.shows_colors);
        let want = settings(&(part(1, 1) + &part(2, 0) + &part(3, 2) + &part(4, 3))).replacen("extruder\" value=\"2\"", "extruder\" value=\"1\"", 1);
        assert_eq!(text(&r.data, "Metadata/model_settings.config"), want);
        let p: serde_json::Value = serde_json::from_str(&text(&r.data, "Metadata/project_settings.config")).unwrap();
        assert_eq!(p["filament_colour"], serde_json::json!(["#FFFFFF", "#FF0000", "#7", "#4", "#5", "#6", "#7"]));
        assert_eq!(p["filament_type"].as_array().unwrap().len(), 7);
        assert_eq!(text(&r.data, "3D/3dmodel.model"), MODEL);
        assert_eq!(copy_name("Klingel.v2.3mf"), "Klingel.v2_Farben.3mf");
    }

    #[test]
    fn unsafe_files_are_refused() {
        let two = choose(&[(1, "Weiß", ""), (2, "Rot", "")]);
        let cfg = settings(&(part(1, 1) + &part(2, 2)));
        let base = [("3D/3dmodel.model", MODEL), ("Metadata/model_settings.config", cfg.as_str())];
        let try_with = |more: (&str, &str)| {
            let mut f = base.to_vec();
            f.retain(|x| x.0 != more.0);
            f.push(more);
            recolor(&pack(&f), &two).map(|r| r.shows_colors)
        };
        assert_eq!(try_with(("Metadata/plate_1.png", "x")), Ok(false));
        assert_eq!(try_with(("3D/Objects/a.model", "<triangle v1=\"0\" paint_color=\"\"/>")), Ok(false));
        assert!(try_with(("3D/Objects/a.model", "<triangle v1=\"0\" paint_color=\"8\"/>")).unwrap_err().contains("bemalte"));
        assert!(try_with(("Metadata/Slic3r_PE.config", "x")).unwrap_err().contains("PrusaSlicer"));
        assert!(try_with(("Metadata/custom_gcode_per_layer.xml", "<a><layer top_z=\"2\"/></a>")).unwrap_err().contains("Höhe"));
        assert!(try_with(("Metadata/plate_1.gcode", "G1")).unwrap_err().contains("gesliced"));
        for bad in [part(1, 3), part(1, 1).replace("normal_part", "modifier_part"), "<metadata key=\"wall_filament\" value=\"2\"/>".into()] {
            assert!(try_with(("Metadata/model_settings.config", &settings(&bad))).is_err(), "{bad}");
        }
        assert!(try_with(("Metadata/model_settings.config", "<config/>")).is_err());
        let huge = "[],".repeat(MAX_SETTINGS / 3 + 1);
        assert!(try_with(("Metadata/project_settings.config", &huge)).unwrap_err().contains("zu groß"));
        assert!(recolor(&pack(&base[..1]), &two).is_err(), "no slicer project");
        assert!(recolor(b"solid x", &two).is_err());
    }
}
