//! Preview pictures of 3D models: STL, 3MF, OBJ and AMF are drawn with a small software
//! renderer (z-buffer, flat shading, outline) into a square PNG. Colors come from the file:
//! 3MF materials and color groups, filament colors and painted faces of Bambu Studio / Orca
//! Slicer and PrusaSlicer projects, AMF materials, OBJ vertex colors. Without colors the model
//! is drawn in a neutral grey.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

/// Edge length of the preview in pixels (eBay wants at least 500).
pub const SIZE: u32 = 1000;
/// Supersampling factor per axis (anti-aliasing).
const SS: u32 = 2;
/// More triangles than this are not drawn (memory, time).
const MAX_TRIANGLES: usize = 8_000_000;
// Customer files are drawn too, and a small file can describe a huge model: a ZIP that unpacks
// to gigabytes, parts that contain each other, faces that cover the whole picture.
const MAX_VERTICES: usize = 3 * MAX_TRIANGLES;
/// Objects, components, build items, materials (each, and again when the model is put together).
const MAX_PARTS: usize = 100_000;
/// Everything unpacked from one file together, one model in it (only one is held at a time), and one
/// settings file or thumbnail.
const MAX_UNPACKED: usize = 1024 * 1024 * 1024;
const MAX_MODEL: usize = 512 * 1024 * 1024;
const MAX_SETTINGS: usize = 16 * 1024 * 1024;
/// Rows and pixels visited while drawing (500 times the whole picture).
const MAX_PIXELS: u64 = 2_000_000_000;
const TOO_BIG: &str = "Das Modell ist zu groß oder zu verschachtelt für eine Vorschau";
const NEUTRAL: [u8; 3] = [0x9a, 0xa3, 0xae];

type Rgb = [u8; 3];
type V3 = [f32; 3];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Tri {
    p: [V3; 3],
    c: Rgb,
    /// Index of its `Part` (3MF only, else 0).
    part: u32,
}

/// 3D model files Layra can draw.
pub fn is_model(name: &str) -> bool {
    let n = name.to_lowercase();
    [".stl", ".3mf", ".obj", ".amf"]
        .iter()
        .any(|e| n.ends_with(e))
}

/// What a file may still use up while it is read.
struct Budget {
    tris: usize,
    verts: usize,
    parts: usize,
}

impl Budget {
    fn new() -> Self {
        Budget {
            tris: MAX_TRIANGLES,
            verts: MAX_VERTICES,
            parts: MAX_PARTS,
        }
    }
}

/// Uses up one of `left`.
fn take(left: &mut usize) -> Result<(), String> {
    *left = left.checked_sub(1).ok_or(TOO_BIG)?;
    Ok(())
}

/// Adds a triangle that will be drawn.
fn push(out: &mut Vec<Tri>, t: Tri) -> Result<(), String> {
    if out.len() >= MAX_TRIANGLES {
        return Err(format!(
            "Das Modell hat zu viele Dreiecke für eine Vorschau (mehr als {} Mio.)",
            MAX_TRIANGLES / 1_000_000
        ));
    }
    out.push(t);
    Ok(())
}

/// `render` off the async threads, one model after the other (a big one needs several hundred MB).
pub async fn render_async(name: String, data: Vec<u8>) -> Result<Vec<u8>, String> {
    static ONE: LazyLock<Arc<tokio::sync::Semaphore>> =
        LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
    let permit = ONE.clone().acquire_owned().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit; // held until the drawing is done, also when nobody waits any more
        render(&name, &data)
    })
    .await
    .map_err(|_| "Die Datei ließ sich nicht zeichnen".to_string())?
}

/// Size of a model, as the shop measures it for its estimate (in mm).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct Measure {
    pub volume_mm3: f64,
    pub area_mm2: f64,
    pub size_mm: [f64; 3],
}

/// Reads a model off the main threads, one at a time (like `render_async`).
async fn read_async<T: Send + 'static>(
    name: String,
    data: Vec<u8>,
    read: fn(&str, &[u8]) -> Result<T, String>,
) -> Result<T, String> {
    static ONE: LazyLock<Arc<tokio::sync::Semaphore>> =
        LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
    let permit = ONE.clone().acquire_owned().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read(&name, &data)
    })
    .await
    .map_err(|_| "Die Datei ließ sich nicht lesen".to_string())?
}

pub async fn measure_async(name: String, data: Vec<u8>) -> Result<Measure, String> {
    read_async(name, data, measure).await
}

pub async fn parts_async(name: String, data: Vec<u8>) -> Result<Vec<[f64; 3]>, String> {
    read_async(name, data, parts).await
}

/// Size of the box around the triangles.
fn bounds(tris: &[Tri]) -> [f64; 3] {
    let mut lo = [f64::MAX; 3];
    let mut hi = [f64::MIN; 3];
    for p in tris.iter().flat_map(|t| t.p) {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k] as f64);
            hi[k] = hi[k].max(p[k] as f64);
        }
    }
    [0, 1, 2].map(|k| (hi[k] - lo[k]).max(0.0))
}

/// Sizes (mm) of the parts in a file: every object on the plates of a 3MF, else the whole model.
pub fn parts(name: &str, data: &[u8]) -> Result<Vec<[f64; 3]>, String> {
    let (tris, ends) = if is_3mf(name, data) {
        let o = threemf_objects(data)?;
        (o.tris, o.ends)
    } else {
        let tris = triangles(name, data)?.0;
        let end = tris.len();
        (tris, vec![end])
    };
    let mut from = 0;
    let mut out = Vec::new();
    for end in ends {
        if end > from {
            out.push(bounds(&tris[from..end]));
        }
        from = end;
    }
    if out.is_empty() {
        return Err("Im Modell sind keine Dreiecke".into());
    }
    Ok(out)
}

/// Volume (closed mesh), surface and bounding box of a model.
pub fn measure(name: &str, data: &[u8]) -> Result<Measure, String> {
    let tris = triangles(name, data)?.0;
    if tris.is_empty() {
        return Err("Im Modell sind keine Dreiecke".into());
    }
    let (mut vol, mut area) = (0.0f64, 0.0f64);
    for t in &tris {
        let [a, b, c] = t.p.map(|v| v.map(f64::from));
        vol += (a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])) / 6.0;
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let w = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let x = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
        area += (x[0] * x[0] + x[1] * x[1] + x[2] * x[2]).sqrt() / 2.0;
    }
    Ok(Measure { volume_mm3: vol.abs(), area_mm2: area, size_mm: bounds(&tris) })
}

/// A 3MF by its name or, whatever it is called, by its content.
fn is_3mf(name: &str, data: &[u8]) -> bool {
    let n = name.to_lowercase();
    n.ends_with(".3mf") || (data.starts_with(b"PK\x03\x04") && !n.ends_with(".amf"))
}

fn triangles(name: &str, data: &[u8]) -> Result<(Vec<Tri>, Option<Vec<u8>>), String> {
    let n = name.to_lowercase();
    Ok(if is_3mf(name, data) {
        threemf(data)?
    } else if n.ends_with(".amf") {
        (amf(data)?, None)
    } else if n.ends_with(".obj") {
        (obj(data)?, None)
    } else {
        (stl(data)?, None)
    })
}

/// Draws the model as PNG. Sliced files without geometry (.gcode.3mf) give their own thumbnail.
pub fn render(name: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let (tris, thumb) = triangles(name, data)?;
    if tris.is_empty() {
        return thumb.ok_or_else(|| "Im Modell sind keine Dreiecke".to_string());
    }
    draw(&tris, SIZE, MAX_PIXELS)
        .ok_or_else(|| "Das Modell ist zu aufwendig für eine Vorschau".to_string())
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
        let mut out = Vec::with_capacity(n.min(MAX_TRIANGLES));
        for i in 0..n {
            let o = 84 + i * 50 + 12;
            let v = |k: usize| {
                [
                    f32_at(d, o + k * 12),
                    f32_at(d, o + k * 12 + 4),
                    f32_at(d, o + k * 12 + 8),
                ]
            };
            push(
                &mut out,
                Tri {
                    p: [v(0), v(1), v(2)],
                    c: NEUTRAL,
                    part: 0,
                },
            )?;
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
                    push(
                        &mut out,
                        Tri {
                            p: [pts[0], pts[k], pts[k + 1]],
                            c: NEUTRAL,
                            part: 0,
                        },
                    )?;
                }
            }
            pts.clear();
        }
    }
    Ok(out)
}

fn obj(d: &[u8]) -> Result<Vec<Tri>, String> {
    let text = String::from_utf8_lossy(d);
    let mut verts: Vec<(V3, Option<Rgb>)> = Vec::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut it = line.split_ascii_whitespace();
        match it.next() {
            Some("v") => {
                let n: Vec<f32> = it.filter_map(|x| x.parse().ok()).take(6).collect();
                if n.len() >= 3 {
                    // "v x y z r g b": vertex colors (0..1) written by many tools
                    let c = (n.len() >= 6).then(|| {
                        [n[3], n[4], n[5]].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8)
                    });
                    verts.push(([n[0], n[1], n[2]], c));
                }
            }
            Some("f") => {
                let mut idx = it
                    .filter_map(|t| t.split('/').next()?.parse::<i64>().ok())
                    .filter_map(|i| {
                        let i = if i < 0 { (verts.len() as i64).checked_add(i)? } else { i - 1 };
                        (0..verts.len() as i64).contains(&i).then_some(i as usize)
                    });
                let (Some(first), Some(mut last)) = (idx.next(), idx.next()) else {
                    continue;
                };
                for next in idx {
                    let t = [first, last, next];
                    last = next;
                    let c = match t.map(|i| verts[i].1) {
                        [Some(a), Some(b), Some(c)] => {
                            [0, 1, 2].map(|j| ((a[j] as u16 + b[j] as u16 + c[j] as u16) / 3) as u8)
                        }
                        _ => NEUTRAL,
                    };
                    push(
                        &mut out,
                        Tri {
                            p: t.map(|i| verts[i].0),
                            c,
                            part: 0,
                        },
                    )?;
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn amf(d: &[u8]) -> Result<Vec<Tri>, String> {
    // AMF may be zipped (one .amf file inside)
    let unzipped;
    let d = if d.starts_with(b"PK\x03\x04") {
        let name = crate::zip::names(d)?
            .into_iter()
            .find(|n| !n.ends_with('/'))
            .ok_or("Leere AMF-Datei")?;
        unzipped = crate::zip::Reader::new(d, MAX_UNPACKED)?
            .read(&name, MAX_MODEL)?
            .unwrap_or_default();
        &unzipped[..]
    } else {
        d
    };
    let text = String::from_utf8_lossy(d);
    let mut materials: HashMap<String, Rgb> = HashMap::new();
    let mut out = Vec::new();
    let mut budget = Budget::new();
    let mut stack: Vec<&str> = Vec::new();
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
                    if stack.len() >= 64 {
                        return Err(TOO_BIG.into());
                    }
                    stack.push(name);
                }
            }
            Ev::Text(t) => {
                let parent = stack.iter().rev().nth(1).copied();
                let v = || t.trim().parse::<f32>().unwrap_or(0.0);
                match (stack.last().copied(), parent) {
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
                    "vertex" => {
                        take(&mut budget.verts)?;
                        verts.push(vert);
                    }
                    "triangle" => {
                        take(&mut budget.tris)?;
                        volume_tris.push(tri);
                    }
                    "color" => {
                        let c = color.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
                        match stack.last().copied() {
                            Some("material") => {
                                take(&mut budget.parts)?;
                                materials.insert(material_id.clone(), c);
                            }
                            Some("object") => object_color = Some(c),
                            Some("volume") => volume_color = Some(c),
                            _ => {}
                        }
                    }
                    "volume" => {
                        let c = volume_color.or(object_color).unwrap_or(NEUTRAL);
                        for t in volume_tris.drain(..) {
                            if t.iter().all(|&i| i < verts.len()) {
                                push(
                                    &mut out,
                                    Tri {
                                        p: t.map(|i| verts[i]),
                                        c,
                                        part: 0,
                                    },
                                )?;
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
    /// Index into `ModelFile::pids`, plus one (0 = none).
    pid: u32,
    p1: Option<u32>,
    /// Filament painted on the face (Bambu/Orca "paint_color", PrusaSlicer "mmu_segmentation").
    paint: u8,
}

#[derive(Default)]
struct Object {
    verts: Vec<V3>,
    tris: Vec<MeshTri>,
    components: Vec<(Option<String>, String, [f32; 12])>,
    name: String,
    pid: Option<String>,
    pindex: usize,
}

#[derive(Default)]
struct ModelFile {
    objects: HashMap<String, Object>,
    /// basematerials / colorgroup id → colors
    groups: HashMap<String, Vec<Rgb>>,
    /// Color groups that triangles refer to.
    pids: Vec<String>,
    build: Vec<(String, [f32; 12])>,
}

/// Slicer project data: filament colors and which object/part uses which filament.
#[derive(Default)]
struct Slicer {
    filaments: Vec<Rgb>,
    /// "object:5" or "part:5:1" (part 1 of object 5) → extruder (1-based)
    extruder: HashMap<String, usize>,
    /// Names of objects and parts, same keys.
    names: HashMap<String, String>,
    /// PrusaSlicer: object id → its volumes in the order of the triangles
    volumes: HashMap<String, Vec<Volume>>,
}

#[derive(Default)]
struct Volume {
    first: usize,
    last: usize,
    /// 0 = the one of the object
    extruder: usize,
    name: String,
}

/// What can have a color of its own: a part of an object, or what is painted on it with another
/// filament.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Part {
    pub name: String,
    /// Number of the filament in the slicer, 0 if the file has none.
    pub filament: usize,
    /// "#rrggbb", as drawn.
    pub color: String,
    /// The color comes from the file.
    pub known: bool,
}

/// More parts than this share the last one.
const MAX_COLORED: usize = 200;

#[derive(Default)]
struct Parts {
    list: Vec<Part>,
    ids: HashMap<(String, usize, Option<Rgb>), u32>,
}

impl Parts {
    /// Index of a part. `key` tells parts of the same name apart.
    fn id(&mut self, key: &str, name: &str, filament: usize, color: Option<Rgb>) -> u32 {
        let full = self.list.len() >= MAX_COLORED;
        let list = &mut self.list;
        *self.ids.entry((key.to_string(), filament, color)).or_insert_with(|| {
            if !full {
                let c = color.unwrap_or(NEUTRAL);
                list.push(Part { name: name.to_string(), filament, color: hex(c), known: color.is_some() });
            }
            list.len() as u32 - 1
        })
    }
}

fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Name of an object or part as shown: without file ending, not too long.
fn part_name(s: &str) -> String {
    let s = s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    let s = s.trim();
    let end = [".stl", ".step", ".stp", ".obj", ".3mf"].iter().find(|e| s.to_ascii_lowercase().ends_with(*e)).map_or(0, |e| e.len());
    s[..s.len() - end].chars().take(60).collect()
}

impl Slicer {
    fn filament(&self, extruder: usize) -> Option<Rgb> {
        extruder
            .checked_sub(1)
            .and_then(|i| self.filaments.get(i))
            .copied()
    }

    /// Number and volume that triangle `i` of an object belongs to.
    fn volume(&self, object: &str, i: usize) -> Option<(usize, &Volume)> {
        let v = self.volumes.get(object)?;
        let k = v.partition_point(|x| x.first <= i).checked_sub(1)?;
        Some((k, &v[k])).filter(|(_, x)| i <= x.last)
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
    let b = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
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

fn parse_model(text: &str, budget: &mut Budget) -> Result<ModelFile, String> {
    let mut m = ModelFile::default();
    let mut pids: HashMap<&str, u32> = HashMap::new();
    let mut obj: Option<(String, Object)> = None;
    let mut group: Option<String> = None;
    for ev in Xml::new(text) {
        match ev {
            Ev::Start(name, a, _) => match name {
                "object" => {
                    take(&mut budget.parts)?;
                    let o = Object {
                        name: part_name(attr(&a, "name").unwrap_or("")),
                        pid: attr(&a, "pid").map(str::to_string),
                        pindex: attr(&a, "pindex").and_then(|x| x.parse().ok()).unwrap_or(0),
                        ..Default::default()
                    };
                    obj = Some((attr(&a, "id").unwrap_or("").to_string(), o));
                }
                "vertex" => {
                    if let Some((_, o)) = &mut obj {
                        take(&mut budget.verts)?;
                        let f = |k| attr(&a, k).and_then(|x| x.parse().ok()).unwrap_or(0f32);
                        o.verts.push([f("x"), f("y"), f("z")]);
                    }
                }
                "triangle" => {
                    if let Some((_, o)) = &mut obj {
                        take(&mut budget.tris)?;
                        let v = |k| attr(&a, k).and_then(|x| x.parse().ok()).unwrap_or(u32::MAX);
                        let paint = attr(&a, "paint_color")
                            .or_else(|| attr(&a, "mmu_segmentation"))
                            .map(paint_state)
                            .unwrap_or(0);
                        let pid = match attr(&a, "pid") {
                            None => 0,
                            Some(p) => match pids.get(p) {
                                Some(&n) => n,
                                None => {
                                    take(&mut budget.parts)?;
                                    m.pids.push(p.to_string());
                                    pids.insert(p, m.pids.len() as u32);
                                    m.pids.len() as u32
                                }
                            },
                        };
                        o.tris.push(MeshTri {
                            v: [v("v1"), v("v2"), v("v3")],
                            pid,
                            p1: attr(&a, "p1").and_then(|x| x.parse().ok()),
                            paint,
                        });
                    }
                }
                "component" => {
                    if let Some((_, o)) = &mut obj {
                        take(&mut budget.parts)?;
                        let path = attr(&a, "path").map(|p| p.trim_start_matches('/').to_string());
                        o.components.push((
                            path,
                            attr(&a, "objectid").unwrap_or("").to_string(),
                            transform(attr(&a, "transform")),
                        ));
                    }
                }
                "basematerials" | "colorgroup" => {
                    take(&mut budget.parts)?;
                    let id = attr(&a, "id").unwrap_or("").to_string();
                    m.groups.insert(id.clone(), Vec::new());
                    group = Some(id);
                }
                "base" | "color" => {
                    if let Some(g) = group.as_ref().and_then(|g| m.groups.get_mut(g)) {
                        take(&mut budget.verts)?;
                        g.push(
                            attr(&a, "displaycolor")
                                .or_else(|| attr(&a, "color"))
                                .and_then(hex_color)
                                .unwrap_or(NEUTRAL),
                        );
                    }
                }
                "item" => {
                    take(&mut budget.parts)?;
                    m.build.push((
                        attr(&a, "objectid").unwrap_or("").to_string(),
                        transform(attr(&a, "transform")),
                    ));
                }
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
    Ok(m)
}

fn slicer(zip: &mut crate::zip::Reader) -> Slicer {
    #[derive(Default, serde::Deserialize)]
    struct Project {
        #[serde(default)]
        filament_colour: Vec<String>,
    }
    let mut s = Slicer::default();
    let mut file = |n: &str| -> Option<String> {
        let d = zip.read(n, MAX_SETTINGS).ok().flatten()?;
        Some(String::from_utf8_lossy(&d).into_owned())
    };
    // filament colors: Bambu Studio / Orca (JSON), PrusaSlicer (INI comments)
    if let Some(p) = file("Metadata/project_settings.config")
        .and_then(|t| serde_json::from_str::<Project>(&t).ok())
    {
        s.filaments = p
            .filament_colour
            .iter()
            .map(|c| hex_color(c).unwrap_or(NEUTRAL))
            .collect();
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
                    if !empty && current.len() < 64 {
                        let id = attr(&a, "id").unwrap_or("");
                        // part numbers may start again in every object
                        current.push(match current.last().and_then(|c: &String| c.strip_prefix("object:")) {
                            Some(object) if n == "part" => format!("part:{object}:{id}"),
                            _ => format!("{n}:{id}"),
                        });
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
                Ev::Start("metadata", a, _) if attr(&a, "key") == Some("name") => {
                    if let Some(c) = current.last() {
                        s.names.insert(c.clone(), part_name(attr(&a, "value").unwrap_or("")));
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
        let mut volume: Option<Volume> = None;
        for ev in Xml::new(&t) {
            match ev {
                Ev::Start("object", a, _) => object = attr(&a, "id").unwrap_or("").to_string(),
                Ev::Start("volume", a, _) => {
                    let n = |k| attr(&a, k).and_then(|x| x.parse().ok()).unwrap_or(0);
                    volume = Some(Volume { first: n("firstid"), last: n("lastid"), ..Default::default() });
                }
                Ev::End("volume") => {
                    if let Some(v) = volume.take() {
                        s.volumes.entry(object.clone()).or_default().push(v);
                    }
                }
                Ev::Start("metadata", a, _) if attr(&a, "key") == Some("name") => {
                    let name = part_name(attr(&a, "value").unwrap_or(""));
                    match &mut volume {
                        Some(v) => v.name = name,
                        None => drop(s.names.insert(format!("object:{object}"), name)),
                    }
                }
                Ev::Start("metadata", a, _) if attr(&a, "key") == Some("extruder") => {
                    let e: usize = attr(&a, "value").and_then(|v| v.parse().ok()).unwrap_or(0);
                    match &mut volume {
                        Some(v) => v.extruder = e,
                        None if e > 0 => {
                            s.extruder.insert(format!("object:{object}"), e);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        for v in s.volumes.values_mut() {
            v.sort_by_key(|x| x.first);
        }
    }
    s
}

fn threemf(zip: &[u8]) -> Result<(Vec<Tri>, Option<Vec<u8>>), String> {
    threemf_objects(zip).map(|o| (o.tris, o.thumb))
}

struct Objects {
    tris: Vec<Tri>,
    /// Where the triangles of each object on the plates end.
    ends: Vec<usize>,
    parts: Vec<Part>,
    thumb: Option<Vec<u8>>,
}

fn threemf_objects(zip: &[u8]) -> Result<Objects, String> {
    let mut zip = crate::zip::Reader::new(zip, MAX_UNPACKED)
        .map_err(|_| "Keine gültige 3MF-Datei".to_string())?;
    // root model from the package relationships, else the usual place
    let root = zip
        .read("_rels/.rels", MAX_SETTINGS)
        .ok()
        .flatten()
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
    .find_map(|n| zip.read(n, MAX_SETTINGS).ok().flatten())
    .filter(|d| d.starts_with(b"\x89PNG"));
    let mut budget = Budget::new();
    let mut files: HashMap<String, ModelFile> = HashMap::new();
    // models in other files (Bambu Studio keeps each object in 3D/Objects/*.model)
    let mut todo = vec![root.to_lowercase()];
    while let Some(path) = todo.pop() {
        if files.contains_key(&path) {
            continue;
        }
        let data = zip.read(&path, MAX_MODEL)?.unwrap_or_default();
        let file = parse_model(&String::from_utf8_lossy(&data), &mut budget)?;
        let parts = file.objects.values().flat_map(|o| &o.components);
        todo.extend(parts.filter_map(|c| c.0.as_ref().map(|p| p.to_lowercase())));
        files.insert(path, file);
    }
    let s = slicer(&mut zip);
    let mut out = Vec::new();
    let mut parts = MAX_PARTS;
    let root_key = root.to_lowercase();
    let mut ends = Vec::new();
    let mut colored = Parts::default();
    for (id, m) in &files[&root_key].build {
        emit(&files, &s, &root_key, id, m, id, None, 0, &mut parts, &mut colored, &mut out)?;
        ends.push(out.len());
    }
    Ok(Objects { tris: out, ends, parts: colored.list, thumb })
}

#[allow(clippy::too_many_arguments)]
fn emit(
    files: &HashMap<String, ModelFile>,
    s: &Slicer,
    path: &str,
    id: &str,
    m: &[f32; 12],
    top: &str,
    // key of the part this belongs to, as in `Slicer::extruder`
    part: Option<&str>,
    depth: u32,
    parts: &mut usize,
    colored: &mut Parts,
    out: &mut Vec<Tri>,
) -> Result<(), String> {
    // parts can contain each other, so a few lines may stand for billions of them
    take(parts)?;
    let Some(file) = files.get(path) else {
        return Ok(());
    };
    let Some(o) = file.objects.get(id) else {
        return Ok(());
    };
    if depth > 16 {
        return Ok(());
    }
    let group = |pid: &str, i: usize| file.groups.get(pid).and_then(|g| g.get(i)).copied();
    let object = format!("object:{top}");
    // slicers print with the first filament what has no other one
    let object_extruder = part
        .and_then(|p| s.extruder.get(p))
        .or_else(|| s.extruder.get(&object))
        .copied()
        .filter(|e| *e > 0)
        .or((!s.filaments.is_empty()).then_some(1));
    let named = |n: Option<&String>| n.filter(|n| !n.is_empty()).cloned();
    let name = named(part.and_then(|p| s.names.get(p)))
        .or_else(|| named(Some(&o.name)))
        .or_else(|| named(s.names.get(&object)))
        .unwrap_or_default();
    let key = format!("{path}|{id}|{}", part.unwrap_or(&object));
    let mut last = None; // the triangle before mostly belongs to the same part
    for (i, t) in o.tris.iter().enumerate() {
        if t.v.iter().any(|&v| v as usize >= o.verts.len()) {
            continue;
        }
        let volume = s.volume(id, i);
        let painted = (t.paint > 0).then_some(t.paint as usize);
        let own = || {
            let by_triangle = file.pids.get((t.pid as usize).wrapping_sub(1));
            by_triangle
                .and_then(|pid| group(pid, t.p1.map(|p| p as usize).unwrap_or(o.pindex)))
                .or_else(|| o.pid.as_deref().and_then(|p| group(p, o.pindex)))
        };
        let extruder = volume.map(|(_, v)| v.extruder).filter(|e| *e > 0).or(object_extruder);
        let (filament, color) = match (painted, own()) {
            (Some(p), c) if s.filaments.is_empty() || s.filament(p).is_some() => (p, s.filament(p).or(c)),
            (_, Some(c)) => (0, Some(c)),
            _ => (extruder.unwrap_or(0), extruder.and_then(|e| s.filament(e))),
        };
        let this = (volume.map(|v| v.0), filament, color);
        let part = match last {
            Some((l, n)) if l == this => n,
            _ => {
                let (key, name) = match volume {
                    Some((k, v)) if !v.name.is_empty() => (format!("{key}|{k}"), &v.name),
                    Some((k, _)) => (format!("{key}|{k}"), &name),
                    None => (key.clone(), &name),
                };
                colored.id(&key, name, filament, color)
            }
        };
        last = Some((this, part));
        push(
            out,
            Tri { p: t.v.map(|v| apply(m, o.verts[v as usize])), c: color.unwrap_or(NEUTRAL), part },
        )?;
    }
    for (cpath, cid, cm) in &o.components {
        let p = cpath
            .as_ref()
            .map(|x| x.to_lowercase())
            .unwrap_or_else(|| path.to_string());
        // parts are the first level below an object, what is below them belongs to them
        let own = format!("part:{top}:{cid}");
        let part = part.unwrap_or(&own);
        emit(files, s, &p, cid, &then(cm, m), top, Some(part), depth + 1, parts, colored, out)?;
    }
    Ok(())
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

pub(crate) fn attr<'a>(a: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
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

    /// Text from `start` to `end`, which is skipped (or to the end of a cut off file).
    fn until(&mut self, start: usize, end: &str) -> &'a str {
        let rest = &self.s[start..];
        let len = rest.find(end);
        self.i = len.map(|p| start + p + end.len()).unwrap_or(self.s.len());
        &rest[..len.unwrap_or(rest.len())]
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
                return Some(Ev::Text(self.until(self.i + 9, "]]>")));
            } else if rest.starts_with("<!") {
                self.skip_past(">");
            } else if rest.starts_with("</") {
                return Some(Ev::End(local(self.until(self.i + 2, ">").trim())));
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
                        self.i = j + 1 + (b.get(j + 1) == Some(&b'>')) as usize;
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
                        if attrs.len() < 64 {
                            attrs.push((key, &s[vs..ve]));
                        }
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

/// Pure white, so the preview fits into eBay pictures and white product photos.
const BACKGROUND: Rgb = [255, 255, 255];

/// Calls `hit(pixel, depth, weights of the corners)` for every pixel of a triangle in a picture `w`
/// wide and high. `None` if that takes more than what is left of `budget`.
fn scan(
    s: [(f32, f32, f32); 3],
    w: usize,
    budget: &mut u64,
    mut hit: impl FnMut(usize, f32, V3),
) -> Option<()> {
    let area = (s[1].0 - s[0].0) * (s[2].1 - s[0].1) - (s[2].0 - s[0].0) * (s[1].1 - s[0].1);
    if area.abs() < 1e-9 {
        return Some(());
    }
    let low = |v: [f32; 3]| v.into_iter().fold(f32::MAX, f32::min).floor().max(0.0) as usize;
    let high =
        |v: [f32; 3]| (v.into_iter().fold(f32::MIN, f32::max).ceil() as isize).min(w as isize - 1);
    let (xs, ys) = (s.map(|p| p.0), s.map(|p| p.1));
    let (bx0, bx1, by0, by1) = (low(xs), high(xs), low(ys), high(ys));
    if bx1 < 0 || by1 < 0 {
        return Some(());
    }
    let inv = 1.0 / area;
    for y in by0..=by1 as usize {
        let py = y as f32 + 0.5;
        // part of the row between the edges, with room for rounding in the test below
        let (mut from, mut to) = (bx0 as f32, bx1 as f32);
        for (a, b) in [(s[1], s[2]), (s[2], s[0]), (s[0], s[1])] {
            let dy = a.1 - b.1;
            let x = a.0 + (a.1 - py) / dy * (b.0 - a.0);
            let room = 2.0 + 2.0 / dy.abs();
            if dy * inv > 0.0 {
                from = from.max(x - room);
            } else if dy != 0.0 {
                to = to.min(x + room);
            }
        }
        let row = (from.max(0.0) as usize)..((to + 1.0).max(0.0) as usize).min(w);
        *budget = budget.checked_sub(1 + row.len() as u64)?;
        for x in row {
            let px = x as f32 + 0.5;
            let w0 = ((s[1].0 - px) * (s[2].1 - py) - (s[2].0 - px) * (s[1].1 - py)) * inv;
            let w1 = ((s[2].0 - px) * (s[0].1 - py) - (s[0].0 - px) * (s[2].1 - py)) * inv;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            hit(y * w + x, w0 * s[0].2 + w1 * s[1].2 + w2 * s[2].2, [w0, w1, w2]);
        }
    }
    Some(())
}

/// `None` if it would take more than `budget` rows and pixels.
fn draw(tris: &[Tri], size: u32, mut budget: u64) -> Option<Vec<u8>> {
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
            scan(s, w, &mut budget, |i, z, _| {
                if z > zbuf[i] {
                    zbuf[i] = z;
                    col[i] = c;
                }
            })?;
        }
    }
    // outline: silhouette and depth steps (parts in front of others)
    let step = (z1 - z0).abs().max(1e-6) * 0.05;
    let mut out = col.clone();
    for y in 0..w {
        for x in 0..w {
            let i = y * w + x;
            if zbuf[i] == f32::NEG_INFINITY {
                out[i] = BACKGROUND;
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
    Some(png_out)
}

// ---------- cut out, for pictures in front of a background ----------

/// Edge length of a cut out model in pixels.
const CUT_SIZE: usize = 1200;
/// Models with more triangles are drawn without rounding off their facets.
const MAX_SMOOTH: usize = 600_000;

/// How the model stands in the picture.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(default)]
pub struct View {
    /// Turned around the vertical axis, in degrees.
    pub turn: f32,
    /// How far the camera looks down, in degrees.
    pub down: f32,
    /// Which side is at the bottom: 0 as in the file, 1 to 5 the others.
    pub side: u8,
    /// Colors of parts instead of those in the file: "0:1f6feb,3:ffffff" (index in `Cutout::parts`).
    pub colors: String,
}

impl Default for View {
    fn default() -> Self {
        Self { turn: 32.0, down: 28.0, side: 0, colors: String::new() }
    }
}

/// A model without background.
pub struct Cutout {
    /// Square RGBA picture of the model, below it a second one of its shadow on the ground.
    pub png: Vec<u8>,
    /// Longest side in mm.
    pub size_mm: f32,
    /// What can have a color of its own, with the color it was drawn in.
    pub parts: Vec<Part>,
}

pub async fn cutout_async(name: String, data: Vec<u8>, view: View) -> Result<Cutout, String> {
    static ONE: LazyLock<Arc<tokio::sync::Semaphore>> =
        LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
    let permit = ONE.clone().acquire_owned().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        cutout(&name, &data, &view)
    })
    .await
    .map_err(|_| "Die Datei ließ sich nicht zeichnen".to_string())?
}

pub fn cutout(name: &str, data: &[u8], view: &View) -> Result<Cutout, String> {
    let (mut tris, mut parts) = if is_3mf(name, data) {
        let o = threemf_objects(data)?;
        (o.tris, o.parts)
    } else {
        let mut tris = triangles(name, data)?.0;
        let parts = parts_by_color(&mut tris);
        (tris, parts)
    };
    tris.retain(|t| t.p.iter().flatten().all(|v| v.is_finite()));
    if tris.is_empty() {
        return Err("Im Modell sind keine Dreiecke".into());
    }
    // the file says which filaments differ, but not their colors: any that differ will do
    if parts.iter().any(|p| p.filament != parts[0].filament) {
        for p in parts.iter_mut().filter(|p| !p.known && p.filament > 0) {
            p.color = hex(STAND_INS[(p.filament - 1) % STAND_INS.len()]);
        }
    }
    for (i, c) in view.colors.split(',').filter_map(|x| x.split_once(':')) {
        if let (Some(p), Some(c)) = (i.parse().ok().and_then(|i: usize| parts.get_mut(i)), hex_color(c)) {
            p.color = hex(c);
        }
    }
    let colors: Vec<Rgb> = parts.iter().map(|p| hex_color(&p.color).unwrap_or(NEUTRAL)).collect();
    for t in &mut tris {
        t.c = colors.get(t.part as usize).copied().unwrap_or(t.c);
        t.p = t.p.map(|[x, y, z]| match view.side {
            1 => [x, -z, y],
            2 => [x, -y, -z],
            3 => [x, z, -y],
            4 => [z, y, -x],
            5 => [-z, y, x],
            _ => [x, y, z],
        });
    }
    let size_mm = bounds(&tris).into_iter().fold(0.0, f64::max) as f32;
    let png = draw_cutout(&tris, view, CUT_SIZE, MAX_PIXELS)
        .ok_or("Das Modell ist zu aufwendig für ein Bild")?;
    Ok(Cutout { png, size_mm, parts })
}

/// Colors for filaments 1, 2 … of a file that does not name any.
const STAND_INS: [Rgb; 8] = [
    [0xe9, 0xe7, 0xe2], [0x2e, 0x31, 0x36], [0xc9, 0x3a, 0x30], [0xe8, 0xb4, 0x3c],
    [0x33, 0x6f, 0xb8], [0x43, 0x90, 0x5d], [0xe0, 0x7b, 0x39], [0x86, 0x5b, 0xa6],
];

/// Files without parts: everything in one color is one, a model with countless colors stays whole.
fn parts_by_color(tris: &mut [Tri]) -> Vec<Part> {
    let mut parts = Parts::default();
    for t in tris.iter_mut() {
        let color = Some(t.c).filter(|c| *c != NEUTRAL);
        if parts.list.len() >= 24 && !parts.ids.contains_key(&(String::new(), 0, color)) {
            tris.iter_mut().for_each(|t| t.part = u32::MAX);
            return Vec::new();
        }
        t.part = parts.id("", "", 0, color);
    }
    parts.list
}

/// Normals per corner: rounded where the faces around it meet at a flat angle, so a cylinder
/// looks round, and sharp at edges.
fn corner_normals(tris: &[Tri]) -> Vec<[V3; 3]> {
    let faces: Vec<V3> =
        tris.iter().map(|t| cross(sub(t.p[1], t.p[0]), sub(t.p[2], t.p[0]))).collect();
    let flat = || faces.iter().map(|n| [norm(*n); 3]).collect();
    if tris.len() > MAX_SMOOTH {
        return flat();
    }
    // the same point has the same bits, + 0.0 turns -0.0 into 0.0
    let key = |p: V3| p.map(|v| (v + 0.0).to_bits());
    let mut around: HashMap<[u32; 3], Vec<u32>> = HashMap::with_capacity(tris.len() / 2);
    for (i, t) in tris.iter().enumerate() {
        for p in t.p {
            around.entry(key(p)).or_default().push(i as u32);
        }
    }
    let mut out: Vec<[V3; 3]> = flat();
    for (t, normals) in tris.iter().zip(&mut out) {
        let own = normals[0];
        for (p, n) in t.p.iter().zip(normals) {
            let near = &around[&key(*p)];
            // the middle of a big fan is flat anyway
            if near.len() <= 64 {
                let close = near.iter().map(|i| faces[*i as usize]).filter(|f| dot(norm(*f), own) > 0.8);
                let sum = norm(close.fold([0.0; 3], |a, f| add(a, f, 1.0)));
                *n = if dot(sum, sum) > 0.5 { sum } else { own };
            }
        }
    }
    out
}

fn draw_cutout(tris: &[Tri], view: &View, size: usize, mut budget: u64) -> Option<Vec<u8>> {
    let w = size * SS as usize;
    let deg = |v: f32, or: f32| if v.is_finite() { v } else { or }.to_radians();
    let (az, el) = (deg(view.turn, 32.0), deg(view.down, 28.0).clamp(0.05, 1.5));
    let eye = [el.cos() * az.sin(), -el.cos() * az.cos(), el.sin()];
    let right = [az.cos(), az.sin(), 0.0];
    let up = cross(eye, right);
    let key = norm(add(add(eye, up, 1.1), right, -0.6));
    let fill = norm(add(add(eye, up, -0.2), right, 0.9));
    let half = norm(add(key, eye, 1.0));
    // the sun: from above, a bit from the left and from behind the camera
    let sun = norm([
        -0.55 * right[0] + 0.12 * az.sin(),
        -0.55 * right[1] - 0.12 * az.cos(),
        1.0,
    ]);
    let ground = tris.iter().flat_map(|t| t.p).map(|p| p[2]).fold(f32::MAX, f32::min);
    let shade = |p: V3| add(p, sun, -(p[2] - ground) / sun[2]);

    let (mut x0, mut x1, mut y0, mut y1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for p in tris.iter().flat_map(|t| t.p) {
        for q in [p, shade(p)] {
            let (x, y) = (dot(q, right), dot(q, up));
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
        }
    }
    let scale = w as f32 * 0.96 / (x1 - x0).max(y1 - y0).max(1e-6);
    let (cx, cy, mid) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, w as f32 / 2.0);
    let place = |p: V3| {
        (
            mid + (dot(p, right) - cx) * scale,
            mid - (dot(p, up) - cy) * scale,
            dot(p, eye),
        )
    };
    let mut zbuf = vec![f32::NEG_INFINITY; w * w];
    let mut col = vec![[0u8; 3]; w * w];
    let mut dark = vec![false; w * w];
    let normals = corner_normals(tris);
    for (t, n) in tris.iter().zip(&normals) {
        scan(t.p.map(|p| place(shade(p))), w, &mut budget, |i, _, _| dark[i] = true)?;
        // two-sided: wrongly oriented faces still get light
        let face = cross(sub(t.p[1], t.p[0]), sub(t.p[2], t.p[0]));
        let sign = if dot(face, eye) < 0.0 { -1.0 } else { 1.0 };
        // black filament stays a little lighter than black, so its shape shows
        let c = t.c.map(|v| to_lin(v).max(0.03));
        scan(t.p.map(place), w, &mut budget, |i, z, k| {
            if z <= zbuf[i] {
                return;
            }
            zbuf[i] = z;
            let n = [0, 1, 2].map(|a| sign * (n[0][a] * k[0] + n[1][a] * k[1] + n[2][a] * k[2]));
            let n = norm(n);
            let light = 0.2
                + 0.12 * (n[2] + 1.0)
                + 0.56 * dot(n, key).max(0.0)
                + 0.16 * dot(n, fill).max(0.0);
            let spec = 0.035 * dot(n, half).max(0.0).powi(40);
            col[i] = c.map(|v| to_srgb(v * light + spec));
        })?;
    }
    let ss = SS as usize;
    let mut img = vec![0u8; size * size * 2 * 4];
    for y in 0..size {
        for x in 0..size {
            let (mut sum, mut hits, mut shadow) = ([0u32; 3], 0u32, 0u32);
            for i in (0..ss * ss).map(|k| (y * ss + k / ss) * w + x * ss + k % ss) {
                shadow += dark[i] as u32;
                if zbuf[i] > f32::NEG_INFINITY {
                    hits += 1;
                    (0..3).for_each(|k| sum[k] += col[i][k] as u32);
                }
            }
            let all = (ss * ss) as u32;
            let o = (y * size + x) * 4;
            if let Some([r, g, b]) = (hits > 0).then(|| sum.map(|v| (v / hits) as u8)) {
                img[o..o + 4].copy_from_slice(&[r, g, b, (hits * 255 / all) as u8]);
            }
            img[size * size * 4 + o + 3] = (shadow * 255 / all) as u8;
        }
    }
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, size as u32, 2 * size as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(&img).ok()?;
    Some(out)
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
        let last = img.len() - 3;
        assert!(img[..3].iter().chain(&img[last..]).all(|&v| v == 255), "pure white background");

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
        let t = obj(o.as_bytes()).unwrap();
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
    fn parts_on_the_plates() {
        let (v, f) = cube([0.0; 3], 10.0);
        let mesh = mesh_xml(&v, &f, &|_| String::new());
        let model = format!(
            r#"<model unit="millimeter"><resources><object id="1" type="model">{mesh}</object></resources>
<build><item objectid="1"/><item objectid="1" transform="1 0 0 0 1 0 0 0 1 90 0 0"/><item objectid="1" transform="3 0 0 0 2 0 0 0 1 0 90 0"/></build></model>"#
        );
        let z = zip(&[("_rels/.rels", RELS.into()), ("3D/3dmodel.model", model)]);
        assert_eq!(parts("x.3mf", &z).unwrap(), vec![[10.0; 3], [10.0; 3], [30.0, 20.0, 10.0]]);
        assert_eq!(measure("x.3mf", &z).unwrap().size_mm, [100.0, 110.0, 10.0], "with the space between them");
        assert_eq!(parts("x.stl", &binary_stl()).unwrap(), vec![[10.0; 3]]);
        assert!(parts("x.gcode", b"G28").is_err());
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

    /// Two objects whose parts have the same numbers, and no colors in the file.
    #[test]
    fn parts_can_be_colored() {
        let mesh = |x: f32| {
            let (v, f) = cube([x, 0.0, 0.0], 10.0);
            mesh_xml(&v, &f, &|_| String::new())
        };
        let object = |x: f32| format!(r#"<model><resources><object id="1" type="model">{}</object><object id="2" type="model">{}</object></resources></model>"#, mesh(x), mesh(x + 10.0));
        let part = |n: u32| format!(r#"<component p:path="/3D/Objects/o{n}.model" objectid="1"/><component p:path="/3D/Objects/o{n}.model" objectid="2"/>"#);
        let root = format!(r#"<model><resources><object id="8" type="model"><components>{}</components></object><object id="9" type="model"><components>{}</components></object></resources><build><item objectid="8"/><item objectid="9"/></build></model>"#, part(1), part(2));
        let settings = r#"<config><object id="8"><metadata key="name" value="Hase"/><metadata key="extruder" value="1"/><part id="1"><metadata key="name" value="Kopf &amp; Ohr.stl"/></part><part id="2"><metadata key="extruder" value="2"/></part></object>
<object id="9"><metadata key="name" value="Herz"/><part id="1"><metadata key="extruder" value="3"/></part><part id="2"><metadata key="extruder" value="1"/></part></object></config>"#;
        let file = |project: Option<&str>| {
            let mut f = vec![("3D/3dmodel.model", root.clone()), ("3D/Objects/o1.model", object(0.0)), ("3D/Objects/o2.model", object(30.0)), ("Metadata/model_settings.config", settings.to_string())];
            f.extend(project.map(|p| ("Metadata/project_settings.config", p.to_string())));
            zip(&f)
        };
        let get = |z: &[u8], colors: &str| cutout("a.3mf", z, &View { colors: colors.into(), ..View::default() }).unwrap().parts;
        let p = get(&file(Some(r##"{"filament_colour": ["#FFFFFF", "#00FF00", "#FF0000"]}"##)), "2:#0000ff");
        let short: Vec<_> = p.iter().map(|p| (p.name.as_str(), p.filament, p.color.as_str())).collect();
        assert_eq!(short, [("Kopf & Ohr", 1, "#ffffff"), ("Hase", 2, "#00ff00"), ("Herz", 3, "#0000ff"), ("Herz", 1, "#ffffff")]);
        let p = get(&file(None), "");
        assert!(p.iter().all(|p| !p.known) && p[0].color != p[1].color && p[0].color == p[3].color, "{p:?}");
    }

    #[test]
    fn measures_a_cube() {
        let s = 20.0f32;
        let v = [[0.0, 0.0, 0.0], [s, 0.0, 0.0], [s, s, 0.0], [0.0, s, 0.0], [0.0, 0.0, s], [s, 0.0, s], [s, s, s], [0.0, s, s]];
        let f = [[0, 2, 1], [0, 3, 2], [4, 5, 6], [4, 6, 7], [0, 1, 5], [0, 5, 4], [1, 2, 6], [1, 6, 5], [2, 3, 7], [2, 7, 6], [3, 0, 4], [3, 4, 7]];
        let mut b = vec![0u8; 80];
        b.extend_from_slice(&(f.len() as u32).to_le_bytes());
        for t in f {
            b.extend_from_slice(&[0u8; 12]);
            for i in t {
                for x in v[i] {
                    b.extend_from_slice(&f32::to_le_bytes(x));
                }
            }
            b.extend_from_slice(&[0, 0]);
        }
        let m = measure("cube.stl", &b).unwrap();
        assert!((m.volume_mm3 - 8000.0).abs() < 0.01 && (m.area_mm2 - 2400.0).abs() < 0.01, "{m:?}");
        assert_eq!(m.size_mm, [20.0, 20.0, 20.0]);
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
        let thumb = draw(&[], 8, 1).unwrap();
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

    #[test]
    fn cut_out_with_shadow() {
        let stl = binary_stl();
        let alpha = |c: &Cutout| {
            let mut r = png::Decoder::new(std::io::Cursor::new(&c.png)).read_info().unwrap();
            let mut b = vec![0; r.output_buffer_size().unwrap()];
            r.next_frame(&mut b).unwrap();
            assert_eq!(b.len(), CUT_SIZE * CUT_SIZE * 8);
            b
        };
        let seen = |b: &[u8]| b.chunks(4).filter(|p| p[3] > 0).count();
        let c = cutout("a.stl", &stl, &View { colors: "0:ff0000,7:00ff00,x".into(), ..View::default() }).unwrap();
        assert!(c.size_mm > 0.0);
        assert_eq!(c.parts, [Part { name: "".into(), filament: 0, color: "#ff0000".into(), known: false }]);
        let b = alpha(&c);
        let (model, shadow) = b.split_at(b.len() / 2);
        assert!(seen(model) > 50_000 && seen(shadow) > 50_000);
        assert_eq!(b[3], 0, "the corner is transparent");
        assert!(model.chunks(4).filter(|p| p[3] == 255).all(|p| p[0] > p[1]), "in the chosen color");
        // nonsense from the address is no reason to fail
        for v in [View { turn: f32::NAN, down: 9e9, ..View::default() }, View { side: 200, colors: "x".into(), ..View::default() }] {
            assert!(cutout("a.stl", &stl, &v).is_ok());
        }
    }

    #[test]
    fn hostile_files_end_quickly() {
        let (v, f) = cube([0.0; 3], 10.0);
        let mesh = mesh_xml(&v, &f, &|_| String::new());
        let pack = |resources: &str| {
            let m = format!("<model><resources>{resources}</resources><build><item objectid=\"1\"/></build></model>");
            zip(&[("3D/3dmodel.model", m)])
        };
        // every object contains the next one ten times: a few lines, 10^12 parts
        let mut nested = String::new();
        for i in 1..=12 {
            let c = format!("<component objectid=\"{}\"/>", i + 1).repeat(10);
            nested += &format!("<object id=\"{i}\"><components>{c}</components></object>");
        }
        for last in ["", &mesh] {
            let z = pack(&format!("{nested}<object id=\"13\">{last}</object>"));
            assert_eq!(render("x.3mf", &z).unwrap_err(), TOO_BIG);
        }
        // an object that contains itself is drawn once per level
        let own = "<components><component objectid=\"1\"/></components>";
        let z = pack(&format!("<object id=\"1\">{mesh}{own}</object>"));
        assert_eq!(threemf(&z).unwrap().0.len(), 17 * 12);
        // more parts than a real model has
        let z = pack(&"<object id=\"1\"/>".repeat(MAX_PARTS + 1));
        assert_eq!(render("x.3mf", &z).unwrap_err(), TOO_BIG);
        // unpacks to more than allowed
        let mut r = crate::zip::Reader::new(&z, 1000).unwrap();
        assert!(r.read("3D/3dmodel.model", MAX_UNPACKED).is_err());

        // AMF: a volume that ends many times counts once, no endless nesting
        let corners: String = ["<x>0</x>", "<x>1</x>", "<y>1</y>"]
            .iter()
            .map(|c| format!("<vertex><coordinates>{c}</coordinates></vertex>"))
            .collect();
        let tri = "<triangle><v1>0</v1><v2>1</v2><v3>2</v3></triangle>";
        let ends = "</volume>".repeat(50);
        let a = format!("<amf><object><mesh><vertices>{corners}</vertices><volume>{tri}{ends}");
        assert_eq!(amf(a.as_bytes()).unwrap().len(), 1);
        assert_eq!(amf("<a>".repeat(100).as_bytes()).unwrap_err(), TOO_BIG);

        // faces that all cover the whole picture
        let big = Tri {
            p: [[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 0.0, 100.0]],
            c: NEUTRAL,
            part: 0,
        };
        assert!(draw(&[big; 10], 100, 1_000_000).is_some());
        assert!(draw(&[big; 1000], 100, 1_000_000).is_none());

        // cut off or odd texts must not end in the middle of a character
        for t in ["<a/é>", "</é", "<![CDATA[é", "<é é=\"é", "é", "<a é", "<!é", "<?é"] {
            Xml::new(t).count();
        }
        for c in ["€€", "#€123456", "#12€456", "", "#", "12345"] {
            assert_eq!(hex_color(c), None, "{c}");
        }
        assert_eq!(hex_color("#0A141eFF"), Some([10, 20, 30]));
    }

    /// Odd settings are skipped, the model is drawn without filament colors.
    #[test]
    fn deeply_nested_settings() {
        let mut j = "1".to_string();
        for _ in 0..150 {
            let t = format!("{}{j}{}", "[".repeat(120), "]".repeat(120));
            let t = t.replace('\\', "\\u005c").replace('"', "\\u0022");
            j = format!("{{\"$serde_json::private::RawValue\":\"{t}\"}}");
        }
        assert!(serde_json::from_str::<serde_json::Value>(&j).is_err());
        let (v, f) = cube([0.0; 3], 10.0);
        let mesh = mesh_xml(&v, &f, &|_| String::new());
        let m = format!("<model><object id=\"1\">{mesh}</object><item objectid=\"1\"/></model>");
        let z = zip(&[
            ("3D/3dmodel.model", m),
            ("Metadata/project_settings.config", j),
        ]);
        assert_eq!(threemf(&z).unwrap().0.len(), 12);
    }
}
