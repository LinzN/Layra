//! HTTP server: JSON API under `/api` and the embedded single-page web UI.

use crate::calc::{self, CalcRequest, Settings};
use crate::db::{Assignment, Db, Job, ManualJob, Material, MeterConfig, Spool, SpoolInput};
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
const HANDBOOK: &str = include_str!("../docs/handbuch.md");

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
        .route("/jobs/manual", post(create_manual_job))
        .route("/jobs/{id}", put(update_job).delete(delete_job))
        .route("/usages/{id}", put(reassign_usage))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/materials", get(list_materials).put(put_material))
        .route("/materials/{name}", axum::routing::delete(delete_material))
        .route("/printers/{name}", put(update_printer).delete(delete_printer))
        .route("/calculate", post(calculate))
        .route("/orders", get(list_orders).post(create_order))
        .route("/orders/{id}", get(get_order).put(update_order).delete(delete_order))
        .route("/orders/{id}/items", post(add_item))
        .route("/orders/{id}/products", post(add_product_item))
        .route("/orders/{id}/invoice", post(create_invoice))
        .route("/orders/{id}/copy", post(copy_order))
        .route("/orders/{id}/quote", get(quote_pdf))
        .route("/items/{id}", put(update_item).delete(delete_item))
        .route("/items/{id}/move", post(move_item))
        .route("/customers", get(list_customers))
        .route("/products", get(list_products).post(create_product))
        .route("/products/{id}", put(update_product).delete(delete_product))
        .route("/handbook", get(|| async { ([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], HANDBOOK) }))
        .route("/invoices", get(list_invoices))
        .route("/invoices/export.csv", get(export_invoices))
        .route("/invoices/{id}", put(update_invoice))
        .route("/invoices/{id}/pdf", get(invoice_pdf))
        .route("/company", get(get_company).put(put_company))
        .route("/company/logo", get(get_logo).put(put_logo).delete(delete_logo));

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
    let job_orders: BTreeMap<i64, i64> = st.db.job_orders()?.into_iter().collect();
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
            "order_id": job_orders.get(&j.id),
            "id": j.id,
            "printer": j.printer,
            "printer_name": names.get(&j.printer).cloned().unwrap_or_else(|| j.printer.clone()),
            "filename": j.filename,
            "manual": j.manual,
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

// ---------- orders & invoices ----------

use crate::orders::{Company, InvoiceInput, ItemInput, OrderInput, ProductInput};

fn order_summary(db: &Db, o: &crate::orders::Order) -> Value {
    let items = db.items(o.id).unwrap_or_default();
    let total: f64 = items.iter().map(|i| i.total()).sum();
    let cost: f64 = items.iter().map(|i| i.cost * i.quantity).sum();
    json!({
        "order": o,
        "number": format!("A-{}", o.id),
        "items": items.len(),
        "total": total,
        "cost": cost,
    })
}

async fn list_orders(State(st): State<AppState>) -> ApiResult<Value> {
    let orders: Vec<Value> = st.db.orders()?.iter().map(|o| order_summary(&st.db, o)).collect();
    Ok(Json(json!({ "orders": orders })))
}

async fn create_order(State(st): State<AppState>, Json(o): Json<OrderInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_order(&o)? })))
}

async fn get_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    let o = st.db.order(id)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
    let items: Vec<Value> = st
        .db
        .items(id)?
        .into_iter()
        .map(|i| {
            let total = i.total();
            json!({ "item": i, "total": total })
        })
        .collect();
    let invoices: Vec<_> = st.db.invoices()?.into_iter().filter(|i| i.order_id == Some(id)).collect();
    let mut v = order_summary(&st.db, &o);
    v["positions"] = json!(items);
    v["invoices"] = json!(invoices);
    Ok(Json(v))
}

async fn update_order(State(st): State<AppState>, Path(id): Path<i64>, Json(o): Json<OrderInput>) -> ApiResult<Value> {
    st.db.update_order(id, &o)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_order(id)?;
    Ok(Json(json!({ "ok": true })))
}

/// Readable name of a print file: "gehaeuse_v3.gcode" → "gehaeuse v3".
fn print_name(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    let stem = [".gcode.3mf", ".gcode", ".3mf", ".bgcode"]
        .iter()
        .find_map(|e| base.strip_suffix(e))
        .unwrap_or(base);
    stem.replace(['_', '-'], " ").trim().to_string()
}

async fn add_item(State(st): State<AppState>, Path(id): Path<i64>, Json(i): Json<ItemInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": add_item_to(&st.db, id, i)? })))
}

/// Add a position; a print fills in description, price and costs.
fn add_item_to(db: &Db, order_id: i64, mut i: ItemInput) -> Result<i64, String> {
    if let Some(job_id) = i.job_id {
        let job = db.job(job_id)?.ok_or_else(|| "Druck nicht gefunden".to_string())?;
        let filament: f64 = db.usages(job.id)?.iter().map(|u| u.cost).sum();
        let cost = cost_of(db, &job, filament, &db.settings());
        if i.description.trim().is_empty() {
            i.description = format!("3D-Druck: {}", print_name(&job.filename));
        }
        if i.unit_price <= 0.0 {
            i.unit_price = crate::orders::round2(cost.suggested_price);
        }
        i.cost = cost.total;
    } else if i.description.trim().is_empty() {
        return Err("Beschreibung fehlt".to_string());
    }
    db.add_item(order_id, &i)
}

#[derive(Deserialize)]
struct ManualJobRequest {
    #[serde(flatten)]
    job: ManualJob,
    /// Put the print into this order right away.
    #[serde(default)]
    order_id: Option<i64>,
    /// Price per piece for the order position (default: suggested price).
    #[serde(default)]
    unit_price: Option<f64>,
    #[serde(default)]
    quantity: Option<f64>,
}

async fn create_manual_job(State(st): State<AppState>, Json(r): Json<ManualJobRequest>) -> ApiResult<Value> {
    if let Some(o) = r.order_id {
        st.db.order(o)?.ok_or_else(|| "Auftrag nicht gefunden".to_string())?;
    }
    let id = st.db.create_manual_job(&r.job)?;
    let mut item = None;
    if let Some(o) = r.order_id {
        let input = ItemInput {
            job_id: Some(id),
            quantity: r.quantity,
            unit_price: r.unit_price.unwrap_or(0.0),
            ..ItemInput::default()
        };
        item = Some(add_item_to(&st.db, o, input)?);
    }
    Ok(Json(json!({ "id": id, "item_id": item })))
}

#[derive(Deserialize)]
struct ProductItem {
    product_id: i64,
    #[serde(default)]
    quantity: Option<f64>,
}

async fn add_product_item(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<ProductItem>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.add_product_item(id, p.product_id, p.quantity.unwrap_or(1.0))? })))
}

async fn copy_order(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.copy_order(id)? })))
}

#[derive(Deserialize)]
struct MoveItem {
    dir: i64,
}

async fn move_item(State(st): State<AppState>, Path(id): Path<i64>, Json(m): Json<MoveItem>) -> ApiResult<Value> {
    st.db.move_item(id, m.dir)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_customers(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "customers": st.db.customers()? })))
}

async fn list_products(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "products": st.db.products()? })))
}

async fn create_product(State(st): State<AppState>, Json(p): Json<ProductInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_product(&p)? })))
}

async fn update_product(State(st): State<AppState>, Path(id): Path<i64>, Json(p): Json<ProductInput>) -> ApiResult<Value> {
    st.db.update_product(id, &p)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_product(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_product(id)?;
    Ok(Json(json!({ "ok": true })))
}

fn pdf_response(pdf: Vec<u8>, file: &str) -> Response {
    let name: String = file.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    (
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (header::CONTENT_DISPOSITION, format!("inline; filename=\"{name}.pdf\"")),
        ],
        pdf,
    )
        .into_response()
}

async fn quote_pdf(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let q = st.db.quote(id)?;
    let pdf = crate::invoice::render_doc(&q, &st.db.company(), st.db.logo().as_deref(), crate::invoice::Kind::Quote)?;
    Ok(pdf_response(pdf, &format!("Angebot-{}", q.number)))
}

#[derive(Deserialize)]
struct ExportQuery {
    year: Option<i32>,
}

/// Invoices as CSV (semicolon, decimal comma, UTF-8 with BOM) for Excel and the tax office.
async fn export_invoices(State(st): State<AppState>, Query(q): Query<ExportQuery>) -> Result<Response, ApiError> {
    let csv_field = |s: &str| format!("\"{}\"", s.replace('"', "\"\"").replace(['\r', '\n'], " "));
    let amount = |v: f64| format!("{v:.2}").replace('.', ",");
    let mut out = String::from("\u{feff}Rechnungsnummer;Rechnungsdatum;Leistungsdatum;Kunde;Auftrag;Betrag;Status;Fällig;Bezahlt am\r\n");
    let mut invoices = st.db.invoices()?;
    invoices.reverse();
    for i in invoices.iter().filter(|i| q.year.is_none_or(|y| i.date.starts_with(&y.to_string()))) {
        out += &[
            csv_field(&i.number),
            crate::invoice::date_de(&i.date),
            crate::invoice::date_de(&i.service_date),
            csv_field(&i.customer_name),
            i.order_id.map(|o| format!("A-{o}")).unwrap_or_default(),
            amount(i.total),
            i.status.clone(),
            crate::invoice::date_de(&i.due_date),
            i.paid_date.as_deref().map(crate::invoice::date_de).unwrap_or_default(),
        ]
        .join(";");
        out += "\r\n";
    }
    let file = match q.year {
        Some(y) => format!("Rechnungen-{y}.csv"),
        None => "Rechnungen.csv".into(),
    };
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\"")),
        ],
        out,
    )
        .into_response())
}

async fn update_item(State(st): State<AppState>, Path(id): Path<i64>, Json(i): Json<ItemInput>) -> ApiResult<Value> {
    st.db.update_item(id, &i)?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_item(State(st): State<AppState>, Path(id): Path<i64>) -> ApiResult<Value> {
    st.db.delete_item(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn create_invoice(State(st): State<AppState>, Path(id): Path<i64>, Json(i): Json<InvoiceInput>) -> ApiResult<Value> {
    Ok(Json(json!({ "id": st.db.create_invoice(id, &i)? })))
}

async fn list_invoices(State(st): State<AppState>) -> ApiResult<Value> {
    let invoices = st.db.invoices()?;
    let open: f64 = invoices.iter().filter(|i| i.status == "offen").map(|i| i.total).sum();
    let paid: f64 = invoices.iter().filter(|i| i.status == "bezahlt").map(|i| i.total).sum();
    Ok(Json(json!({ "invoices": invoices, "summary": { "open": open, "paid": paid } })))
}

#[derive(Deserialize)]
struct InvoiceUpdate {
    status: String,
    #[serde(default)]
    paid_date: Option<String>,
}

async fn update_invoice(State(st): State<AppState>, Path(id): Path<i64>, Json(u): Json<InvoiceUpdate>) -> ApiResult<Value> {
    st.db.set_invoice_status(id, &u.status, u.paid_date.as_deref())?;
    Ok(Json(json!({ "ok": true })))
}

async fn invoice_pdf(State(st): State<AppState>, Path(id): Path<i64>) -> Result<Response, ApiError> {
    let inv = st.db.invoice(id)?.ok_or_else(|| "Rechnung nicht gefunden".to_string())?;
    let pdf = crate::invoice::render(&inv, &st.db.company(), st.db.logo().as_deref())?;
    Ok(pdf_response(pdf, &format!("Rechnung-{}", inv.number)))
}

async fn get_company(State(st): State<AppState>) -> ApiResult<Value> {
    Ok(Json(json!({ "company": st.db.company(), "has_logo": st.db.logo().is_some() })))
}

async fn put_company(State(st): State<AppState>, Json(c): Json<Company>) -> ApiResult<Value> {
    st.db.save_company(&c)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_logo(State(st): State<AppState>) -> Result<Response, ApiError> {
    let png = st.db.logo().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Kein Logo".into()))?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

async fn put_logo(State(st): State<AppState>, body: axum::body::Bytes) -> ApiResult<Value> {
    st.db.save_logo(Some(&body))?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_logo(State(st): State<AppState>) -> ApiResult<Value> {
    st.db.save_logo(None)?;
    Ok(Json(json!({ "ok": true })))
}
