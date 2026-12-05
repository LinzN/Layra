//! HTTP server: JSON API under `/api` and the embedded single-page web UI.

use crate::calc::{self, CalcRequest, Settings};
use crate::db::{Assignment, Db, Job, Material, MeterConfig, Spool, SpoolInput};
use crate::tracker::Live;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

const INDEX_HTML: &str = include_str!("../static/index.html");

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Db>,
    pub live: Live,
    /// (username, password) for basic auth, `None` = no login.
    pub auth: Option<(String, String)>,
    /// Tells the MQTT tracker to (re)subscribe power meter topics.
    pub meters_changed: Arc<tokio::sync::Notify>,
}

type ApiResult<T> = Result<Json<T>, ApiError>;

pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<String> for ApiError {
    fn from(e: String) -> Self {
        ApiError(StatusCode::BAD_REQUEST, e)
    }
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/overview", get(overview))
        .route("/spools", get(list_spools).post(create_spools))
        .route("/spools/{id}", put(update_spool).delete(delete_spool))
        .route("/spools/{id}/remaining", post(set_remaining))
        .route("/assign", post(assign))
        .route("/jobs", get(list_jobs))
        .route("/jobs/{id}", put(update_job).delete(delete_job))
        .route("/usages/{id}", put(reassign_usage))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/materials", get(list_materials).put(put_material))
        .route("/materials/{name}", axum::routing::delete(delete_material))
        .route("/printers/{name}", put(update_printer).delete(delete_printer))
        .route("/calculate", post(calculate));

    Router::new()
        .route("/", get(|| async { Html(INDEX_HTML) }))
        .nest("/api", api)
        .layer(middleware::from_fn_with_state(state.clone(), basic_auth))
        .with_state(state)
}

async fn basic_auth(State(st): State<AppState>, headers: HeaderMap, req: Request, next: Next) -> Response {
    let Some((user, pass)) = &st.auth else { return next.run(req).await };
    let ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Basic "))
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b.trim()).ok())
        .and_then(|b| String::from_utf8(b).ok())
        .is_some_and(|cred| cred == format!("{user}:{pass}"));
    if ok {
        next.run(req).await
    } else {
        (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Basic realm=\"Layra\"")], "Login erforderlich")
            .into_response()
    }
}

// ---------- views ----------

#[derive(Serialize)]
struct SpoolView {
    #[serde(flatten)]
    spool: Spool,
    label: String,
    remaining_g: f64,
    remaining_pct: f64,
    price_per_kg: f64,
    remaining_value: f64,
    low: bool,
    assigned: Option<AssignedTo>,
}

#[derive(Serialize, Clone)]
struct AssignedTo {
    printer: String,
    printer_name: String,
    toolhead: i64,
    manual: bool,
}

fn printer_names(db: &Db) -> BTreeMap<String, String> {
    db.printers()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let n = if p.display_name.trim().is_empty() { p.name.clone() } else { p.display_name.clone() };
            (p.name, n)
        })
        .collect()
}

fn spool_view(s: Spool, settings: &Settings, assignments: &[Assignment], names: &BTreeMap<String, String>) -> SpoolView {
    let remaining = s.remaining_g();
    let assigned = assignments.iter().find(|a| a.spool_id == s.id).map(|a| AssignedTo {
        printer: a.printer.clone(),
        printer_name: names.get(&a.printer).cloned().unwrap_or_else(|| a.printer.clone()),
        toolhead: a.toolhead,
        manual: a.manual,
    });
    SpoolView {
        label: s.label(),
        remaining_g: remaining,
        remaining_pct: if s.initial_g > 0.0 { remaining / s.initial_g * 100.0 } else { 0.0 },
        price_per_kg: s.price_per_g() * 1000.0,
        remaining_value: remaining * s.price_per_g(),
        low: !s.archived && remaining < settings.low_stock_g,
        assigned,
        spool: s,
    }
}

#[derive(Deserialize)]
struct SpoolQuery {
    #[serde(default)]
    archived: bool,
}

async fn list_spools(State(st): State<AppState>, Query(q): Query<SpoolQuery>) -> ApiResult<Value> {
    let settings = st.db.settings();
    let assignments = st.db.assignments()?;
    let names = printer_names(&st.db);
    let spools: Vec<SpoolView> = st
        .db
        .spools(q.archived)?
        .into_iter()
        .map(|s| spool_view(s, &settings, &assignments, &names))
        .collect();

    let active: Vec<&SpoolView> = spools.iter().filter(|s| !s.spool.archived).collect();
    let mut by_material: BTreeMap<String, (f64, u32, f64)> = BTreeMap::new();
    for s in &active {
        let e = by_material.entry(s.spool.material.to_uppercase()).or_default();
        e.0 += s.remaining_g;
        e.1 += 1;
        e.2 += s.remaining_value;
    }
    Ok(Json(json!({
        "spools": spools,
        "summary": {
            "count": active.len(),
            "remaining_g": active.iter().map(|s| s.remaining_g).sum::<f64>(),
            "value": active.iter().map(|s| s.remaining_value).sum::<f64>(),
            "low": active.iter().filter(|s| s.low).count(),
            "by_material": by_material.into_iter()
                .map(|(m, (g, c, v))| json!({"material": m, "remaining_g": g, "count": c, "value": v}))
                .collect::<Vec<_>>(),
        }
    })))
}

async fn create_spools(State(st): State<AppState>, Json(input): Json<SpoolInput>) -> ApiResult<Value> {
    let ids = st.db.create_spools(&input)?;
    Ok(Json(json!({ "ids": ids })))
}

async fn update_spool(State(st): State<AppState>, Path(id): Path<i64>, Json(input): Json<SpoolInput>) -> ApiResult<Value> {
    st.db.update_spool(id, &input)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_spool(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_spool(id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RemainingInput {
    remaining_g: Option<f64>,
    /// Weight on the scale incl. empty spool.
    gross_g: Option<f64>,
}

async fn set_remaining(State(st): State<AppState>, Path(id): Path<i64>, Json(r): Json<RemainingInput>) -> ApiResult<Value> {
    let spool = st.db.spool(id)?.ok_or_else(|| "Spule nicht gefunden".to_string())?;
    let remaining = match (r.remaining_g, r.gross_g) {
        (Some(g), _) => g,
        (None, Some(gross)) => gross - spool.empty_spool_g,
        _ => return Err("remaining_g oder gross_g angeben".to_string().into()),
    };
    st.db.set_remaining(id, remaining)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AssignInput {
    printer: String,
    toolhead: i64,
    spool_id: Option<i64>,
}

async fn assign(State(st): State<AppState>, Json(a): Json<AssignInput>) -> ApiResult<Value> {
    st.db.assign(&a.printer, a.toolhead, a.spool_id, true)?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- overview ----------

fn pick(v: &Value, keys: &[&str]) -> Value {
    let mut m = serde_json::Map::new();
    for k in keys {
        if let Some(x) = v.get(*k) {
            m.insert((*k).into(), x.clone());
        }
    }
    Value::Object(m)
}

async fn overview(State(st): State<AppState>) -> ApiResult<Value> {
    let settings = st.db.settings();
    let assignments = st.db.assignments()?;
    let names = printer_names(&st.db);
    let spools: BTreeMap<i64, Spool> = st.db.spools(true)?.into_iter().map(|s| (s.id, s)).collect();
    let live = st.live.read().unwrap_or_else(|p| p.into_inner()).clone();

    let mut all: Vec<String> = names.keys().cloned().collect();
    for (k, l) in &live {
        // only printers: an availability message alone (e.g. of a chamber heater) is not enough
        if !all.contains(k) && l.state.get("printState").is_some() {
            all.push(k.clone());
        }
    }
    all.sort();

    let mut printers = Vec::new();
    for name in all {
        let lp = live.get(&name);
        let state = lp.map(|l| l.state.clone()).unwrap_or(Value::Null);
        let mut toolheads = Vec::new();
        let heads = state.get("toolheadCount").and_then(Value::as_i64).unwrap_or(8).clamp(1, 8);
        for t in 0..heads {
            let loaded = state.get(format!("toolhead{t}FilamentLoaded")).and_then(Value::as_bool);
            let assigned = assignments.iter().find(|a| a.printer == name && a.toolhead == t);
            if loaded.is_none() && assigned.is_none() && t >= 4 {
                continue;
            }
            let g = |k: &str| state.get(format!("toolhead{t}{k}")).cloned().unwrap_or(Value::Null);
            let spool = assigned
                .and_then(|a| spools.get(&a.spool_id))
                .map(|s| spool_view(s.clone(), &settings, &assignments, &names));
            toolheads.push(json!({
                "index": t,
                "loaded": loaded.unwrap_or(false),
                "type": g("FilamentType"),
                "subtype": g("FilamentSubType"),
                "color": g("FilamentColor"),
                "vendor": g("FilamentVendor"),
                "temperature": g("Temperature"),
                "target": g("Target"),
                "spool": spool,
                "manual": assigned.map(|a| a.manual),
            }));
        }

        let job = st.db.running_job(&name)?.map(|j| {
            let usages = st.db.usages(j.id).unwrap_or_default();
            let filament: f64 = usages.iter().map(|u| u.cost).sum();
            let grams: f64 = usages.iter().map(|u| u.grams).sum();
            json!({
                "id": j.id,
                "filename": j.filename,
                "started": j.started,
                "grams": grams,
                "cost": cost_of(&st.db, &j, filament, &settings),
            })
        });

        printers.push(json!({
            "name": name,
            "display_name": names.get(&name).cloned().unwrap_or_else(|| name.clone()),
            "heater_w": st.db.printer_heater_power(&name),
            "meter_includes_heater": st.db.printer(&name).ok().flatten().is_some_and(|p| p.meter.includes_heater),
            "online": lp.is_some_and(|l| l.online),
            "source": state.get("source").cloned().unwrap_or(json!("snapmaker")),
            "last_job": state.get("lastJob").cloned(),
            "seconds_since_update": lp.map(|l| l.updated.elapsed().as_secs()),
            "state": pick(&state, &[
                "printState", "machineState", "machineAction", "filename", "progress", "remaining", "eta",
                "printDuration", "toolhead0Temperature", "toolhead0Target", "currentLayer", "totalLayers", "activeToolhead", "bedTemperature", "bedTarget",
                "cavityTemperature", "filamentUsed", "chamberHeaterOn", "chamberHeaterPower",
                "chamberHeaterTemperature", "chamberHeaterTarget",
            ]),
            "toolheads": toolheads,
            "job": job,
            "meter": lp.filter(|l| l.meter_updated.is_some()).map(|l| json!({
                "power_w": l.meter_power,
                "seconds_since_update": l.meter_updated.map(|t| t.elapsed().as_secs()),
            })),
        }));
    }
    Ok(Json(json!({ "printers": printers, "low_stock_g": settings.low_stock_g })))
}

// ---------- jobs ----------

/// Costs of a job: measured energy if the printer's meter delivered data, else the estimate.
fn cost_of(db: &Db, j: &Job, filament: f64, settings: &Settings) -> calc::JobCost {
    let printer = db.printer(&j.printer).ok().flatten();
    let power = printer.as_ref().and_then(|p| p.power_w).unwrap_or(settings.default_power_w);
    let metered = j.meter_wh.map(|wh| calc::Metered {
        wh,
        includes_heater: printer.as_ref().is_some_and(|p| p.meter.includes_heater),
    });
    calc::job_cost(filament, j.print_duration, power, j.heater_wh, metered, settings)
}

#[derive(Deserialize)]
struct JobQuery {
    limit: Option<u32>,
}

async fn list_jobs(State(st): State<AppState>, Query(q): Query<JobQuery>) -> ApiResult<Value> {
    let settings = st.db.settings();
    let names = printer_names(&st.db);
    let spools: BTreeMap<i64, Spool> = st.db.spools(true)?.into_iter().map(|s| (s.id, s)).collect();
    let mut jobs = Vec::new();
    let (mut sum_g, mut sum_cost, mut sum_secs) = (0.0, 0.0, 0.0);
    for j in st.db.jobs(q.limit.unwrap_or(200).min(5000))? {
        let usages = st.db.usages(j.id)?;
        let filament: f64 = usages.iter().map(|u| u.cost).sum();
        let grams: f64 = usages.iter().map(|u| u.grams).sum();
        let cost = cost_of(&st.db, &j, filament, &settings);
        sum_g += grams;
        sum_cost += cost.total;
        sum_secs += j.print_duration;
        let usages: Vec<Value> = usages
            .into_iter()
            .map(|u| {
                let s = u.spool_id.and_then(|id| spools.get(&id));
                json!({
                    "id": u.id, "toolhead": u.toolhead, "spool_id": u.spool_id, "mm": u.mm,
                    "grams": u.grams, "cost": u.cost,
                    "spool_label": s.map(|s| s.label()),
                    "color_hex": s.map(|s| s.color_hex.clone()),
                })
            })
            .collect();
        jobs.push(json!({
            "id": j.id,
            "printer": j.printer,
            "printer_name": names.get(&j.printer).cloned().unwrap_or_else(|| j.printer.clone()),
            "filename": j.filename,
            "status": j.status,
            "started": j.started,
            "ended": j.ended,
            "print_duration": j.print_duration,
            "note": j.note,
            "grams": grams,
            "usages": usages,
            "cost": cost,
        }));
    }
    Ok(Json(json!({
        "jobs": jobs,
        "summary": { "grams": sum_g, "cost": sum_cost, "seconds": sum_secs },
    })))
}

#[derive(Deserialize)]
struct JobUpdate {
    note: String,
}

async fn update_job(State(st): State<AppState>, Path(id): Path<i64>, Json(u): Json<JobUpdate>) -> ApiResult<Value> {
    st.db.set_job_note(id, &u.note)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_job(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_job(id)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct UsageUpdate {
    spool_id: Option<i64>,
}

async fn reassign_usage(State(st): State<AppState>, Path(id): Path<i64>, Json(u): Json<UsageUpdate>) -> ApiResult<Value> {
    st.db.reassign_usage(id, u.spool_id)?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- settings / materials / printers ----------

async fn get_settings(State(st): State<AppState>) -> ApiResult<Value> {
    let printers = st.db.printers()?;
    Ok(Json(json!({ "settings": st.db.settings(), "printers": printers })))
}

async fn put_settings(State(st): State<AppState>, Json(s): Json<Settings>) -> ApiResult<Value> {
    let fields = [
        s.electricity_price_kwh,
        s.default_power_w,
        s.printer_price,
        s.lifetime_hours,
        s.maintenance_per_hour,
        s.hourly_rate,
        s.failure_rate_pct,
        s.margin_pct,
        s.low_stock_g,
    ];
    if fields.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Err("Werte dürfen nicht negativ sein".to_string().into());
    }
    st.db.save_settings(&s)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_materials(State(st): State<AppState>) -> ApiResult<Vec<Material>> {
    Ok(Json(st.db.materials()?))
}

async fn put_material(State(st): State<AppState>, Json(m): Json<Material>) -> ApiResult<Value> {
    st.db.upsert_material(&m)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_material(State(st): State<AppState>, Path(name): Path<String>) -> ApiResult<Value> {
    st.db.delete_material(&name)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PrinterUpdate {
    display_name: String,
    power_w: Option<f64>,
    #[serde(default)]
    heater_w: Option<f64>,
    #[serde(default)]
    meter: MeterConfig,
}

async fn update_printer(State(st): State<AppState>, Path(name): Path<String>, Json(p): Json<PrinterUpdate>) -> ApiResult<Value> {
    st.db.update_printer(
        &name,
        &p.display_name,
        p.power_w.filter(|w| *w > 0.0),
        p.heater_w.filter(|w| *w > 0.0),
        &p.meter,
    )?;
    st.meters_changed.notify_one();
    Ok(Json(json!({ "ok": true })))
}

async fn delete_printer(State(st): State<AppState>, Path(name): Path<String>) -> ApiResult<Value> {
    st.db.delete_printer(&name)?;
    st.live.write().unwrap_or_else(|p| p.into_inner()).remove(&name);
    Ok(Json(json!({ "ok": true })))
}

async fn calculate(State(st): State<AppState>, Json(req): Json<CalcRequest>) -> ApiResult<calc::CalcResult> {
    Ok(Json(calc::calculate(&req, &st.db.settings())))
}
