//! Pictures for articles: a photo or the 3D model in front of another background. Only the
//! background comes from the AI (OpenAI). The object is cut out here on the server with a small
//! network (U²-Net, `static/u2netp.onnx`, Apache 2.0) and the browser puts both together, so the
//! object keeps every pixel. Only if the owner asks for it, the AI reworks the finished picture into
//! a photo, which redraws the object, too.

use base64::Engine;
use rten_tensor::prelude::*;
use rten_tensor::NdTensor;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::ai::{self, AiSettings};
use crate::db::{Db, DbResult};

/// Edge length of the picture the network looks at, and of its mask.
pub const MASK: usize = 320;
static NETWORK: &[u8] = include_bytes!("../static/u2netp.onnx");

/// Where the object is: takes a PNG of `MASK` × `MASK` pixels (stretched, RGB or RGBA), gives a
/// grey one that is white on the object.
pub fn mask(png_data: &[u8]) -> DbResult<Vec<u8>> {
    let bad = |_| "Das Bild ist nicht lesbar".to_string();
    let mut r = png::Decoder::new(std::io::Cursor::new(png_data)).read_info().map_err(bad)?;
    let i = r.info();
    let n = match i.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => 0,
    };
    if (i.width, i.height) != (MASK as u32, MASK as u32) || n == 0 || i.bit_depth != png::BitDepth::Eight {
        return Err(format!("Erwartet wird ein farbiges Bild mit {MASK} × {MASK} Pixeln"));
    }
    let mut px = vec![0; MASK * MASK * n];
    r.next_frame(&mut px).map_err(bad)?;

    // as the network was trained: divided by the brightest value, then the usual mean and deviation
    let top = px.chunks(n).flat_map(|p| &p[..3]).copied().max().unwrap_or(0).max(1) as f32;
    let mut x = Vec::with_capacity(3 * MASK * MASK);
    for (c, (mean, dev)) in [(0.485, 0.229), (0.456, 0.224), (0.406, 0.225)].into_iter().enumerate() {
        x.extend(px.chunks(n).map(|p| (p[c] as f32 / top - mean) / dev));
    }
    let failed = |e: String| format!("Freistellen: {e}");
    let model = rten::Model::load(NETWORK.to_vec()).map_err(|e| failed(e.to_string()))?;
    let input = NdTensor::from_data([1, 3, MASK, MASK], x);
    let out = model.run_one(input.view().into(), None).map_err(|e| failed(e.to_string()))?;
    let out: NdTensor<f32, 4> = out.try_into().map_err(|_| failed("unerwartetes Ergebnis".into()))?;
    let (lo, hi) = out.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
    let grey: Vec<u8> = out.iter().map(|v| ((v - lo) / (hi - lo).max(1e-6) * 255.0) as u8).collect();

    let mut res = Vec::new();
    let mut enc = png::Encoder::new(&mut res, MASK as u32, MASK as u32);
    enc.set_color(png::ColorType::Grayscale);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut w| w.write_image_data(&grey)).map_err(|e| failed(e.to_string()))?;
    Ok(res)
}

/// `mask` off the async threads, one picture after the other.
pub async fn mask_async(data: Vec<u8>) -> DbResult<Vec<u8>> {
    static ONE: LazyLock<Arc<tokio::sync::Semaphore>> = LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
    let permit = ONE.clone().acquire_owned().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        mask(&data)
    })
    .await
    .map_err(|_| "Das Bild ließ sich nicht freistellen".to_string())?
}

// ---------- background from the AI ----------

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Scene {
    /// What to show, in the owner's words ("Schreibtisch aus Eiche").
    pub text: String,
    /// How far the camera looks down on the object, in degrees, if known.
    pub down: Option<f32>,
    /// Longest side of the object in mm, if known.
    pub size_mm: Option<f32>,
}

fn prompt(s: &Scene) -> String {
    let text: String = s.text.trim().chars().take(600).collect();
    let camera = match s.down {
        Some(d) => format!("The camera looks down at the surface at an angle of about {:.0} degrees.", d.clamp(3.0, 86.0)),
        None => "The camera looks slightly down at the surface, as in a usual product photo.".into(),
    };
    let size = match s.size_mm {
        Some(mm) if mm.is_finite() && mm >= 1.0 => {
            format!(" The product is about {:.0} cm large and will fill two thirds of the picture, so the texture of the surface and everything in the background must have the matching scale.", (mm / 10.0).max(1.0))
        }
        _ => String::new(),
    };
    format!(
        "Photorealistic empty background for a product photo, square. A product is put into the picture later, it is not part of it.\n\
         Scene (described in German): {text}\n\
         {camera}{size}\n\
         The surface the product will stand on fills the lower two thirds of the picture. It is even and completely empty in the middle. \
         Decoration that fits the scene is only at the far edges and in the background, small and out of focus.\n\
         Soft light from the upper left, natural colors, shallow depth of field.\n\
         No product, no placeholder and no pedestal in the middle, no people, no hands, no text, no logos, no brands, no watermark, no frame."
    )
}

/// The finished picture as a photo, the object included.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Realistic {
    /// The picture as data URL.
    pub picture: String,
    /// Surface of the filament: "matt", "seidig" or "glaenzend".
    pub finish: String,
    /// The object comes from a photo, not from the 3D model.
    pub photo: bool,
    /// Extra wishes of the owner.
    pub wish: String,
}

/// Buyers get a print, so it has to look like one: a model with a knitted pattern must not turn
/// into wool.
fn realistic_prompt(r: &Realistic) -> String {
    let finish = match r.finish.as_str() {
        "seidig" => "silk PLA with a soft metallic sheen",
        "glaenzend" => "glossy plastic with clear highlights",
        _ => "matte PLA with hardly any highlights",
    };
    let task = if r.photo {
        "The product in this picture was cut out of a real photo and put in front of another background. Turn the picture into one real product photo. \
         Change only light, shadows, reflections and color cast, so that the product and its surroundings belong together. The material of the product stays as it is.".to_string()
    } else {
        format!(
            "The product in this picture is a computer rendering of a 3D model. Turn the picture into a real product photo of the finished 3D print.\n\
             Change only the material, light and shadows: the product is made of solid 3D printed plastic (FDM), {finish}, with very fine, even horizontal layer lines that are visible only up close. \
             It is plastic everywhere. Patterns in its surface, such as knitting, fur, wood or stone, are relief in the plastic: no real yarn, fibers, fuzz, hair, wood or stone."
        )
    };
    let wish: String = r.wish.trim().chars().take(400).collect();
    let wish = if wish.is_empty() { wish } else { format!("\nWishes of the seller (in German), as far as they do not change the product itself: {wish}") };
    format!(
        "{task}\n\
         Keep exactly: the shape, outline, proportions, number and position of all parts, holes, edges, surface pattern and lettering of the product, the color of every part, \
         its size and position in the picture, the camera angle, and the kind of background.\n\
         Do not add, remove, smooth out or beautify any part of the product. No additional objects, no text, no logos, no watermark, no frame.{wish}"
    )
}

enum Work {
    Scene(Scene),
    Realistic(Realistic),
}

async fn openai(s: &AiSettings, work: &Work) -> DbResult<Vec<u8>> {
    let post = |path: &str| {
        ai::client()
            .post(format!("{}/v1/images/{path}", ai::base("LAYRA_OPENAI_API", "https://api.openai.com")))
            .bearer_auth(s.openai_key.trim())
            .timeout(Duration::from_secs(300))
    };
    let req = match work {
        Work::Scene(scene) => post("generations").json(&json!({
            "model": s.image_model(),
            "prompt": prompt(scene),
            "size": "1024x1024",
            "quality": s.image_quality(),
            "output_format": "jpeg",
            "n": 1,
        })),
        Work::Realistic(r) => {
            let (kind, b64) = ai::data_url(&r.picture).ok_or("Das Bild ist nicht lesbar")?;
            let data = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| "Das Bild ist nicht lesbar")?;
            let name = format!("picture.{}", kind.trim_start_matches("image/"));
            let file = reqwest::multipart::Part::bytes(data).file_name(name).mime_str(&kind).map_err(|e| e.to_string())?;
            // details of the object get lost in the lower qualities
            let quality = if s.image_quality() == "low" { "medium" } else { "high" };
            let form = reqwest::multipart::Form::new().part("image", file);
            let fields = [("model", s.edit_model().to_string()), ("prompt", realistic_prompt(r)), ("size", "1024x1024".into()), ("quality", quality.into()), ("output_format", "jpeg".into())];
            post("edits").multipart(fields.into_iter().fold(form, |f, (k, v)| f.text(k, v)))
        }
    };
    let res = req.send().await.map_err(|e| format!("OpenAI nicht erreichbar: {e}"))?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        let msg = v.pointer("/error/message").and_then(Value::as_str).unwrap_or("");
        return Err(match v.pointer("/error/code").and_then(Value::as_str) {
            Some("moderation_blocked") => "OpenAI hat die Beschreibung abgelehnt. Formuliere sie anders.".into(),
            _ if msg.contains("must be verified") => "OpenAI verlangt für Bilder eine bestätigte Organisation. Das geht auf platform.openai.com unter Settings → Organization → Verify Organization.".into(),
            _ => ai::api_error(ai::OPENAI, status, &v),
        });
    }
    let data = v.pointer("/data/0/b64_json").and_then(Value::as_str).and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok());
    data.filter(|d| crate::ebay::picture_type(d).is_some()).ok_or_else(|| "OpenAI hat kein Bild geliefert, bitte noch einmal versuchen".into())
}

/// A picture takes up to some minutes, longer than a proxy or a phone keeps a request open. So
/// it is made in the background and fetched by its number.
type Jobs = HashMap<String, (Instant, Option<DbResult<Vec<u8>>>)>;
static JOBS: LazyLock<Mutex<Jobs>> = LazyLock::new(Default::default);
const KEEP: Duration = Duration::from_secs(15 * 60);
const MAX_JOBS: usize = 8;

fn jobs() -> std::sync::MutexGuard<'static, Jobs> {
    let mut j = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    j.retain(|_, (t, _)| t.elapsed() < KEEP);
    j
}

/// Starts a background, gives the number of the picture.
pub fn start(db: &Db, scene: Scene) -> DbResult<String> {
    if scene.text.trim().is_empty() {
        return Err("Beschreibe zuerst den Hintergrund".into());
    }
    run(db, Work::Scene(scene))
}

/// Starts reworking a finished picture, gives the number of the new one.
pub fn start_realistic(db: &Db, r: Realistic) -> DbResult<String> {
    if ai::data_url(&r.picture).is_none() {
        return Err("Das Bild ist nicht lesbar oder zu groß".into());
    }
    run(db, Work::Realistic(r))
}

fn run(db: &Db, work: Work) -> DbResult<String> {
    let s = db.ai_settings();
    if s.openai_key.trim().is_empty() {
        return Err("Bilder erzeugt nur OpenAI. Trage unter Einstellungen → KI-Texte und Bilder einen OpenAI-Schlüssel ein.".into());
    }
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| e.to_string())?;
    let id: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    {
        let mut j = jobs();
        if j.values().filter(|(_, r)| r.is_none()).count() >= MAX_JOBS {
            return Err("Es entstehen schon mehrere Bilder, warte kurz".into());
        }
        // finished ones that nobody fetched make room
        while j.len() >= 2 * MAX_JOBS {
            let Some(old) = j.iter().filter(|(_, (_, r))| r.is_some()).min_by_key(|(_, (t, _))| *t).map(|(k, _)| k.clone()) else { break };
            j.remove(&old);
        }
        j.insert(id.clone(), (Instant::now(), None));
    }
    let key = id.clone();
    tokio::spawn(async move {
        let r = openai(&s, &work).await;
        match &r {
            Ok(d) => tracing::info!("KI-Bild erstellt ({} kB)", d.len() / 1024),
            Err(e) => tracing::warn!("KI-Bild: {e}"),
        }
        if let Some(job) = jobs().get_mut(&key) {
            job.1 = Some(r);
        }
    });
    Ok(id)
}

/// `None` while the picture is still being made.
pub fn result(id: &str) -> DbResult<Option<Vec<u8>>> {
    let j = jobs();
    let (_, r) = j.get(id).ok_or("Das Bild gibt es nicht mehr, bitte neu erzeugen")?;
    r.clone().transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(px: impl Fn(usize, usize) -> [u8; 3], w: usize) -> Vec<u8> {
        let img: Vec<u8> = (0..w * w).flat_map(|i| px(i % w, i / w)).collect();
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w as u32, w as u32);
        e.set_color(png::ColorType::Rgb);
        e.write_header().unwrap().write_image_data(&img).unwrap();
        out
    }

    #[test]
    fn finds_the_object() {
        // a red ball on a light table
        let ball = |x: usize, y: usize| {
            let d = ((x as f32 - 160.0).powi(2) + (y as f32 - 170.0).powi(2)).sqrt();
            if d < 80.0 { [220 - d as u8, 40, 30] } else { [205, 200, 190] }
        };
        let m = mask(&picture(ball, MASK)).unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(m)).read_info().unwrap();
        let mut b = vec![0; MASK * MASK];
        r.next_frame(&mut b).unwrap();
        assert!(b[170 * MASK + 160] > 200 && b[20 * MASK + 20] < 40, "{} {}", b[170 * MASK + 160], b[20 * MASK + 20]);
        assert!(mask(&picture(ball, 100)).is_err() && mask(b"nothing").is_err());
    }

    #[tokio::test]
    async fn background_with_mock() {
        use axum::{http::StatusCode, routing::post, Json, Router};
        let _guard = crate::ai::TEST_LOCK.lock().await;
        let app = Router::new().route("/v1/images/generations", post(|h: axum::http::HeaderMap, Json(b): Json<Value>| async move {
            assert_eq!(h["authorization"], "Bearer sk");
            assert_eq!((b["model"].as_str(), b["quality"].as_str()), (Some(ai::DEFAULT_IMAGE_MODEL), Some("medium")));
            let p = b["prompt"].as_str().unwrap();
            if p.contains("verboten") {
                return (StatusCode::BAD_REQUEST, Json(json!({ "error": { "code": "moderation_blocked", "message": "no" } })));
            }
            assert!(p.contains("Holztisch") && p.contains("about 28 degrees") && p.contains("about 8 cm"), "{p}");
            (StatusCode::OK, Json(json!({ "data": [{ "b64_json": "/9j/4AAQ" }] })))
        })).route("/v1/images/edits", post(|mut mp: axum::extract::Multipart| async move {
            let mut got = HashMap::new();
            while let Some(f) = mp.next_field().await.unwrap() {
                let (name, file) = (f.name().unwrap().to_string(), f.file_name().map(String::from));
                got.insert(name, (file, f.bytes().await.unwrap()));
            }
            let text = |k: &str| String::from_utf8(got[k].1.to_vec()).unwrap();
            assert_eq!((got["image"].0.as_deref(), &got["image"].1[..2]), (Some("picture.jpeg"), &[0xff, 0xd8][..]));
            assert_eq!((text("model").as_str(), text("quality").as_str()), (ai::DEFAULT_EDIT_MODEL, "high"));
            let p = text("prompt");
            assert!(p.contains("silk PLA") && p.contains("no real yarn") && p.contains("mit Morgenlicht"), "{p}");
            Json(json!({ "data": [{ "b64_json": "/9j/4AAQ" }] }))
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        std::env::set_var("LAYRA_OPENAI_API", format!("http://{}", l.local_addr().unwrap()));
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let db = Db::open_memory();
        let scene = |t: &str| Scene { text: t.into(), down: Some(28.0), size_mm: Some(81.0) };
        assert!(start(&db, scene("Holztisch")).unwrap_err().contains("OpenAI-Schlüssel"));
        // the texts may come from Claude, the pictures use the other key
        db.save_ai_settings(AiSettings { provider: ai::ANTHROPIC.into(), openai_key: "sk".into(), ..Default::default() }).unwrap();
        assert!(start(&db, scene(" ")).is_err());
        let wait = |id: String| async move {
            loop {
                match result(&id) {
                    Ok(None) => tokio::time::sleep(Duration::from_millis(20)).await,
                    r => return r,
                }
            }
        };
        assert!(wait(start(&db, scene("Holztisch")).unwrap()).await.unwrap().unwrap().starts_with(&[0xff, 0xd8]));
        assert!(wait(start(&db, scene("verboten")).unwrap()).await.unwrap_err().contains("abgelehnt"));
        let real = |p: &str| Realistic { picture: p.into(), finish: "seidig".into(), wish: "mit Morgenlicht".into(), ..Default::default() };
        assert!(start_realistic(&db, real("data:text/html;base64,AAAA")).is_err());
        assert!(wait(start_realistic(&db, real("data:image/jpeg;base64,/9j/4AAQ")).unwrap()).await.unwrap().is_some());
        assert!(realistic_prompt(&Realistic { photo: true, ..Default::default() }).contains("material of the product stays"));
        assert!(result("x").is_err());
        std::env::remove_var("LAYRA_OPENAI_API");
    }
}
