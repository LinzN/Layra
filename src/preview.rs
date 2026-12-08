//! Preview pictures of 3D models: STL, 3MF, OBJ and AMF are drawn with a small software
//! renderer (z-buffer, flat shading, outline) into a square PNG. Colors come from the file:
//! 3MF materials and color groups, filament colors and painted faces of Bambu Studio / Orca
//! Slicer and PrusaSlicer projects, AMF materials, OBJ vertex colors. Without colors the model
//! is drawn in a neutral grey.

use std::collections::HashMap;

/// Edge length of the preview in pixels (eBay wants at least 500).
pub const SIZE: u32 = 1000;
/// Supersampling factor per axis (anti-aliasing).
const SS: u32 = 2;
/// More triangles than this are not drawn (memory, time).
const MAX_TRIANGLES: usize = 8_000_000;
const NEUTRAL: [u8; 3] = [0x9a, 0xa3, 0xae];

type Rgb = [u8; 3];
type V3 = [f32; 3];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tri {
    p: [V3; 3],
    c: Rgb,
}

/// 3D model files Layra can draw.
pub fn is_model(name: &str) -> bool {
    let n = name.to_lowercase();
    [".stl", ".3mf", ".obj", ".amf"]
        .iter()
        .any(|e| n.ends_with(e))
}

/// Draws the model as PNG. Sliced files without geometry (.gcode.3mf) give their own thumbnail.
pub fn render(name: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let n = name.to_lowercase();
    let zip = data.starts_with(b"PK\x03\x04");
    let (tris, thumb) = if n.ends_with(".3mf") || (zip && !n.ends_with(".amf")) {
        threemf(data)?
    } else if n.ends_with(".amf") {
        (amf(data)?, None)
    } else if n.ends_with(".obj") {
        (obj(data), None)
    } else {
        (stl(data)?, None)
    };
    if tris.is_empty() {
        return thumb.ok_or_else(|| "Im Modell sind keine Dreiecke".to_string());
    }
    if tris.len() > MAX_TRIANGLES {
        return Err(format!(
            "Das Modell hat zu viele Dreiecke für eine Vorschau ({} Mio.)",
            tris.len() / 1_000_000
        ));
    }
    Ok(draw(&tris, SIZE))
}

// ---------- formats ----------

fn f32_at(b: &[u8], i: usize) -> f32 {
    f32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn stl(d: &[u8]) -> Result<Vec<Tri>, String> {
    let n = if d.len() >= 84 {
        u32::from_le_bytes([d[80], d[81], d[82], d[83]]) as usize
    } else {
        0
    };
    let binary_size = n.checked_mul(50).and_then(|x| x.checked_add(84));
    let ascii = d.trim_ascii_start().starts_with(b"solid")
        && d.windows(5)
            .take(4096)
            .any(|w| w.eq_ignore_ascii_case(b"facet"));
    if binary_size == Some(d.len()) || (!ascii && d.len() >= 84) {
        let n = n.min((d.len() - 84) / 50);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let o = 84 + i * 50 + 12;
            let v = |k: usize| {
                [
                    f32_at(d, o + k * 12),
                    f32_at(d, o + k * 12 + 4),
                    f32_at(d, o + k * 12 + 8),
                ]
            };
            out.push(Tri {
                p: [v(0), v(1), v(2)],
                c: NEUTRAL,
            });
        }
        return Ok(out);
    }
    if !ascii {
        return Err("Keine gültige STL-Datei".into());
    }
    let text = String::from_utf8_lossy(d);
    let mut it = text.split_ascii_whitespace();
    let mut pts = Vec::new();
    let mut out = Vec::new();
    while let Some(t) = it.next() {
        if t.eq_ignore_ascii_case("vertex") {
            let mut v = [0f32; 3];
            for c in &mut v {
                *c = it.next().and_then(|x| x.parse().ok()).unwrap_or(0.0);
            }
            pts.push(v);
        } else if t.eq_ignore_ascii_case("endfacet") {
            if pts.len() >= 3 {
                for k in 1..pts.len() - 1 {
                    out.push(Tri {
                        p: [pts[0], pts[k], pts[k + 1]],
                        c: NEUTRAL,
                    });
                }
            }
            pts.clear();
        }
    }
    Ok(out)
}

fn obj(d: &[u8]) -> Vec<Tri> {
    let text = String::from_utf8_lossy(d);
    let mut verts: Vec<(V3, Option<Rgb>)> = Vec::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.split_ascii_whitespace();
        match it.next() {
            Some("v") => {
                let n: Vec<f32> = it.filter_map(|x| x.parse().ok()).collect();
                if n.len() >= 3 {
                    // "v x y z r g b": vertex colors (0..1) written by many tools
                    let c = (n.len() >= 6).then(|| {
                        [n[3], n[4], n[5]].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)
                    });
                    verts.push(([n[0], n[1], n[2]], c));
                }
            }
            Some("f") => {
                let idx: Vec<usize> = it
                    .filter_map(|t| t.split('/').next()?.parse::<i64>().ok())
                    .filter_map(|i| {
                        let i = if i < 0 { verts.len() as i64 + i } else { i - 1 };
                        (0..verts.len() as i64).contains(&i).then_some(i as usize)
                    })
                    .collect();
                for k in 1..idx.len().saturating_sub(1) {
                    let t = [idx[0], idx[k], idx[k + 1]];
                    let c = match t.map(|i| verts[i].1) {
                        [Some(a), Some(b), Some(c)] => {
                            [0, 1, 2].map(|j| ((a[j] as u16 + b[j] as u16 + c[j] as u16) / 3) as u8)
                        }
                        _ => NEUTRAL,
                    };
                    out.push(Tri {
                        p: t.map(|i| verts[i].0),
                        c,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn amf(d: &[u8]) -> Result<Vec<Tri>, String> {
    // AMF may be zipped (one .amf file inside)
    let unzipped;
    let d = if d.starts_with(b"PK\x03\x04") {
        let name = crate::zip::names(d)?
            .into_iter()
            .find(|n| !n.ends_with('/'))
            .ok_or("Leere AMF-Datei")?;
        unzipped = crate::zip::read(d, &name)?.unwrap_or_default();
        &unzipped[..]
    } else {
        d
    };
    let text = String::from_utf8_lossy(d);
    let mut materials: HashMap<String, Rgb> = HashMap::new();
    let mut out = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut verts: Vec<V3> = Vec::new();
    let mut vert = [0f32; 3];
    let mut color = [0f32; 3];
    let (mut material_id, mut object_color, mut volume_color) =
        (String::new(), None::<Rgb>, None::<Rgb>);
    let mut volume_tris: Vec<[usize; 3]> = Vec::new();
    let mut tri = [0usize; 3];
    for ev in Xml::new(&text) {
        match ev {
            Ev::Start(name, attrs, empty) => {
                match name {
                    "material" => material_id = attr(&attrs, "id").unwrap_or("").to_string(),
                    "object" => {
                        verts.clear();
                        object_color = None;
                    }
                    "volume" => {
                        volume_tris.clear();
                        volume_color =
                            attr(&attrs, "materialid").and_then(|m| materials.get(m).copied());
                    }
                    "color" => color = [0.0; 3],
                    _ => {}
                }
                if !empty {
                    stack.push(name.to_string());
                }
            }
            Ev::Text(t) => {
                let parent = stack.iter().rev().nth(1).map(|s| s.as_str());
                let v = || t.trim().parse::<f32>().unwrap_or(0.0);
                match (stack.last().map(|s| s.as_str()), parent) {
                    (Some("x"), Some("coordinates")) => vert[0] = v(),
                    (Some("y"), Some("coordinates")) => vert[1] = v(),
                    (Some("z"), Some("coordinates")) => vert[2] = v(),
                    (Some("r"), Some("color")) => color[0] = v(),
                    (Some("g"), Some("color")) => color[1] = v(),
                    (Some("b"), Some("color")) => color[2] = v(),
                    (Some("v1"), _) => tri[0] = t.trim().parse().unwrap_or(usize::MAX),
                    (Some("v2"), _) => tri[1] = t.trim().parse().unwrap_or(usize::MAX),
                    (Some("v3"), _) => tri[2] = t.trim().parse().unwrap_or(usize::MAX),
                    _ => {}
                }
            }
            Ev::End(name) => {
                stack.pop();
                match name {
                    "vertex" => verts.push(vert),
                    "triangle" => volume_tris.push(tri),
                    "color" => {
                        let c = color.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
                        match stack.last().map(|s| s.as_str()) {
                            Some("material") => {
                                materials.insert(material_id.clone(), c);
                            }
                            Some("object") => object_color = Some(c),
                            Some("volume") => volume_color = Some(c),
                            _ => {}
                        }
                    }
                    "volume" => {
                        let c = volume_color.or(object_color).unwrap_or(NEUTRAL);
                        for t in &volume_tris {
                            if t.iter().all(|&i| i < verts.len()) {
                                out.push(Tri {
                                    p: t.map(|i| verts[i]),
                                    c,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(out)
}

// ---------- 3MF ----------

#[derive(Default)]
struct MeshTri {
    v: [u32; 3],
    pid: Option<String>,
    p1: Option<usize>,
    /// Filament painted on the face (Bambu/Orca "paint_color", PrusaSlicer "mmu_segmentation").
    paint: u8,
}

#[derive(Default)]
struct Object {
    verts: Vec<V3>,
    tris: Vec<MeshTri>,
    components: Vec<(Option<String>, String, [f32; 12])>,
    pid: Option<String>,
    pindex: usize,
}

#[derive(Default)]
struct ModelFile {
    objects: HashMap<String, Object>,
    /// basematerials / colorgroup id → colors
    groups: HashMap<String, Vec<Rgb>>,
    build: Vec<(String, [f32; 12])>,
}

/// Slicer project data: filament colors and which object/part uses which filament.
#[derive(Default)]
struct Slicer {
    filaments: Vec<Rgb>,
    /// Bambu/Orca: object id or part id → extruder (1-based)
    extruder: HashMap<String, usize>,
    /// PrusaSlicer: object id → (first triangle, last triangle, extruder)
    volumes: HashMap<String, Vec<(usize, usize, usize)>>,
}

impl Slicer {
    fn filament(&self, extruder: usize) -> Option<Rgb> {
        extruder
            .checked_sub(1)
            .and_then(|i| self.filaments.get(i))
            .copied()
    }
}

const IDENTITY: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

fn transform(s: Option<&str>) -> [f32; 12] {
    let n: Vec<f32> = s
        .unwrap_or("")
        .split_ascii_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    if n.len() == 12 {
        n.try_into().unwrap_or(IDENTITY)
    } else {
        IDENTITY
    }
}

fn apply(m: &[f32; 12], p: V3) -> V3 {
    [
        p[0] * m[0] + p[1] * m[3] + p[2] * m[6] + m[9],
        p[0] * m[1] + p[1] * m[4] + p[2] * m[7] + m[10],
        p[0] * m[2] + p[1] * m[5] + p[2] * m[8] + m[11],
    ]
}

/// First `a`, then `b` (3MF row-vector convention).
fn then(a: &[f32; 12], b: &[f32; 12]) -> [f32; 12] {
    let mut r = [0f32; 12];
    for row in 0..3 {
        for col in 0..3 {
            r[row * 3 + col] = (0..3).map(|k| a[row * 3 + k] * b[k * 3 + col]).sum();
        }
    }
    let t = apply(b, [a[9], a[10], a[11]]);
    r[9..12].copy_from_slice(&t);
    r
}

fn hex_color(s: &str) -> Option<Rgb> {
    let h = s.trim().trim_start_matches('#');
    if h.len() < 6 || !h.is_char_boundary(6) {
        return None;
    }
    let b = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([b(0)?, b(2)?, b(4)?])
}

/// Filament with the largest share of a painted face. The string is PrusaSlicer's
/// TriangleSelector serialization: hex nibbles read from the end, a nibble's two low bits give
/// the number of split sides (0 = leaf), a leaf's high bits its state (3 = next nibble + 3).
fn paint_state(s: &str) -> u8 {
    let nib: Vec<u8> = s
        .bytes()
        .rev()
        .filter_map(|c| (c as char).to_digit(16).map(|d| d as u8))
        .collect();
    let mut share = [0f32; 32];
    let mut i = 0;
    fn walk(nib: &[u8], i: &mut usize, weight: f32, depth: u32, share: &mut [f32; 32]) {
        let Some(&code) = nib.get(*i) else { return };
        *i += 1;
        let split = code & 3;
        if split == 0 || depth > 40 {
            let mut state = (code >> 2) as usize;
            if state == 3 {
                state = nib.get(*i).map(|&n| n as usize + 3).unwrap_or(0);
                *i += 1;
            }
            share[state.min(31)] += weight;
        } else {
            let n = split as u32 + 1;
            for _ in 0..n {
                walk(nib, i, weight / n as f32, depth + 1, share);
            }
        }
    }
    walk(&nib, &mut i, 1.0, 0, &mut share);
    share
        .iter()
        .enumerate()
        .fold(
            (0, 0.0),
            |best, (k, &w)| if w > best.1 { (k, w) } else { best },
        )
        .0 as u8
}

fn parse_model(text: &str) -> ModelFile {
    let mut m = ModelFile::default();
    let mut obj: Option<(String, Object)> = None;
    let mut group: Option<String> = None;
    for ev in Xml::new(text) {
        match ev {
            Ev::Start(name, a, _) => match name {
                "object" => {
                    let o = Object {
                        pid: attr(&a, "pid").map(str::to_string),
                        pindex: attr(&a, "pindex").and_then(|x| x.parse().ok()).unwrap_or(0),
                        ..Default::default()
                    };
                    obj = Some((attr(&a, "id").unwrap_or("").to_string(), o));
                }
                "vertex" => {
                    if let Some((_, o)) = &mut obj {
                        let f = |k| attr(&a, k).and_then(|x| x.parse().ok()).unwrap_or(0f32);
                        o.verts.push([f("x"), f("y"), f("z")]);
                    }
                }
                "triangle" => {
                    if let Some((_, o)) = &mut obj {
                        let v = |k| attr(&a, k).and_then(|x| x.parse().ok()).unwrap_or(u32::MAX);
                        let paint = attr(&a, "paint_color")
                            .or_else(|| attr(&a, "mmu_segmentation"))
                            .map(paint_state)
                            .unwrap_or(0);
                        o.tris.push(MeshTri {
                            v: [v("v1"), v("v2"), v("v3")],
                            pid: attr(&a, "pid").map(str::to_string),
                            p1: attr(&a, "p1").and_then(|x| x.parse().ok()),
                            paint,
                        });
                    }
                }
                "component" => {
                    if let Some((_, o)) = &mut obj {
                        let path = attr(&a, "path").map(|p| p.trim_start_matches('/').to_string());
                        o.components.push((
                            path,
                            attr(&a, "objectid").unwrap_or("").to_string(),
                            transform(attr(&a, "transform")),
                        ));
                    }
                }
                "basematerials" | "colorgroup" => {
                    let id = attr(&a, "id").unwrap_or("").to_string();
                    m.groups.insert(id.clone(), Vec::new());
                    group = Some(id);
                }
                "base" | "color" => {
                    if let Some(g) = group.as_ref().and_then(|g| m.groups.get_mut(g)) {
                        g.push(
                            attr(&a, "displaycolor")
                                .or_else(|| attr(&a, "color"))
                                .and_then(hex_color)
                                .unwrap_or(NEUTRAL),
                        );
                    }
                }
                "item" => m.build.push((
                    attr(&a, "objectid").unwrap_or("").to_string(),
                    transform(attr(&a, "transform")),
                )),
                _ => {}
            },
            Ev::End(name) => match name {
                "object" => {
                    if let Some((id, o)) = obj.take() {
                        m.objects.insert(id, o);
                    }
                }
                "basematerials" | "colorgroup" => group = None,
                _ => {}
            },
            Ev::Text(_) => {}
        }
    }
    m
}

fn slicer(zip: &[u8], names: &[String]) -> Slicer {
    let mut s = Slicer::default();
    let file = |n: &str| -> Option<String> {
        let real = names.iter().find(|x| x.eq_ignore_ascii_case(n))?;
        crate::zip::read(zip, real)
            .ok()
            .flatten()
            .map(|d| String::from_utf8_lossy(&d).into_owned())
    };
    // filament colors: Bambu Studio / Orca (JSON), PrusaSlicer (INI comments)
    if let Some(j) = file("Metadata/project_settings.config")
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    {
        if let Some(a) = j["filament_colour"].as_array() {
            s.filaments = a
                .iter()
                .map(|c| c.as_str().and_then(hex_color).unwrap_or(NEUTRAL))
                .collect();
        }
    }
    if let Some(t) = file("Metadata/Slic3r_PE.config") {
        let value = |key: &str| {
            t.lines().find_map(|l| {
                let (k, v) = l.trim_start_matches(';').split_once('=')?;
                (k.trim() == key).then(|| v.trim().to_string())
            })
        };
        let filament = value("filament_colour").unwrap_or_default();
        let extruder = value("extruder_colour").unwrap_or_default();
        let f: Vec<&str> = filament.split(';').collect();
        // a set extruder color wins over the filament color, like in PrusaSlicer
        s.filaments = extruder
            .split(';')
            .enumerate()
            .map(|(i, e)| {
                hex_color(e)
                    .or_else(|| f.get(i).and_then(|x| hex_color(x)))
                    .unwrap_or(NEUTRAL)
            })
            .collect();
        if extruder.is_empty() {
            s.filaments = f.iter().map(|x| hex_color(x).unwrap_or(NEUTRAL)).collect();
        }
    }
    // which object / part prints with which filament
    if let Some(t) = file("Metadata/model_settings.config") {
        let mut current: Vec<String> = Vec::new();
        for ev in Xml::new(&t) {
            match ev {
                Ev::Start(n @ ("object" | "part"), a, empty) => {
                    if !empty {
                        current.push(format!("{n}:{}", attr(&a, "id").unwrap_or("")));
                    }
                }
                Ev::Start("metadata", a, _) if attr(&a, "key") == Some("extruder") => {
                    if let (Some(c), Some(e)) = (
                        current.last(),
                        attr(&a, "value").and_then(|v| v.parse().ok()),
                    ) {
                        s.extruder.insert(c.clone(), e);
                    }
                }
                Ev::End("object" | "part") => {
                    current.pop();
                }
                _ => {}
            }
        }
    }
    if let Some(t) = file("Metadata/Slic3r_PE_model.config") {
        let mut object = String::new();
        let mut volume: Option<(usize, usize)> = None;
        for ev in Xml::new(&t) {
            match ev {
                Ev::Start("object", a, _) => object = attr(&a, "id").unwrap_or("").to_string(),
                Ev::Start("volume", a, _) => {
                    let n = |k| attr(&a, k).and_then(|x| x.parse().ok()).unwrap_or(0);
                    volume = Some((n("firstid"), n("lastid")));
                }
                Ev::End("volume") => volume = None,
                Ev::Start("metadata", a, _) if attr(&a, "key") == Some("extruder") => {
                    let e: usize = attr(&a, "value").and_then(|v| v.parse().ok()).unwrap_or(0);
                    match volume {
                        Some((first, last)) if e > 0 => s
                            .volumes
                            .entry(object.clone())
                            .or_default()
                            .push((first, last, e)),
                        None if e > 0 => {
                            s.extruder.insert(format!("object:{object}"), e);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
    s
}

fn threemf(zip: &[u8]) -> Result<(Vec<Tri>, Option<Vec<u8>>), String> {
    let names = crate::zip::names(zip).map_err(|_| "Keine gültige 3MF-Datei".to_string())?;
    let find = |n: &str| {
        names
            .iter()
            .find(|x| x.trim_start_matches('/').eq_ignore_ascii_case(n))
            .cloned()
    };
    // root model from the package relationships, else the usual place
    let root = find("_rels/.rels")
        .and_then(|r| crate::zip::read(zip, &r).ok().flatten())
        .and_then(|d| {
            let t = String::from_utf8_lossy(&d).into_owned();
            Xml::new(&t).find_map(|ev| match ev {
                Ev::Start("Relationship", a, _)
                    if attr(&a, "Type").is_some_and(|x| x.ends_with("/3dmodel")) =>
                {
                    attr(&a, "Target").map(|x| x.trim_start_matches('/').to_string())
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| "3D/3dmodel.model".into());
    let thumb = [
        "Metadata/plate_1.png",
        "Metadata/thumbnail.png",
        "Thumbnails/thumbnail.png",
        "Metadata/plate_1_small.png",
    ]
    .iter()
    .find_map(|n| find(n).and_then(|x| crate::zip::read(zip, &x).ok().flatten()))
    .filter(|d| d.starts_with(b"\x89PNG"));
    let mut files: HashMap<String, ModelFile> = HashMap::new();
    let load = |path: &str, files: &mut HashMap<String, ModelFile>| -> Result<(), String> {
        let key = path.to_lowercase();
        if let std::collections::hash_map::Entry::Vacant(slot) = files.entry(key) {
            let data = match find(path) {
                Some(real) => crate::zip::read(zip, &real)?.unwrap_or_default(),
                None => Vec::new(),
            };
            slot.insert(parse_model(&String::from_utf8_lossy(&data)));
        }
        Ok(())
    };
    load(&root, &mut files)?;
    // models in other files (Bambu Studio keeps each object in 3D/Objects/*.model)
    let mut todo: Vec<String> = files
        .values()
        .flat_map(|f| f.objects.values())
        .flat_map(|o| o.components.iter().filter_map(|c| c.0.clone()))
        .collect();
    while let Some(p) = todo.pop() {
        if !files.contains_key(&p.to_lowercase()) {
            load(&p, &mut files)?;
            todo.extend(
                files[&p.to_lowercase()]
                    .objects
                    .values()
                    .flat_map(|o| o.components.iter().filter_map(|c| c.0.clone())),
            );
        }
    }
    let s = slicer(zip, &names);
    let mut out = Vec::new();
    let root_key = root.to_lowercase();
    let items = files[&root_key].build.clone();
    for (id, m) in items {
        emit(&files, &s, &root_key, &id, &m, &id, None, 0, &mut out);
        if out.len() > MAX_TRIANGLES {
            break;
        }
    }
    Ok((out, thumb))
}

#[allow(clippy::too_many_arguments)]
fn emit(
    files: &HashMap<String, ModelFile>,
    s: &Slicer,
    path: &str,
    id: &str,
    m: &[f32; 12],
    top: &str,
    part: Option<&str>,
    depth: u32,
    out: &mut Vec<Tri>,
) {
    let Some(file) = files.get(path) else { return };
    let Some(o) = file.objects.get(id) else {
        return;
    };
    if depth > 16 {
        return;
    }
    let group = |pid: &str, i: usize| file.groups.get(pid).and_then(|g| g.get(i)).copied();
    let object_extruder = part
        .and_then(|p| s.extruder.get(&format!("part:{p}")))
        .or_else(|| s.extruder.get(&format!("object:{top}")))
        .copied();
    let volumes = s.volumes.get(id);
    for (i, t) in o.tris.iter().enumerate() {
        if t.v.iter().any(|&v| v as usize >= o.verts.len()) {
            continue;
        }
        let c = (t.paint > 0)
            .then(|| s.filament(t.paint as usize))
            .flatten()
            .or_else(|| {
                t.pid
                    .as_deref()
                    .and_then(|p| group(p, t.p1.unwrap_or(o.pindex)))
            })
            .or_else(|| o.pid.as_deref().and_then(|p| group(p, o.pindex)))
            .or_else(|| {
                let e = volumes
                    .and_then(|v| v.iter().find(|x| (x.0..=x.1).contains(&i)).map(|x| x.2))
                    .or(object_extruder)?;
                s.filament(e)
            })
            .unwrap_or(NEUTRAL);
        out.push(Tri {
            p: t.v.map(|v| apply(m, o.verts[v as usize])),
            c,
        });
    }
    for (cpath, cid, cm) in &o.components {
        let p = cpath
            .as_ref()
            .map(|x| x.to_lowercase())
            .unwrap_or_else(|| path.to_string());
        emit(
            files,
            s,
            &p,
            cid,
            &then(cm, m),
            top,
            Some(cid),
            depth + 1,
            out,
        );
    }
}

// ---------- minimal XML reader ----------

pub(crate) enum Ev<'a> {
    /// local name, attributes (local name, raw value), self-closing
    Start(&'a str, Vec<(&'a str, &'a str)>, bool),
    End(&'a str),
    Text(&'a str),
}

fn local(n: &str) -> &str {
    n.rsplit(':').next().unwrap_or(n)
}

fn attr<'a>(a: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    a.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

pub(crate) struct Xml<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Xml<'a> {
    pub(crate) fn new(s: &'a str) -> Self {
        Xml {
            s: s.trim_start_matches('\u{feff}'),
            i: 0,
        }
    }

    fn skip_past(&mut self, end: &str) {
        self.i = self.s[self.i..]
            .find(end)
            .map(|p| self.i + p + end.len())
            .unwrap_or(self.s.len());
    }
}

impl<'a> Iterator for Xml<'a> {
    type Item = Ev<'a>;

    fn next(&mut self) -> Option<Ev<'a>> {
        loop {
            let s = self.s;
            let b = s.as_bytes();
            if self.i >= b.len() {
                return None;
            }
            if b[self.i] != b'<' {
                let start = self.i;
                self.i = s[start..].find('<').map(|p| start + p).unwrap_or(b.len());
                let t = &s[start..self.i];
                if !t.trim().is_empty() {
                    return Some(Ev::Text(t));
                }
                continue;
            }
            let rest = &s[self.i..];
            if rest.starts_with("<?") {
                self.skip_past("?>");
            } else if rest.starts_with("<!--") {
                self.skip_past("-->");
            } else if rest.starts_with("<![CDATA[") {
                let start = self.i + 9;
                self.skip_past("]]>");
                return Some(Ev::Text(&s[start..self.i.saturating_sub(3).max(start)]));
            } else if rest.starts_with("<!") {
                self.skip_past(">");
            } else if rest.starts_with("</") {
                let start = self.i + 2;
                self.skip_past(">");
                return Some(Ev::End(local(
                    s[start..self.i.saturating_sub(1).max(start)].trim(),
                )));
            } else {
                // start tag
                let mut j = self.i + 1;
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' && b[j] != b'/' {
                    j += 1;
                }
                let name = local(&s[self.i + 1..j]);
                let mut attrs = Vec::new();
                loop {
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j >= b.len() {
                        self.i = j;
                        return Some(Ev::Start(name, attrs, true));
                    }
                    if b[j] == b'>' {
                        self.i = j + 1;
                        return Some(Ev::Start(name, attrs, false));
                    }
                    if b[j] == b'/' {
                        self.i = (j + 2).min(b.len());
                        return Some(Ev::Start(name, attrs, true));
                    }
                    let ks = j;
                    while j < b.len()
                        && b[j] != b'='
                        && !b[j].is_ascii_whitespace()
                        && b[j] != b'>'
                        && b[j] != b'/'
                    {
                        j += 1;
                    }
                    let key = local(&s[ks..j]);
                    while j < b.len() && (b[j].is_ascii_whitespace() || b[j] == b'=') {
                        j += 1;
                    }
                    if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                        let q = b[j];
                        let vs = j + 1;
                        let ve = b[vs..]
                            .iter()
                            .position(|&c| c == q)
                            .map(|p| vs + p)
                            .unwrap_or(b.len());
                        attrs.push((key, &s[vs..ve]));
                        j = (ve + 1).min(b.len());
                    } else if ks == j {
                        j += 1; // stray character
                    }
                }
            }
        }
    }
}

// ---------- drawing ----------

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt();
    if l > 0.0 {
        a.map(|x| x / l)
    } else {
        a
    }
}
fn add(a: V3, b: V3, k: f32) -> V3 {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}
fn to_lin(c: u8) -> f32 {
    (c as f32 / 255.0).powf(2.2)
}
fn to_srgb(x: f32) -> u8 {
    (x.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8
}

/// Background: white at the top, a light grey at the bottom.
fn background(y: u32, h: u32) -> Rgb {
    let t = y as f32 / h as f32;
    [0, 1, 2].map(|i| {
        let top = [255.0, 255.0, 255.0][i];
        let bottom = [236.0, 239.0, 243.0][i];
        (top + (bottom - top) * t).round() as u8
    })
}

pub(crate) fn draw(tris: &[Tri], size: u32) -> Vec<u8> {
    let w = (size * SS) as usize;
    // camera: from the front right, a bit from above (Z is up, as in slicers)
    let (az, el) = (32f32.to_radians(), 28f32.to_radians());
    let eye = [el.cos() * az.sin(), -el.cos() * az.cos(), el.sin()];
    let right = [az.cos(), az.sin(), 0.0];
    let up = cross(eye, right);
    let key = norm(add(add(eye, up, 1.1), right, -0.6));
    let fill = norm(add(add(eye, up, -0.2), right, 0.9));
    let half = norm(add(key, eye, 1.0));

    let (mut x0, mut x1, mut y0, mut y1, mut z0, mut z1) =
        (f32::MAX, f32::MIN, f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for t in tris {
        for p in t.p {
            if p.iter().all(|v| v.is_finite()) {
                let (x, y, z) = (dot(p, right), dot(p, up), dot(p, eye));
                (x0, x1, y0, y1, z0, z1) = (
                    x0.min(x),
                    x1.max(x),
                    y0.min(y),
                    y1.max(y),
                    z0.min(z),
                    z1.max(z),
                );
            }
        }
    }
    let mut zbuf = vec![f32::NEG_INFINITY; w * w];
    let mut col = vec![[0u8; 3]; w * w];
    if x0 <= x1 {
        let scale = w as f32 * 0.84 / (x1 - x0).max(y1 - y0).max(1e-6);
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let half_w = w as f32 / 2.0;
        for t in tris {
            if !t.p.iter().flatten().all(|v| v.is_finite()) {
                continue;
            }
            let mut n = norm(cross(sub(t.p[1], t.p[0]), sub(t.p[2], t.p[0])));
            if dot(n, eye) < 0.0 {
                n = n.map(|x| -x); // two-sided: wrongly oriented faces still get light
            }
            let light = 0.28 + 0.62 * dot(n, key).max(0.0) + 0.2 * dot(n, fill).max(0.0);
            let spec = 0.22 * dot(n, half).max(0.0).powi(28);
            // black filament stays a little lighter than black, so its shape shows
            let c = t.c.map(|v| to_srgb(to_lin(v).max(0.03) * light + spec));
            let s = t.p.map(|p| {
                (
                    half_w + (dot(p, right) - cx) * scale,
                    half_w - (dot(p, up) - cy) * scale,
                    dot(p, eye),
                )
            });
            let area =
                (s[1].0 - s[0].0) * (s[2].1 - s[0].1) - (s[2].0 - s[0].0) * (s[1].1 - s[0].1);
            if area.abs() < 1e-9 {
                continue;
            }
            let bx0 = s
                .iter()
                .map(|p| p.0)
                .fold(f32::MAX, f32::min)
                .floor()
                .max(0.0) as usize;
            let bx1 = (s.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil() as isize)
                .min(w as isize - 1);
            let by0 = s
                .iter()
                .map(|p| p.1)
                .fold(f32::MAX, f32::min)
                .floor()
                .max(0.0) as usize;
            let by1 = (s.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil() as isize)
                .min(w as isize - 1);
            if bx1 < 0 || by1 < 0 {
                continue;
            }
            let inv = 1.0 / area;
            for y in by0..=by1 as usize {
                let py = y as f32 + 0.5;
                for x in bx0..=bx1 as usize {
                    let px = x as f32 + 0.5;
                    let w0 = ((s[1].0 - px) * (s[2].1 - py) - (s[2].0 - px) * (s[1].1 - py)) * inv;
                    let w1 = ((s[2].0 - px) * (s[0].1 - py) - (s[0].0 - px) * (s[2].1 - py)) * inv;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let z = w0 * s[0].2 + w1 * s[1].2 + w2 * s[2].2;
                    let i = y * w + x;
                    if z > zbuf[i] {
                        zbuf[i] = z;
                        col[i] = c;
                    }
                }
            }
        }
    }
    // outline: silhouette and depth steps (parts in front of others)
    let step = (z1 - z0).abs().max(1e-6) * 0.05;
    let mut out = col.clone();
    for y in 0..w {
        for x in 0..w {
            let i = y * w + x;
            if zbuf[i] == f32::NEG_INFINITY {
                out[i] = background((y / SS as usize) as u32, size);
                continue;
            }
            let mut edge = 1.0f32;
            for (dx, dy) in [
                (-1i32, 0i32),
                (1, 0),
                (0, -1),
                (0, 1),
                (-2, 0),
                (2, 0),
                (0, -2),
                (0, 2),
            ] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= w as i32 {
                    continue;
                }
                let nz = zbuf[ny as usize * w + nx as usize];
                if nz == f32::NEG_INFINITY {
                    edge = edge.min(0.55);
                } else if zbuf[i] - nz > step {
                    edge = edge.min(0.7);
                }
            }
            if edge < 1.0 {
                out[i] = col[i].map(|v| (v as f32 * edge) as u8);
            }
        }
    }
    // downsample (box filter) and encode
    let n = size as usize;
    let mut img = Vec::with_capacity(n * n * 3);
    let ss = SS as usize;
    for y in 0..n {
        for x in 0..n {
            let mut acc = [0u32; 3];
            for sy in 0..ss {
                for sx in 0..ss {
                    let p = out[(y * ss + sy) * w + x * ss + sx];
                    for k in 0..3 {
                        acc[k] += p[k] as u32;
                    }
                }
            }
            img.extend(acc.map(|a| (a / (ss * ss) as u32) as u8));
        }
    }
    let mut png_out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_out, size, size);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        if let Ok(mut wr) = enc.write_header() {
            let _ = wr.write_image_data(&img);
        }
    }
    png_out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(png_data: &[u8]) -> (u32, Vec<u8>) {
        let dec = png::Decoder::new(std::io::Cursor::new(png_data));
        let mut r = dec.read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, buf)
    }

    /// Share of pixels whose hue is clearly the given channel's.
    fn share(img: &[u8], ch: usize) -> f32 {
        let px = img.chunks(3);
        let n = px
            .clone()
            .filter(|p| (0..3).all(|k| k == ch || p[ch] as i32 > p[k] as i32 + 40))
            .count();
        n as f32 / (img.len() / 3) as f32
    }

    fn cube(o: V3, s: f32) -> (Vec<V3>, Vec<[u32; 3]>) {
        let v: Vec<V3> = (0..8)
            .map(|i| {
                [
                    o[0] + s * (i & 1) as f32,
                    o[1] + s * ((i >> 1) & 1) as f32,
                    o[2] + s * ((i >> 2) & 1) as f32,
                ]
            })
            .collect();
        let f = vec![
            [0, 2, 1],
            [1, 2, 3],
            [4, 5, 6],
            [5, 7, 6],
            [0, 1, 4],
            [1, 5, 4],
            [2, 6, 3],
            [3, 6, 7],
            [0, 4, 2],
            [2, 4, 6],
            [1, 3, 5],
            [3, 7, 5],
        ];
        (v, f)
    }

    fn binary_stl() -> Vec<u8> {
        let (v, f) = cube([0.0; 3], 10.0);
        let mut d = vec![0u8; 80];
        d.extend((f.len() as u32).to_le_bytes());
        for t in f {
            d.extend([0u8; 12]);
            for i in t {
                for c in v[i as usize] {
                    d.extend(c.to_le_bytes());
                }
            }
            d.extend([0u8; 2]);
        }
        d
    }

    #[test]
    fn stl_binary_and_ascii() {
        let png_data = render("teil.stl", &binary_stl()).unwrap();
        let (w, img) = decode(&png_data);
        assert_eq!(w, SIZE);
        // middle is the grey model, corner is background
        let mid = (SIZE as usize / 2 * SIZE as usize + SIZE as usize / 2) * 3;
        assert!(img[mid] < 200, "model visible");
        assert!(img[0] > 250, "white background");

        let ascii = "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
        assert_eq!(stl(ascii.as_bytes()).unwrap().len(), 1);
        // a binary STL whose header starts with "solid" is still read as binary
        let mut b = binary_stl();
        b[..5].copy_from_slice(b"solid");
        assert_eq!(stl(&b).unwrap().len(), 12);
    }

    #[test]
    fn obj_with_vertex_colors() {
        let o = "v 0 0 0 1 0 0\nv 1 0 0 1 0 0\nv 1 1 0 1 0 0\nv 0 1 0 1 0 0\nf 1 2 3 4\n";
        let t = obj(o.as_bytes());
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].c, [255, 0, 0]);
    }

    fn mesh_xml(v: &[V3], f: &[[u32; 3]], tri_attr: &dyn Fn(usize) -> String) -> String {
        let vs: String = v
            .iter()
            .map(|p| format!("<vertex x=\"{}\" y=\"{}\" z=\"{}\"/>", p[0], p[1], p[2]))
            .collect();
        let ts: String = f
            .iter()
            .enumerate()
            .map(|(i, t)| {
                format!(
                    "<triangle v1=\"{}\" v2=\"{}\" v3=\"{}\" {}/>",
                    t[0],
                    t[1],
                    t[2],
                    tri_attr(i)
                )
            })
            .collect();
        format!("<mesh><vertices>{vs}</vertices><triangles>{ts}</triangles></mesh>")
    }

    fn zip(files: &[(&str, String)]) -> Vec<u8> {
        let mut w = crate::zip::Writer::new(
            chrono::NaiveDate::from_ymd_opt(2026, 12, 8)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
        );
        for (n, d) in files {
            w.add(n, d.as_bytes()).unwrap();
        }
        w.finish()
    }

    const RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;

    #[test]
    fn threemf_materials() {
        let (v, f) = cube([0.0; 3], 10.0);
        // object in red base material, two faces blue from a color group
        let mesh = mesh_xml(&v, &f, &|i| {
            if i < 2 {
                "pid=\"2\" p1=\"0\"".into()
            } else {
                String::new()
            }
        });
        let model = format!(
            r##"<?xml version="1.0" encoding="UTF-8"?>
<model unit="millimeter" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:m="http://schemas.microsoft.com/3dmanufacturing/material/2015/02">
<resources><basematerials id="1"><base name="Rot" displaycolor="#FF0000FF"/></basematerials>
<m:colorgroup id="2"><m:color color="#0000FF"/></m:colorgroup>
<object id="3" type="model" pid="1" pindex="0">{mesh}</object></resources>
<build><item objectid="3" transform="1 0 0 0 1 0 0 0 1 5 5 0"/></build></model>"##
        );
        let z = zip(&[("_rels/.rels", RELS.into()), ("3D/3dmodel.model", model)]);
        let (t, _) = threemf(&z).unwrap();
        assert_eq!(t.len(), 12);
        assert_eq!(t[0].c, [0, 0, 255]);
        assert_eq!(t[5].c, [255, 0, 0]);
        assert_eq!(t[0].p[0], [5.0, 5.0, 0.0], "build transform applied");
        let (_, img) = decode(&render("x.3mf", &z).unwrap());
        assert!(share(&img, 0) > 0.05, "red visible");
    }

    #[test]
    fn bambu_project_colors_and_paint() {
        let (v, f) = cube([0.0; 3], 10.0);
        let (v2, f2) = cube([0.0; 3], 10.0);
        // part 1: paint the first face with filament 3 (leaf state 3 → nibble "C" + "0"), part 2: extruder 2
        let mesh1 = mesh_xml(&v, &f, &|i| {
            if i == 0 {
                "paint_color=\"0C\"".into()
            } else {
                String::new()
            }
        });
        let mesh2 = mesh_xml(&v2, &f2, &|_| String::new());
        let objects = format!(
            r#"<model xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources><object id="1" type="model">{mesh1}</object><object id="2" type="model">{mesh2}</object></resources></model>"#
        );
        let root = r#"<model xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02" xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06"><resources>
<object id="5" type="model"><components><component p:path="/3D/Objects/object_1.model" objectid="1" transform="1 0 0 0 1 0 0 0 1 0 0 0"/><component p:path="/3D/Objects/object_1.model" objectid="2" transform="1 0 0 0 1 0 0 0 1 20 0 0"/></components></object>
</resources><build><item objectid="5" transform="1 0 0 0 1 0 0 0 1 100 100 0" printable="1"/></build></model>"#;
        let settings = r#"<?xml version="1.0" encoding="UTF-8"?><config><object id="5"><metadata key="name" value="Teil"/><metadata key="extruder" value="1"/>
<part id="1" subtype="normal_part"><metadata key="name" value="a"/></part><part id="2" subtype="normal_part"><metadata key="extruder" value="2"/></part></object></config>"#;
        let project = r##"{"filament_colour": ["#FFFFFF", "#00FF00", "#FF0000"]}"##;
        let z = zip(&[
            ("_rels/.rels", RELS.into()),
            ("3D/3dmodel.model", root.into()),
            ("3D/Objects/object_1.model", objects),
            ("Metadata/model_settings.config", settings.into()),
            ("Metadata/project_settings.config", project.into()),
        ]);
        let (t, _) = threemf(&z).unwrap();
        assert_eq!(t.len(), 24);
        assert_eq!(t[0].c, [255, 0, 0], "painted with filament 3");
        assert_eq!(
            t[1].c,
            [255, 255, 255],
            "part 1 uses the object's filament 1"
        );
        assert_eq!(t[12].c, [0, 255, 0], "part 2 uses filament 2");
        assert_eq!(
            t[12].p[0],
            [120.0, 100.0, 0.0],
            "component and build transforms"
        );
    }

    #[test]
    fn prusa_volumes() {
        let (v, f) = cube([0.0; 3], 10.0);
        let mesh = mesh_xml(&v, &f, &|i| {
            if i == 11 {
                "slic3rpe:mmu_segmentation=\"8\"".into()
            } else {
                String::new()
            }
        });
        let model = format!(
            r#"<model xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources><object id="1" type="model">{mesh}</object></resources><build><item objectid="1"/></build></model>"#
        );
        let cfg = r#"<config><object id="1" instances_count="1"><metadata type="object" key="extruder" value="1"/>
<volume firstid="0" lastid="5"><metadata type="volume" key="extruder" value="0"/></volume><volume firstid="6" lastid="11"><metadata type="volume" key="extruder" value="3"/></volume></object></config>"#;
        let ini =
            "; extruder_colour = \"\";#00FF00;\n; filament_colour = #FFFF00;#FFFFFF;#0000FF\n";
        let z = zip(&[
            ("3D/3dmodel.model", model),
            ("Metadata/Slic3r_PE_model.config", cfg.into()),
            ("Metadata/Slic3r_PE.config", ini.into()),
        ]);
        let (t, _) = threemf(&z).unwrap();
        assert_eq!(
            t[0].c,
            [255, 255, 0],
            "volume 0 inherits the object's extruder 1"
        );
        assert_eq!(t[6].c, [0, 0, 255], "volume 2 extruder 3");
        assert_eq!(
            t[11].c,
            [0, 255, 0],
            "painted extruder 2: extruder color wins"
        );
    }

    #[test]
    fn paint_tree() {
        assert_eq!(paint_state("4"), 1);
        assert_eq!(paint_state("8"), 2);
        assert_eq!(
            paint_state("1C"),
            4,
            "nibbles from the end: C = state 3, then 1 → 3 + 1"
        );
        // split in 4 (nibble 3), three children filament 2, one unpainted
        assert_eq!(paint_state("8883"), 2);
    }

    #[test]
    fn amf_colors_and_sliced_thumbnail() {
        let a = r#"<?xml version="1.0"?><amf unit="millimeter"><material id="1"><color><r>0</r><g>0</g><b>1</b></color></material>
<object id="0"><mesh><vertices><vertex><coordinates><x>0</x><y>0</y><z>0</z></coordinates></vertex><vertex><coordinates><x>1</x><y>0</y><z>0</z></coordinates></vertex><vertex><coordinates><x>0</x><y>1</y><z>0</z></coordinates></vertex></vertices>
<volume materialid="1"><triangle><v1>0</v1><v2>1</v2><v3>2</v3></triangle></volume></mesh></object></amf>"#;
        let t = amf(a.as_bytes()).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].c, [0, 0, 255]);
        assert_eq!(t[0].p[1], [1.0, 0.0, 0.0]);

        // sliced file without mesh: its own thumbnail
        let thumb = draw(&[], 8);
        let mut w = crate::zip::Writer::new(
            chrono::NaiveDate::from_ymd_opt(2026, 12, 8)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
        );
        w.add("3D/3dmodel.model", b"<model><resources/><build/></model>")
            .unwrap();
        w.add("Metadata/plate_1.png", &thumb).unwrap();
        assert_eq!(render("teil.gcode.3mf", &w.finish()).unwrap(), thumb);
        assert!(render("leer.stl", b"nothing").is_err());
    }
}
